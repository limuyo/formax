use crate::protocol::{
    ApplyLayerBReply, ExportBlendReply, ImportGlbReply, IpcError, PingReply, RunG0Reply, TxReply,
    WorkerCommand,
};
use crate::transport::{IpcStats, ProcessTransport};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use formax_ir::{G0Violation, LayerBOp, SceneState, Tier2Executor};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

pub const INLINE_GLB_LIMIT_BYTES: usize = 64 * 1024;

static STAGE_SEQ: AtomicU64 = AtomicU64::new(1);

struct StagedFileGuard(PathBuf);

impl Drop for StagedFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn stage_glb(glb: &[u8]) -> Result<StagedFileGuard, IpcError> {
    let shm = Path::new("/dev/shm/formax");
    let dir = if Path::new("/dev/shm").is_dir() && fs::create_dir_all(shm).is_ok() {
        shm.to_path_buf()
    } else {
        let fallback = std::env::temp_dir().join("formax");
        fs::create_dir_all(&fallback)
            .map_err(|e| IpcError::StagingFailed(format!("{}: {e}", fallback.display())))?;
        fallback
    };
    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let path = dir.join(format!("glb_{}_{seq}.glb", std::process::id()));
    fs::write(&path, glb)
        .map_err(|e| IpcError::StagingFailed(format!("{}: {e}", path.display())))?;
    Ok(StagedFileGuard(path))
}

pub struct BlenderTier2Executor {
    transport: ProcessTransport,
    active_tx: Option<String>,
    ping_nonce: u64,
}

impl BlenderTier2Executor {
    pub fn new(bin: impl Into<PathBuf>, args: Vec<String>, timeout: Duration) -> Self {
        Self {
            transport: ProcessTransport::new(bin, args, timeout),
            active_tx: None,
            ping_nonce: 1,
        }
    }

    pub fn for_blender(
        blender_bin: impl Into<PathBuf>,
        worker_script: impl AsRef<Path>,
        timeout: Duration,
    ) -> Self {
        let script = worker_script.as_ref().to_string_lossy().into_owned();
        let args = [
            "--background",
            "--factory-startup",
            "--python-exit-code",
            "1",
            "--python",
            &script,
            "--",
            "--stdio",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        Self::new(blender_bin, args, timeout)
    }

    pub fn for_mock_python(
        python_bin: impl Into<PathBuf>,
        worker_script: impl AsRef<Path>,
        timeout: Duration,
    ) -> Self {
        let script = worker_script.as_ref().to_string_lossy().into_owned();
        Self::new(
            python_bin,
            vec![script, "--stdio".into(), "--mock".into()],
            timeout,
        )
    }

    pub fn with_max_restarts(mut self, max_restarts: u32) -> Self {
        self.transport = self.transport.with_max_restarts(max_restarts);
        self
    }

    pub fn ping(&mut self) -> Result<PingReply, IpcError> {
        let nonce = self.ping_nonce;
        self.ping_nonce = self.ping_nonce.saturating_add(1);
        let reply: PingReply = self
            .transport
            .call(&WorkerCommand::Ping { nonce }, true)?
            .into_payload()?;
        if reply.nonce != nonce {
            return Err(IpcError::Codec(format!(
                "ping nonce mismatch: expected {nonce}, got {}",
                reply.nonce
            )));
        }
        Ok(reply)
    }

    pub fn export_blend(&mut self, output_path: &Path) -> Result<ExportBlendReply, IpcError> {
        let cmd = WorkerCommand::ExportBlend {
            output_path: output_path.to_string_lossy().into_owned(),
        };
        self.transport.call(&cmd, false)?.into_payload()
    }

    pub fn stats(&self) -> IpcStats {
        self.transport.stats()
    }

    pub fn shutdown(&mut self) {
        self.active_tx = None;
        self.transport.shutdown();
    }

    fn call_tx<T: serde::de::DeserializeOwned>(
        &mut self,
        tx_id: &str,
        cmd: &WorkerCommand,
        allow_retry: bool,
        end_tx: bool,
    ) -> Result<T, String> {
        match self.transport.call(cmd, allow_retry) {
            Ok(resp) => {
                self.active_tx = (!end_tx).then(|| tx_id.to_string());
                resp.into_payload().map_err(|e| e.to_string())
            }
            Err(err) => {
                if end_tx || err.is_transport_failure() || matches!(err, IpcError::Timeout { .. }) {
                    self.active_tx = None;
                }
                Err(err.to_string())
            }
        }
    }
}

impl Tier2Executor for BlenderTier2Executor {
    fn import_frozen_glb(&mut self, tx_id: &str, handle: &str, glb: &[u8]) -> Result<(), String> {
        let allow_retry = self.active_tx.is_none();
        let (glb_b64, glb_path, _guard) = if glb.len() <= INLINE_GLB_LIMIT_BYTES {
            (Some(STANDARD.encode(glb)), None, None)
        } else {
            let guard = stage_glb(glb).map_err(|e| e.to_string())?;
            let path_str = guard.0.to_string_lossy().into_owned();
            (None, Some(path_str), Some(guard))
        };
        let cmd = WorkerCommand::ImportFrozenGlb {
            tx_id: tx_id.to_string(),
            handle: handle.to_string(),
            glb_b64,
            glb_path,
        };
        let _: ImportGlbReply = self.call_tx(tx_id, &cmd, allow_retry, false)?;
        Ok(())
    }

    fn apply_layer_b(&mut self, tx_id: &str, op: &LayerBOp) -> Result<Vec<String>, String> {
        let allow_retry = self.active_tx.is_none();
        let cmd = WorkerCommand::ApplyLayerB {
            tx_id: tx_id.to_string(),
            op: op.clone(),
        };
        let reply: ApplyLayerBReply = self.call_tx(tx_id, &cmd, allow_retry, false)?;
        Ok(reply.tier2_features)
    }

    fn run_g0(&mut self, tx_id: &str, state: &SceneState) -> Result<Vec<G0Violation>, String> {
        let cmd = WorkerCommand::RunG0 {
            tx_id: tx_id.to_string(),
            handles: state.objects.keys().cloned().collect(),
            material_count: state.material_count,
        };
        let reply: RunG0Reply = self.call_tx(tx_id, &cmd, false, false)?;
        Ok(reply.violations)
    }

    fn commit(&mut self, tx_id: &str) -> Result<(), String> {
        let cmd = WorkerCommand::Commit {
            tx_id: tx_id.to_string(),
        };
        let _: TxReply = self.call_tx(tx_id, &cmd, false, true)?;
        Ok(())
    }

    fn rollback(&mut self, tx_id: &str) -> Result<(), String> {
        let cmd = WorkerCommand::Rollback {
            tx_id: tx_id.to_string(),
        };
        let _: TxReply = self.call_tx(tx_id, &cmd, false, true)?;
        Ok(())
    }
}
