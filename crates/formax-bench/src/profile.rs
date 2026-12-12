use formax_ipc::BlenderTier2Executor;
use formax_ir::{
    ApplyRequest, EvaluatedGeometry, GateConfig, LayerAEvaluator, LayerAOp, LayerBOp,
    NoopTier2Executor, SceneManifest, SceneOp, SceneStore, Tier2Executor,
};
use formax_jolteon::{render_contact_6up, render_single, SceneObjectBounds};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LatencyStats {
    pub name: String,
    pub iters: usize,
    pub total_ms: f64,
    pub min_us: u64,
    pub p50_us: u64,
    pub p95_us: u64,
    pub p99_us: u64,
    pub mean_us: f64,
    pub ops_per_sec: f64,
    pub budget_p95_us: u64,
    pub pass: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProfileReport {
    pub iters: usize,
    pub total_profiles: usize,
    pub passed_profiles: usize,
    pub pass: bool,
    pub profiles: Vec<LatencyStats>,
}

struct TempDirGuard(PathBuf);
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(crate) struct PrimLayerAEvaluator;
impl LayerAEvaluator for PrimLayerAEvaluator {
    fn eval_pipe(&self, pipe: &str) -> Result<EvaluatedGeometry, String> {
        let mesh = formax_prim::eval_pipe(pipe).map_err(|e| e.to_string())?;
        Ok(EvaluatedGeometry {
            aabb: mesh.aabb(),
            glb_bytes: mesh.to_glb_bytes(),
        })
    }
}

fn pct(sorted: &[u64], p: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = ((p / 100.0) * sorted.len() as f64).ceil() as usize;
    sorted[rank.saturating_sub(1).min(sorted.len() - 1)]
}

pub fn compute_latency_stats(name: &str, samples_us: &[u64], budget_p95_us: u64) -> LatencyStats {
    if samples_us.is_empty() {
        return LatencyStats {
            name: name.to_string(),
            budget_p95_us,
            ..LatencyStats::default()
        };
    }
    let mut s = samples_us.to_vec();
    s.sort_unstable();
    let n = s.len();
    let total_us: u128 = s.iter().map(|&v| u128::from(v)).sum();
    let p95_us = pct(&s, 95.0);
    LatencyStats {
        name: name.to_string(),
        iters: n,
        total_ms: total_us as f64 / 1_000.0,
        min_us: s[0],
        p50_us: pct(&s, 50.0),
        p95_us,
        p99_us: pct(&s, 99.0),
        mean_us: total_us as f64 / n as f64,
        ops_per_sec: if total_us > 0 {
            (n as f64) * 1_000_000.0 / (total_us as f64)
        } else {
            0.0
        },
        budget_p95_us,
        pass: p95_us <= budget_p95_us,
    }
}

fn measure<F: FnMut(usize) -> Result<(), String>>(
    name: &str,
    iters: usize,
    budget_p95_us: u64,
    mut f: F,
) -> Result<LatencyStats, String> {
    let mut samples = Vec::with_capacity(iters);
    for i in 0..iters {
        let t0 = Instant::now();
        f(i)?;
        samples.push(t0.elapsed().as_micros() as u64);
    }
    Ok(compute_latency_stats(name, &samples, budget_p95_us))
}

fn bench_ipc_worker(iters: usize, script: &Path) -> Result<LatencyStats, String> {
    let py = if cfg!(windows) { "python" } else { "python3" };
    let mut exec = BlenderTier2Executor::for_mock_python(py, script, Duration::from_secs(15));
    let op = LayerBOp {
        handle: "bench_target".into(),
        op: "transform".into(),
        params: BTreeMap::from([("scale".into(), serde_json::json!([1.0, 1.0, 1.0]))]),
        ..LayerBOp::default()
    };
    let warm = exec
        .apply_layer_b("bench_warmup", &op)
        .and_then(|_| exec.commit("bench_warmup"));
    if let Err(err) = warm {
        exec.shutdown();
        return Err(format!("ipc_worker_roundtrip warmup failed: {err}"));
    }
    let res = measure("ipc_worker_roundtrip", iters, 100_000, |i| {
        let tx = format!("bench_tx_{i}");
        exec.apply_layer_b(&tx, &op)?;
        exec.commit(&tx)
    });
    exec.shutdown();
    res
}

pub fn run_profile_suite(
    iters: usize,
    worker_script: Option<&Path>,
) -> Result<ProfileReport, String> {
    if iters == 0 {
        return Err("iters must be >= 1".into());
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("formax_bench_prof_{}_{seq}", std::process::id()));
    fs::create_dir_all(&dir).map_err(|e| format!("temp dir {}: {e}", dir.display()))?;
    let tmp = TempDirGuard(dir);
    let (single_png, contact_png) = (tmp.0.join("single.png"), tmp.0.join("contact_6up.png"));
    let objs: Vec<SceneObjectBounds> = [
        (
            "plinth",
            [[-1.5, -1.5, 0.0], [1.5, 1.5, 0.2]],
            [160, 155, 145],
        ),
        (
            "column",
            [[-0.4, -0.4, 0.2], [0.4, 0.4, 2.0]],
            [115, 145, 175],
        ),
        (
            "side_box",
            [[0.7, -0.35, 0.2], [1.3, 0.35, 0.9]],
            [185, 130, 95],
        ),
    ]
    .into_iter()
    .map(|(h, aabb, color)| SceneObjectBounds {
        handle: h.into(),
        aabb,
        color,
    })
    .collect();
    let eval = PrimLayerAEvaluator;
    let mk_a = |h: &str, p: &str| {
        SceneOp::LayerA(LayerAOp {
            handle: h.into(),
            pipe: Some(p.into()),
            ..LayerAOp::default()
        })
    };

    let mut profiles = vec![
        measure("prim_eval_pipe", iters, 25_000, |_| {
            let m = formax_prim::eval_pipe("cyl(r=0.4,h=1.5,seg=16) | translate(0,0,0.75)")
                .map_err(|e| e.to_string())?;
            if m.to_glb_bytes().len() < 28 {
                return Err("empty glb output".into());
            }
            Ok(())
        })?,
        measure("ir_apply_batch", iters, 25_000, |i| {
            let mut store = SceneStore::new(SceneManifest::default()).map_err(|e| e.to_string())?;
            let req = ApplyRequest {
                tx_id: format!("prof_tx_{i}"),
                state_layer: String::new(),
                ops: vec![
                    mk_a("base", "box(w=2.0,d=2.0,h=0.2) | translate(0,0,0.1)"),
                    mk_a("pillar", "cyl(r=0.35,h=1.6,seg=12) | translate(0,0,1.0)"),
                ],
                gate: GateConfig::default(),
            };
            let resp = store.apply_batch(req, &eval, &mut NoopTier2Executor);
            if resp.status != "committed" {
                return Err(format!("ir_apply_batch failed: {:?}", resp.error));
            }
            Ok(())
        })?,
        measure("jolteon_render_single", iters, 150_000, |_| {
            render_single(&objs, 128, 128, &single_png)
                .map(|_| ())
                .map_err(|e| e.to_string())
        })?,
        measure("jolteon_contact_6up", iters, 2_000_000, |_| {
            render_contact_6up(&objs, &contact_png)
                .map(|_| ())
                .map_err(|e| e.to_string())
        })?,
    ];
    if let Some(script) = worker_script {
        profiles.push(bench_ipc_worker(iters, script)?);
    }

    let total_profiles = profiles.len();
    let passed_profiles = profiles.iter().filter(|p| p.pass).count();
    Ok(ProfileReport {
        iters,
        total_profiles,
        passed_profiles,
        pass: passed_profiles == total_profiles,
        profiles,
    })
}
