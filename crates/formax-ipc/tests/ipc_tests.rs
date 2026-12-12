use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use formax_ipc::{
    BlenderTier2Executor, IpcError, WorkerCommand, WorkerRequest, INLINE_GLB_LIMIT_BYTES,
};
use formax_ir::{
    ApplyRequest, EvaluatedGeometry, GateConfig, LayerAEvaluator, LayerAOp, LayerBOp, Owner,
    SceneManifest, SceneOp, SceneStore, Tier2Executor,
};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn python_bin() -> &'static str {
    if cfg!(windows) {
        "python"
    } else {
        "python3"
    }
}

struct TempFileGuard(PathBuf);

impl TempFileGuard {
    fn new(prefix: &str, ext: &str, content: &str) -> Self {
        let pid = std::process::id();
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("{prefix}_{pid}_{seq}.{ext}"));
        fs::write(&path, content).expect("write temp file");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

const MOCK_WORKER_PY: &str = r#"
import base64, json, os, sys, time

def read_frame(stream):
    buf = bytearray()
    while True:
        ch = stream.read(1)
        if not ch:
            return None
        if ch == b"\x00":
            return bytes(buf)
        buf.extend(ch)

def write_frame(stream, obj):
    stream.write(json.dumps(obj).encode("utf-8") + b"\x00")
    stream.flush()

stdin = sys.stdin.buffer
stdout = sys.stdout.buffer
mode = os.environ.get("FORMAX_MOCK_MODE", "normal")
crash_marker = os.environ.get("FORMAX_CRASH_MARKER", "")
log_path = os.environ.get("FORMAX_MOCK_LOG", "")

def append_log(entry):
    if log_path:
        with open(log_path, "a", encoding="utf-8") as f:
            f.write(json.dumps(entry) + "\n")

while True:
    raw = read_frame(stdin)
    if raw is None:
        break
    req = json.loads(raw.decode("utf-8"))
    req_id = req["id"]
    cmd = req["cmd"]

    if mode == "sleep":
        time.sleep(10.0)

    if mode == "crash_once" and crash_marker and not os.path.exists(crash_marker):
        with open(crash_marker, "w", encoding="utf-8") as f:
            f.write("crashed")
        sys.exit(1)

    if mode == "crash_on_apply" and cmd == "apply_layer_b":
        sys.exit(1)

    if cmd == "ping":
        payload = {
            "nonce": req["nonce"],
            "backend": "mock_python",
            "blender_version": None,
            "pid": os.getpid(),
        }
        write_frame(stdout, {"id": req_id, "ok": True, "elapsed_ms": 0, "payload": payload, "error": None})
    elif cmd == "import_frozen_glb":
        glb_b64 = req.get("glb_b64")
        glb_path = req.get("glb_path")
        if glb_b64 is not None:
            data = base64.b64decode(glb_b64)
            append_log({"cmd": cmd, "mode": "inline", "bytes": len(data), "handle": req["handle"]})
        else:
            with open(glb_path, "rb") as f:
                data = f.read()
            append_log({"cmd": cmd, "mode": "staged", "path": glb_path, "bytes": len(data), "handle": req["handle"]})
        payload = {"handle": req["handle"], "bytes": len(data)}
        write_frame(stdout, {"id": req_id, "ok": True, "elapsed_ms": 0, "payload": payload, "error": None})
    elif cmd == "apply_layer_b":
        op = req["op"]
        feats = ["MixShader"] if op.get("op") == "shader_graph" else []
        append_log({"cmd": cmd, "tx_id": req["tx_id"], "handle": op["handle"], "op": op["op"]})
        payload = {"tier2_features": feats}
        write_frame(stdout, {"id": req_id, "ok": True, "elapsed_ms": 0, "payload": payload, "error": None})
    elif cmd == "run_g0":
        violations = []
        if "bad_mesh" in req.get("handles", []):
            violations.append({
                "code": "NON_MANIFOLD",
                "handle": "bad_mesh",
                "message": "mock G0 failure",
            })
        payload = {"violations": violations}
        write_frame(stdout, {"id": req_id, "ok": True, "elapsed_ms": 0, "payload": payload, "error": None})
    elif cmd in ("commit", "rollback"):
        append_log({"cmd": cmd, "tx_id": req["tx_id"]})
        payload = {"tx_id": req["tx_id"]}
        write_frame(stdout, {"id": req_id, "ok": True, "elapsed_ms": 0, "payload": payload, "error": None})
    elif cmd == "export_blend":
        out = req["output_path"]
        blob = b"BLENDER-MOCK"
        with open(out, "wb") as f:
            f.write(blob)
        payload = {"output_path": out, "bytes_written": len(blob)}
        write_frame(stdout, {"id": req_id, "ok": True, "elapsed_ms": 0, "payload": payload, "error": None})
    elif cmd == "shutdown":
        write_frame(stdout, {"id": req_id, "ok": True, "elapsed_ms": 0, "payload": {"bye": True}, "error": None})
        break
    else:
        write_frame(stdout, {"id": req_id, "ok": False, "elapsed_ms": 0, "payload": None, "error": f"unknown cmd: {cmd}"})
"#;

#[derive(Debug, Deserialize, Serialize)]
struct LogEntry {
    cmd: String,
    mode: Option<String>,
    path: Option<String>,
    bytes: Option<usize>,
    tx_id: Option<String>,
}

struct StubLayerA {
    glb: Vec<u8>,
}

impl LayerAEvaluator for StubLayerA {
    fn eval_pipe(&self, _pipe: &str) -> Result<EvaluatedGeometry, String> {
        Ok(EvaluatedGeometry {
            aabb: [[0.0, 0.0, 0.0], [1.0, 1.0, 1.0]],
            glb_bytes: self.glb.clone(),
        })
    }
}

#[test]
fn wire_protocol_json_shape() {
    let req = WorkerRequest {
        id: 1,
        body: WorkerCommand::Ping { nonce: 42 },
    };
    let val = serde_json::to_value(&req).expect("serialize ping");
    assert_eq!(val["id"], 1);
    assert_eq!(val["cmd"], "ping");
    assert_eq!(val["nonce"], 42);

    let encoded = STANDARD.encode(b"glTF");
    let glb_req = WorkerRequest {
        id: 2,
        body: WorkerCommand::ImportFrozenGlb {
            tx_id: "tx-1".into(),
            handle: "cube_a".into(),
            glb_b64: Some(encoded),
            glb_path: None,
        },
    };
    let glb_val = serde_json::to_value(&glb_req).expect("serialize import");
    assert_eq!(glb_val["cmd"], "import_frozen_glb");
    assert!(glb_val["glb_path"].is_null());
}

#[test]
fn persistent_100_pings_single_pid() {
    let script = TempFileGuard::new("formax_mock_ping", "py", MOCK_WORKER_PY);
    let mut exec =
        BlenderTier2Executor::for_mock_python(python_bin(), script.path(), Duration::from_secs(5));

    let start = Instant::now();
    let first = exec.ping().expect("first ping");
    assert_eq!(first.backend, "mock_python");
    let expected_pid = first.pid;

    for _ in 1..100 {
        let reply = exec.ping().expect("rapid ping");
        assert_eq!(reply.pid, expected_pid, "worker PID must stay constant");
    }
    let elapsed = start.elapsed();

    let stats = exec.stats();
    assert_eq!(stats.calls, 100);
    assert_eq!(stats.restarts, 0);
    assert_eq!(stats.last_pid, Some(expected_pid));
    assert!(
        elapsed < Duration::from_secs(5),
        "100 persistent pings took too long: {elapsed:?}"
    );
    exec.shutdown();
}

#[test]
fn hybrid_glb_inline_and_staged_cleanup() {
    let script = TempFileGuard::new("formax_mock_glb", "py", MOCK_WORKER_PY);
    let log_file = TempFileGuard::new("formax_mock_glb_log", "jsonl", "");
    let wrapper = format!(
        "import os, runpy; os.environ['FORMAX_MOCK_LOG'] = r'{}'; runpy.run_path(r'{}')",
        log_file.path().display(),
        script.path().display()
    );
    let mut exec = BlenderTier2Executor::new(
        python_bin(),
        vec!["-c".into(), wrapper],
        Duration::from_secs(5),
    );

    let small_glb = vec![0x42u8; 1024];
    exec.import_frozen_glb("tx-glb", "small_cube", &small_glb)
        .expect("inline import");

    let large_glb = vec![0x7Au8; INLINE_GLB_LIMIT_BYTES + 16 * 1024];
    exec.import_frozen_glb("tx-glb", "big_mesh", &large_glb)
        .expect("staged import");
    exec.commit("tx-glb").expect("commit glb tx");
    exec.shutdown();

    let raw = fs::read_to_string(log_file.path()).expect("read log");
    let entries: Vec<LogEntry> = raw
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("parse log line"))
        .collect();

    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].mode.as_deref(), Some("inline"));
    assert_eq!(entries[0].bytes, Some(small_glb.len()));

    assert_eq!(entries[1].mode.as_deref(), Some("staged"));
    assert_eq!(entries[1].bytes, Some(large_glb.len()));
    let staged_path = entries[1].path.as_deref().expect("staged path recorded");
    assert!(
        !Path::new(staged_path).exists(),
        "staged GLB file must be removed after worker response: {staged_path}"
    );
}

#[test]
fn scene_store_2pc_commit_rollback_and_export() {
    let script = TempFileGuard::new("formax_mock_2pc", "py", MOCK_WORKER_PY);
    let log_file = TempFileGuard::new("formax_mock_2pc_log", "jsonl", "");
    let blend_out = TempFileGuard::new("formax_mock_out", "blend", "");
    let wrapper = format!(
        "import os, runpy; os.environ['FORMAX_MOCK_LOG'] = r'{}'; runpy.run_path(r'{}')",
        log_file.path().display(),
        script.path().display()
    );
    let mut exec = BlenderTier2Executor::new(
        python_bin(),
        vec!["-c".into(), wrapper],
        Duration::from_secs(5),
    );

    let mut store = SceneStore::new(SceneManifest::default()).expect("create store");
    let eval = StubLayerA {
        glb: b"glTF-mock-bytes".to_vec(),
    };

    // 1. Successful 2PC commit with Layer A -> Layer B promotion
    let commit_req = ApplyRequest {
        tx_id: "tx-commit-1".into(),
        state_layer: String::new(),
        ops: vec![
            SceneOp::LayerA(LayerAOp {
                handle: "cube_a".into(),
                pipe: Some("box(1,1,1)".into()),
                ..LayerAOp::default()
            }),
            SceneOp::LayerB(LayerBOp {
                handle: "cube_a".into(),
                op: "shader_graph".into(),
                ..LayerBOp::default()
            }),
        ],
        gate: GateConfig { run_g0: true },
    };
    let resp = store.apply_batch(commit_req, &eval, &mut exec);
    assert_eq!(resp.status, "committed");
    assert!(!resp.rolled_back);
    assert_eq!(resp.promoted_handles, vec!["cube_a"]);
    assert_eq!(store.state().objects["cube_a"].owner, Owner::Tier2Bpy);
    assert_eq!(
        store.state().objects["cube_a"].tier2_features,
        vec!["MixShader"]
    );

    // 2. G0 failure triggers 2PC rollback and preserves previous SceneStore state
    let rollback_req = ApplyRequest {
        tx_id: "tx-rollback-2".into(),
        state_layer: String::new(),
        ops: vec![SceneOp::LayerA(LayerAOp {
            handle: "bad_mesh".into(),
            pipe: Some("box(2,2,2)".into()),
            ..LayerAOp::default()
        })],
        gate: GateConfig { run_g0: true },
    };
    let rb_resp = store.apply_batch(rollback_req, &eval, &mut exec);
    assert_eq!(rb_resp.status, "rolled_back");
    assert!(rb_resp.rolled_back);
    assert_eq!(rb_resp.g0_violations.len(), 1);
    assert_eq!(rb_resp.g0_violations[0].code, "NON_MANIFOLD");
    assert!(!store.state().objects.contains_key("bad_mesh"));

    // 3. Export blend succeeds
    let exp = exec.export_blend(blend_out.path()).expect("export blend");
    assert!(exp.bytes_written > 0);
    assert!(blend_out.path().exists());

    exec.shutdown();

    let raw = fs::read_to_string(log_file.path()).expect("read 2pc log");
    let cmds: Vec<String> = raw
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<LogEntry>(l).expect("parse").cmd)
        .collect();
    assert!(cmds.contains(&"commit".to_string()));
    assert!(cmds.contains(&"rollback".to_string()));
}

#[test]
fn crash_recovery_on_eof_and_no_mid_tx_silent_retry() {
    let script = TempFileGuard::new("formax_mock_crash", "py", MOCK_WORKER_PY);
    let marker_path = std::env::temp_dir().join(format!(
        "formax_crash_marker_{}_{}.flag",
        std::process::id(),
        TEST_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_file(&marker_path);
    let _marker_guard = TempFileGuard(marker_path.clone());
    // Ensure marker does not exist before first spawn
    let _ = fs::remove_file(&marker_path);

    let wrapper = format!(
        "import os, runpy; os.environ['FORMAX_MOCK_MODE'] = 'crash_once'; os.environ['FORMAX_CRASH_MARKER'] = r'{}'; runpy.run_path(r'{}')",
        marker_path.display(),
        script.path().display()
    );
    let mut exec = BlenderTier2Executor::new(
        python_bin(),
        vec!["-c".into(), wrapper],
        Duration::from_secs(5),
    )
    .with_max_restarts(2);

    let reply = exec.ping().expect("ping recovers after crash_once EOF");
    assert_eq!(reply.backend, "mock_python");
    assert!(exec.stats().restarts >= 1);
    exec.shutdown();

    // Mid-transaction crash must surface error immediately without silent retry
    let wrapper_mid = format!(
        "import os, runpy; os.environ['FORMAX_MOCK_MODE'] = 'crash_on_apply'; runpy.run_path(r'{}')",
        script.path().display()
    );
    let mut mid_exec = BlenderTier2Executor::new(
        python_bin(),
        vec!["-c".into(), wrapper_mid],
        Duration::from_secs(5),
    )
    .with_max_restarts(3);

    mid_exec
        .import_frozen_glb("tx-mid", "mesh_1", b"glTF")
        .expect("initial import ok");
    let err = mid_exec
        .apply_layer_b(
            "tx-mid",
            &LayerBOp {
                handle: "mesh_1".into(),
                op: "shade_smooth".into(),
                ..LayerBOp::default()
            },
        )
        .expect_err("mid-tx crash must not be silently retried");
    assert!(
        err.contains("disconnected") || err.contains("EOF") || err.contains("io error"),
        "unexpected error message: {err}"
    );
    assert_eq!(mid_exec.stats().restarts, 0);
}

#[test]
fn timeout_kills_sleeping_worker_fast() {
    let script = TempFileGuard::new("formax_mock_sleep", "py", MOCK_WORKER_PY);
    let wrapper = format!(
        "import os, runpy; os.environ['FORMAX_MOCK_MODE'] = 'sleep'; runpy.run_path(r'{}')",
        script.path().display()
    );
    let mut exec = BlenderTier2Executor::new(
        python_bin(),
        vec!["-c".into(), wrapper],
        Duration::from_millis(200),
    );

    let start = Instant::now();
    let err = exec.ping().expect_err("sleeping worker must time out");
    let elapsed = start.elapsed();

    assert!(
        matches!(err, IpcError::Timeout { .. }),
        "expected Timeout error, got {err:?}"
    );
    assert!(
        elapsed < Duration::from_secs(1),
        "timeout enforcement must return in < 1s, took {elapsed:?}"
    );
}
