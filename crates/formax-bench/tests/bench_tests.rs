use formax_bench::{compute_latency_stats, run_profile_suite, run_regression_suite};
use std::path::PathBuf;
use std::process::Command;

fn worker_script_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../workers/blender_worker.py")
}

#[test]
fn compute_latency_stats_handles_percentiles_and_edge_cases() {
    let empty = compute_latency_stats("empty_op", &[], 1_000);
    assert_eq!(empty.iters, 0);
    assert_eq!(empty.min_us, 0);
    assert_eq!(empty.p50_us, 0);
    assert_eq!(empty.p95_us, 0);
    assert_eq!(empty.p99_us, 0);
    assert!(!empty.pass);

    let single = compute_latency_stats("single_op", &[420], 500);
    assert_eq!(single.iters, 1);
    assert_eq!(single.min_us, 420);
    assert_eq!(single.p50_us, 420);
    assert_eq!(single.p95_us, 420);
    assert_eq!(single.p99_us, 420);
    assert!((single.mean_us - 420.0).abs() < 1e-6);
    assert!(single.pass);

    let mut samples: Vec<u64> = (1..=100).rev().collect();
    let stats = compute_latency_stats("hundred_op", &samples, 95);
    assert_eq!(stats.iters, 100);
    assert_eq!(stats.min_us, 1);
    assert_eq!(stats.p50_us, 50);
    assert_eq!(stats.p95_us, 95);
    assert_eq!(stats.p99_us, 99);
    assert!(stats.pass);

    samples.push(500);
    let over_budget = compute_latency_stats("over_budget_op", &samples, 50);
    assert!(!over_budget.pass);
}

#[test]
fn regression_suite_passes_all_five_canonical_scenes() {
    let report = run_regression_suite().expect("regression suite should succeed");
    assert_eq!(report.total_scenes, 5);
    assert_eq!(report.passed_scenes, 5);
    assert!(report.pass);

    for scene in &report.scenes {
        assert!(
            scene.deterministic,
            "scene {} not deterministic",
            scene.name
        );
        assert!(
            scene.self_psnr_db >= 99.0,
            "scene {} self PSNR too low: {}",
            scene.name,
            scene.self_psnr_db
        );
        assert_eq!(scene.self_sky_mae_u8, 0.0);
        assert!(
            scene.perturbation_detected,
            "scene {} failed to catch perturbation",
            scene.name
        );
        assert!(scene.oracle_matched, "scene {} oracle mismatch", scene.name);
        assert!(scene.pass, "scene {} did not pass", scene.name);
    }

    let clip_scene = report
        .scenes
        .iter()
        .find(|s| s.name == "overlap_clip_canary")
        .expect("overlap_clip_canary missing");
    assert_eq!(clip_scene.oracle_status, "fail");
    assert!(clip_scene.clip_count >= 1);

    let mix_scene = report
        .scenes
        .iter()
        .find(|s| s.name == "tier2_shader_mix")
        .expect("tier2_shader_mix missing");
    assert!(mix_scene
        .advisory
        .iter()
        .any(|a| a.contains("deferred_mix_or_lightlink")));
}

#[test]
fn profile_suite_passes_all_five_workloads_including_ipc() {
    let script = worker_script_path();
    assert!(
        script.is_file(),
        "blender_worker.py missing at {}",
        script.display()
    );

    let report = run_profile_suite(5, Some(&script)).expect("profile suite should succeed");
    assert_eq!(report.iters, 5);
    assert_eq!(report.total_profiles, 5);
    assert_eq!(report.passed_profiles, 5);
    assert!(report.pass, "profile report failed: {report:?}");

    let names: Vec<&str> = report.profiles.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "prim_eval_pipe",
            "ir_apply_batch",
            "jolteon_render_single",
            "jolteon_contact_6up",
            "ipc_worker_roundtrip",
        ]
    );
}

#[test]
fn cli_binary_regression_and_all_emit_valid_passing_json() {
    let bin = env!("CARGO_BIN_EXE_formax-bench");

    let reg_out = Command::new(bin)
        .arg("--regression")
        .output()
        .expect("failed to execute formax-bench --regression");
    assert!(
        reg_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&reg_out.stderr)
    );
    let reg_json: serde_json::Value =
        serde_json::from_slice(&reg_out.stdout).expect("invalid JSON from --regression");
    assert_eq!(reg_json.get("pass").and_then(|v| v.as_bool()), Some(true));
    assert_eq!(
        reg_json.get("total_scenes").and_then(|v| v.as_u64()),
        Some(5)
    );

    let all_out = Command::new(bin)
        .args(["--all", "--iters", "5"])
        .output()
        .expect("failed to execute formax-bench --all --iters 5");
    assert!(
        all_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&all_out.stderr)
    );
    let all_json: serde_json::Value =
        serde_json::from_slice(&all_out.stdout).expect("invalid JSON from --all");
    assert_eq!(all_json.get("pass").and_then(|v| v.as_bool()), Some(true));
}
