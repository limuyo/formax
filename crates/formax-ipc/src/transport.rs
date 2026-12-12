use crate::protocol::{IpcError, WorkerCommand, WorkerRequest, WorkerResponse};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

const DEFAULT_MAX_RESTARTS: u32 = 2;
const SHUTDOWN_WAIT_MS: u64 = 250;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IpcStats {
    pub calls: u64,
    pub restarts: u64,
    pub total_ipc_us: u64,
    pub last_pid: Option<u32>,
}

struct ResidentChild {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<Result<Vec<u8>, String>>,
    pid: u32,
}

fn abort_spawn(mut child: Child, msg: impl Into<String>) -> IpcError {
    let _ = child.kill();
    let _ = child.wait();
    IpcError::SpawnFailed(msg.into())
}

impl ResidentChild {
    fn spawn(bin: &PathBuf, args: &[String]) -> Result<Self, IpcError> {
        let mut child = Command::new(bin)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| IpcError::SpawnFailed(format!("{}: {e}", bin.display())))?;

        let pid = child.id();
        let Some(stdin) = child.stdin.take() else {
            return Err(abort_spawn(child, "failed to capture child stdin"));
        };
        let Some(stdout) = child.stdout.take() else {
            drop(stdin);
            return Err(abort_spawn(child, "failed to capture child stdout"));
        };

        let (tx, rx) = mpsc::channel();
        let res = thread::Builder::new()
            .name("formax-ipc-reader".into())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                loop {
                    let mut buf = Vec::new();
                    match reader.read_until(0u8, &mut buf) {
                        Ok(0) => {
                            let _ = tx.send(Err("worker stdout EOF".into()));
                            break;
                        }
                        Ok(_) => {
                            if buf.last() == Some(&0u8) {
                                buf.pop();
                            }
                            if tx.send(Ok(buf)).is_err() {
                                break;
                            }
                        }
                        Err(e) => {
                            let _ = tx.send(Err(format!("stdout read error: {e}")));
                            break;
                        }
                    }
                }
            });

        if let Err(e) = res {
            drop(stdin);
            return Err(abort_spawn(child, format!("reader thread failed: {e}")));
        }

        Ok(Self {
            child,
            stdin,
            rx,
            pid,
        })
    }

    fn send_frame(&mut self, req: &WorkerRequest) -> Result<(), IpcError> {
        let mut bytes = serde_json::to_vec(req)
            .map_err(|e| IpcError::Codec(format!("request encode failed: {e}")))?;
        bytes.push(0u8);
        self.stdin
            .write_all(&bytes)
            .and_then(|()| self.stdin.flush())
            .map_err(|e| IpcError::Io(format!("stdin write failed: {e}")))
    }

    fn recv_frame(&self, timeout: Duration) -> Result<Vec<u8>, IpcError> {
        match self.rx.recv_timeout(timeout) {
            Ok(Ok(frame)) => Ok(frame),
            Ok(Err(msg)) => Err(IpcError::Disconnected(msg)),
            Err(RecvTimeoutError::Timeout) => Err(IpcError::Timeout {
                timeout_ms: timeout.as_millis() as u64,
            }),
            Err(RecvTimeoutError::Disconnected) => {
                Err(IpcError::Disconnected("reader channel closed".into()))
            }
        }
    }

    fn kill_and_reap(mut self) {
        drop(self.stdin);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    fn graceful_stop(mut self, id: u64) {
        let req = WorkerRequest {
            id,
            body: WorkerCommand::Shutdown,
        };
        let wait = Duration::from_millis(SHUTDOWN_WAIT_MS);
        if self.send_frame(&req).is_ok() {
            let _ = self.rx.recv_timeout(wait);
        }
        drop(self.stdin);
        let deadline = Instant::now() + wait;
        while Instant::now() < deadline {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub struct ProcessTransport {
    bin: PathBuf,
    args: Vec<String>,
    timeout: Duration,
    max_restarts: u32,
    next_id: u64,
    stats: IpcStats,
    child: Option<ResidentChild>,
}

impl ProcessTransport {
    pub fn new(bin: impl Into<PathBuf>, args: Vec<String>, timeout: Duration) -> Self {
        Self {
            bin: bin.into(),
            args,
            timeout,
            max_restarts: DEFAULT_MAX_RESTARTS,
            next_id: 1,
            stats: IpcStats::default(),
            child: None,
        }
    }

    pub fn with_max_restarts(mut self, max_restarts: u32) -> Self {
        self.max_restarts = max_restarts;
        self
    }

    pub fn stats(&self) -> IpcStats {
        self.stats
    }

    pub fn shutdown(&mut self) {
        if let Some(resident) = self.child.take() {
            let id = self.alloc_id();
            resident.graceful_stop(id);
        }
    }

    pub fn call(
        &mut self,
        cmd: &WorkerCommand,
        allow_retry: bool,
    ) -> Result<WorkerResponse, IpcError> {
        let max_attempts = if allow_retry {
            self.max_restarts.saturating_add(1)
        } else {
            1
        };

        for attempt in 1..=max_attempts {
            self.ensure_started(attempt > 1)?;
            let req = WorkerRequest {
                id: self.alloc_id(),
                body: cmd.clone(),
            };
            let start = Instant::now();
            match self.exchange(&req) {
                Ok(resp) => {
                    self.stats.calls += 1;
                    self.stats.total_ipc_us += start.elapsed().as_micros() as u64;
                    return Ok(resp);
                }
                Err(err) => {
                    if let Some(dead) = self.child.take() {
                        dead.kill_and_reap();
                    }
                    if allow_retry && err.is_transport_failure() && attempt < max_attempts {
                        continue;
                    }
                    return Err(err);
                }
            }
        }
        Err(IpcError::Disconnected("exhausted restart attempts".into()))
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    fn ensure_started(&mut self, count_as_restart: bool) -> Result<(), IpcError> {
        if self.child.is_some() {
            return Ok(());
        }
        let had_prior = self.stats.last_pid.is_some();
        let resident = ResidentChild::spawn(&self.bin, &self.args)?;
        self.stats.last_pid = Some(resident.pid);
        if count_as_restart || had_prior {
            self.stats.restarts += 1;
        }
        self.child = Some(resident);
        Ok(())
    }

    fn exchange(&mut self, req: &WorkerRequest) -> Result<WorkerResponse, IpcError> {
        let resident = self
            .child
            .as_mut()
            .ok_or_else(|| IpcError::Disconnected("no resident worker".into()))?;
        resident.send_frame(req)?;
        let frame = resident.recv_frame(self.timeout)?;
        let resp: WorkerResponse = serde_json::from_slice(&frame)
            .map_err(|e| IpcError::Codec(format!("response decode failed: {e}")))?;
        if resp.id != req.id {
            return Err(IpcError::ProtocolMismatch {
                expected_id: req.id,
                got_id: resp.id,
            });
        }
        Ok(resp)
    }
}

impl Drop for ProcessTransport {
    fn drop(&mut self) {
        self.shutdown();
    }
}
