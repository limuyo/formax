use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use formax_ipc::{BlenderTier2Executor, INLINE_GLB_LIMIT_BYTES};
use formax_ir::{
    ApplyRequest, EvaluatedGeometry, GateConfig, LayerAEvaluator, LayerAOp, LayerBOp, Owner,
    SceneManifest, SceneOp, SceneStore, ShaderGraph, ShaderNode, Tier2Executor,
};
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static E2E_SEQ: AtomicU64 = AtomicU64::new(1);

fn python_bin() -> &'static str {
    if cfg!(windows) {
        "python"
    } else {
        "python3"
    }
}

fn worker_script_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../workers/blender_worker.py")
}

fn spawn_real_mock_worker() -> BlenderTier2Executor {
    let script = worker_script_path();
    assert!(
        script.is_file(),
        "real blender_worker.py not found at {}",
        script.display()
    );
    BlenderTier2Executor::for_mock_python(python_bin(), &script, Duration::from_secs(10))
}

/// Construct a valid minimal glTF 2.0 binary (GLB) buffer of at least `min_bytes`.
fn make_minimal_glb(min_bytes: usize) -> Vec<u8> {
    let json_body = br#"{"asset":{"version":"2.0"}}"#;
    let json_pad = (4 - (json_body.len() % 4)) % 4;
    let json_chunk_len = json_body.len() + json_pad;

    let base_len = 12 + 8 + json_chunk_len;
    let bin_len = if min_bytes > base_len + 8 {
        let raw = min_bytes - base_len - 8;
        (raw + 3) & !3
    } else {
        0
    };
    let total_len = base_len + if bin_len > 0 { 8 + bin_len } else { 0 };

    let mut out = Vec::with_capacity(total_len);
    // GLB 12-byte header: magic "glTF", version 2, total byte length
    out.extend_from_slice(b"glTF");
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&(total_len as u32).to_le_bytes());
    // JSON chunk
    out.extend_from_slice(&(json_chunk_len as u32).to_le_bytes());
    out.extend_from_slice(b"JSON");
    out.extend_from_slice(json_body);
    out.resize(out.len() + json_pad, b' ');
    // Optional BIN chunk to reach target size
    if bin_len > 0 {
        out.extend_from_slice(&(bin_len as u32).to_le_bytes());
        out.extend_from_slice(b"BIN\0");
        out.resize(out.len() + bin_len, 0xAB);
    }
    debug_assert_eq!(out.len(), total_len);
    out
}

struct TempPathGuard(PathBuf);

impl TempPathGuard {
    fn new(prefix: &str, ext: &str) -> Self {
        let pid = std::process::id();
        let seq = E2E_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("{prefix}_{pid}_{seq}.{ext}"));
        let _ = fs::remove_file(&path);
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempPathGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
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

#[derive(Debug, Deserialize)]
struct MockBlendObject {
    glb_bytes_len: usize,
    tier2_features: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct MockBlendManifest {
    backend: String,
    objects: BTreeMap<String, MockBlendObject>,
    committed_txs: Vec<String>,
}

fn read_mock_blend_manifest(path: &Path) -> MockBlendManifest {
    let raw = fs::read(path).expect("read exported mock .blend");
    let header = b"BLENDER-v503\n";
    assert!(
        raw.starts_with(header),
        "exported .blend must start with BLENDER-v503 header"
    );
    serde_json::from_slice(&raw[header.len()..]).expect("parse mock .blend JSON manifest")
}

#[test]
fn real_worker_2pc_commit_and_rollback() {
    let mut exec = spawn_real_mock_worker();
    let mut store = SceneStore::new(SceneManifest::default()).expect("create SceneStore");
    let eval = StubLayerA {
        glb: make_minimal_glb(256),
    };

    let mut add_shader_inputs = BTreeMap::new();
    add_shader_inputs.insert("Shader_1".into(), json!({"from_node": "bsdf_1"}));

    let commit_req = ApplyRequest {
        tx_id: "tx-e2e-commit-1".into(),
        state_layer: String::new(),
        ops: vec![
            SceneOp::LayerA(LayerAOp {
                handle: "hero_mesh".into(),
                pipe: Some("box(1,1,1)".into()),
                ..LayerAOp::default()
            }),
            SceneOp::LayerB(LayerBOp {
                handle: "hero_mesh".into(),
                op: "promote".into(),
                ..LayerBOp::default()
            }),
            SceneOp::LayerB(LayerBOp {
                handle: "hero_mesh".into(),
                op: "shader_graph".into(),
                shader_graph: Some(ShaderGraph {
                    engine_compat: "5.3".into(),
                    nodes: vec![
                        ShaderNode {
                            id: "bsdf_1".into(),
                            node_type: "PrincipledBSDF".into(),
                            inputs: BTreeMap::new(),
                        },
                        ShaderNode {
                            id: "add_1".into(),
                            node_type: "AddShader".into(),
                            inputs: add_shader_inputs,
                        },
                    ],
                    output: "add_1".into(),
                }),
                ..LayerBOp::default()
            }),
        ],
        gate: GateConfig { run_g0: true },
    };

    let commit_resp = store.apply_batch(commit_req, &eval, &mut exec);
    assert_eq!(commit_resp.status, "committed");
    assert!(!commit_resp.rolled_back);
    assert!(commit_resp.g0_violations.is_empty());
    assert_eq!(commit_resp.promoted_handles, vec!["hero_mesh"]);

    let hero = &store.state().objects["hero_mesh"];
    assert_eq!(hero.owner, Owner::Tier2Bpy);
    assert!(
        hero.tier2_features.contains(&"AddShader".to_string()),
        "expected AddShader in tier2_features, got {:?}",
        hero.tier2_features
    );

    // Failing Layer B op must trigger atomic 2PC rollback across SceneStore and Python worker
    let mut fail_params = BTreeMap::new();
    fail_params.insert("fail_reason".into(), json!("forced"));

    let rollback_req = ApplyRequest {
        tx_id: "tx-e2e-fail-2".into(),
        state_layer: String::new(),
        ops: vec![
            SceneOp::LayerA(LayerAOp {
                handle: "transient_mesh".into(),
                pipe: Some("box(2,2,2)".into()),
                ..LayerAOp::default()
            }),
            SceneOp::LayerB(LayerBOp {
                handle: "transient_mesh".into(),
                op: "modifier".into(),
                params: fail_params,
                ..LayerBOp::default()
            }),
        ],
        gate: GateConfig { run_g0: true },
    };

    let rb_resp = store.apply_batch(rollback_req, &eval, &mut exec);
    assert_eq!(rb_resp.status, "rolled_back");
    assert!(rb_resp.rolled_back);
    assert!(
        !store.state().objects.contains_key("transient_mesh"),
        "SceneStore must not retain rolled-back handle"
    );
    assert!(store.state().objects.contains_key("hero_mesh"));

    // Verify Python worker scene is clean via run_g0 and export_blend
    let violations = exec
        .run_g0("tx-e2e-verify", store.state())
        .expect("post-rollback run_g0");
    assert!(
        violations.is_empty(),
        "expected clean worker scene after rollback, got {violations:?}"
    );

    let blend_guard = TempPathGuard::new("formax_e2e_2pc", "blend");
    let exp = exec
        .export_blend(blend_guard.path())
        .expect("export_blend after rollback");
    assert!(exp.bytes_written > 0);
    let manifest = read_mock_blend_manifest(blend_guard.path());
    assert_eq!(manifest.backend, "mock_blender");
    assert!(manifest.objects.contains_key("hero_mesh"));
    assert!(
        !manifest.objects.contains_key("transient_mesh"),
        "Python worker must have rolled back transient_mesh"
    );
    assert!(manifest.objects["hero_mesh"]
        .tier2_features
        .contains(&"AddShader".to_string()));
    assert_eq!(manifest.committed_txs, vec!["tx-e2e-commit-1"]);

    exec.shutdown();
}

#[test]
fn real_worker_g0_violations_trigger_rollback() {
    let mut exec = spawn_real_mock_worker();
    let mut store = SceneStore::new(SceneManifest::default()).expect("create SceneStore");
    let eval = StubLayerA {
        glb: make_minimal_glb(128),
    };

    // 1. Unapplied scale violation
    let mut scale_params = BTreeMap::new();
    scale_params.insert("scale".into(), json!([2.5, 1.0, 1.0]));
    let scale_req = ApplyRequest {
        tx_id: "tx-g0-scale".into(),
        state_layer: String::new(),
        ops: vec![
            SceneOp::LayerA(LayerAOp {
                handle: "scaled_box".into(),
                pipe: Some("box(1,1,1)".into()),
                ..LayerAOp::default()
            }),
            SceneOp::LayerB(LayerBOp {
                handle: "scaled_box".into(),
                op: "transform".into(),
                params: scale_params,
                ..LayerBOp::default()
            }),
        ],
        gate: GateConfig { run_g0: true },
    };
    let scale_resp = store.apply_batch(scale_req, &eval, &mut exec);
    assert_eq!(scale_resp.status, "rolled_back");
    assert!(scale_resp.rolled_back);
    assert!(
        scale_resp
            .g0_violations
            .iter()
            .any(|v| v.code == "unapplied_scale"),
        "expected unapplied_scale violation, got {:?}",
        scale_resp.g0_violations
    );
    assert!(!store.state().objects.contains_key("scaled_box"));

    // 2. Non-manifold violation
    let mut nm_params = BTreeMap::new();
    nm_params.insert("non_manifold".into(), json!(true));
    let nm_req = ApplyRequest {
        tx_id: "tx-g0-non-manifold".into(),
        state_layer: String::new(),
        ops: vec![
            SceneOp::LayerA(LayerAOp {
                handle: "broken_mesh".into(),
                pipe: Some("box(1,1,1)".into()),
                ..LayerAOp::default()
            }),
            SceneOp::LayerB(LayerBOp {
                handle: "broken_mesh".into(),
                op: "modifier".into(),
                params: nm_params,
                ..LayerBOp::default()
            }),
        ],
        gate: GateConfig { run_g0: true },
    };
    let nm_resp = store.apply_batch(nm_req, &eval, &mut exec);
    assert_eq!(nm_resp.status, "rolled_back");
    assert!(nm_resp.rolled_back);
    assert!(
        nm_resp
            .g0_violations
            .iter()
            .any(|v| v.code == "non_manifold"),
        "expected non_manifold violation, got {:?}",
        nm_resp.g0_violations
    );
    assert!(!store.state().objects.contains_key("broken_mesh"));

    // Worker scene must remain completely clean after both rollbacks
    let blend_guard = TempPathGuard::new("formax_e2e_g0", "blend");
    exec.export_blend(blend_guard.path())
        .expect("export_blend after G0 rollbacks");
    let manifest = read_mock_blend_manifest(blend_guard.path());
    assert!(
        manifest.objects.is_empty(),
        "expected empty worker scene after G0 rollbacks, got {:?}",
        manifest.objects.keys().collect::<Vec<_>>()
    );

    exec.shutdown();
}

#[test]
fn real_worker_hybrid_glb_inline_and_staged() {
    let mut exec = spawn_real_mock_worker();

    // Small GLB (<= 64 KiB): sent inline as base64
    let small_glb = make_minimal_glb(4 * 1024);
    assert!(small_glb.len() <= INLINE_GLB_LIMIT_BYTES);
    // Sanity-check base64 roundtrip of GLB magic
    assert!(STANDARD.encode(&small_glb[..4]).starts_with("Z2xURg"));

    // Large GLB (> 64 KiB): staged to /dev/shm/formax or tempdir
    let large_glb = make_minimal_glb(INLINE_GLB_LIMIT_BYTES + 16 * 1024);
    assert!(large_glb.len() > INLINE_GLB_LIMIT_BYTES);

    exec.import_frozen_glb("tx-hybrid", "small_mesh", &small_glb)
        .expect("inline small GLB import");
    exec.import_frozen_glb("tx-hybrid", "large_mesh", &large_glb)
        .expect("staged large GLB import");
    exec.commit("tx-hybrid").expect("commit hybrid GLB tx");

    let blend_guard = TempPathGuard::new("formax_e2e_hybrid", "blend");
    exec.export_blend(blend_guard.path())
        .expect("export_blend after hybrid GLB import");
    let manifest = read_mock_blend_manifest(blend_guard.path());

    assert_eq!(
        manifest.objects["small_mesh"].glb_bytes_len,
        small_glb.len(),
        "worker must record exact byte count for inline GLB"
    );
    assert_eq!(
        manifest.objects["large_mesh"].glb_bytes_len,
        large_glb.len(),
        "worker must record exact byte count for staged GLB"
    );

    exec.shutdown();
}

#[test]
fn real_worker_100_roundtrips_perf_and_export_blend() {
    let mut exec = spawn_real_mock_worker();

    // Warm up single persistent process before timing the 100-cycle loop
    let first = exec.ping().expect("initial warmup ping");
    assert_eq!(first.backend, "mock_blender");
    let expected_pid = first.pid;

    let cycles = 100usize;
    let start = Instant::now();
    for i in 0..cycles {
        let pong = exec.ping().expect("cycle ping");
        assert_eq!(pong.pid, expected_pid, "worker PID changed on cycle {i}");

        let tx_id = format!("tx-perf-{i}");
        let op = LayerBOp {
            handle: format!("perf_obj_{}", i % 8),
            op: "update".into(),
            ..LayerBOp::default()
        };
        let feats = exec
            .apply_layer_b(&tx_id, &op)
            .expect("cycle apply_layer_b");
        assert!(feats.is_empty());
        exec.commit(&tx_id).expect("cycle commit");
    }
    let elapsed = start.elapsed();

    let stats = exec.stats();
    let total_ops = (cycles * 3) as f64;
    let elapsed_secs = elapsed.as_secs_f64();
    let ops_per_sec = total_ops / elapsed_secs;
    let avg_latency_us = (elapsed.as_secs_f64() * 1_000_000.0) / total_ops;

    println!(
        "[perf] 100 cycles (300 IPC ops) in {:.2}ms | {:.1} ops/sec | avg {:.1} us/op | pid={} | restarts={}",
        elapsed_secs * 1000.0,
        ops_per_sec,
        avg_latency_us,
        expected_pid,
        stats.restarts,
    );

    assert_eq!(stats.restarts, 0, "persistent worker must not restart");
    assert_eq!(stats.last_pid, Some(expected_pid));
    assert_eq!(stats.calls, (1 + cycles * 3) as u64);
    assert!(
        elapsed < Duration::from_secs(2),
        "100 persistent roundtrip cycles exceeded 2.0s budget: {elapsed:?}"
    );

    // Export .blend and verify header + clean file removal
    let blend_path = {
        let guard = TempPathGuard::new("formax_e2e_perf", "blend");
        let exp = exec.export_blend(guard.path()).expect("export_blend");
        assert!(exp.bytes_written > 0);
        let bytes = fs::read(guard.path()).expect("read exported .blend");
        assert!(
            bytes.starts_with(b"BLENDER-v503"),
            "exported .blend must start with BLENDER-v503 header"
        );
        guard.path().to_path_buf()
    };
    assert!(
        !blend_path.exists(),
        "temporary .blend file must be cleaned up on drop"
    );

    exec.shutdown();
}
