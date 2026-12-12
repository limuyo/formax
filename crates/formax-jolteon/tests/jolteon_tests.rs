use std::fs::File;
use std::path::Path;
use std::process::{Command, Stdio};

use formax_jolteon::{
    compute_regression_metrics, evaluate_oracle, oracle::count_ws_punct_tokens, render_contact_6up,
    render_hero_crops, render_single, staging_dir, EvalBackend, EvalRequest, FrameMetrics,
    InvariantValue, JolteonError, ProcessEvalWorker, SceneObjectBounds, SoftwareEvalBackend,
    DEFAULT_PSNR_MIN_DB, DEFAULT_SKY_MAE_U8_MAX, TIER2_UNSUPPORTED_FEATURES,
};

fn python_cmd() -> &'static str {
    let candidates: &[&str] = if cfg!(windows) {
        &["python", "python3"]
    } else {
        &["python3", "python"]
    };
    for &cmd in candidates {
        if Command::new(cmd)
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
        {
            return cmd;
        }
    }
    if cfg!(windows) {
        "python"
    } else {
        "python3"
    }
}

fn sample_scene() -> Vec<SceneObjectBounds> {
    vec![
        SceneObjectBounds {
            handle: "o1".into(),
            aabb: [[-0.8, -0.6, 0.0], [0.8, 0.6, 0.9]],
            color: [190, 75, 55],
        },
        SceneObjectBounds {
            handle: "o2".into(),
            aabb: [[1.1, -0.4, 0.0], [1.9, 0.4, 1.3]],
            color: [65, 155, 120],
        },
        SceneObjectBounds {
            handle: "o3".into(),
            aabb: [[-1.8, 0.2, 0.0], [-1.1, 0.9, 0.7]],
            color: [215, 175, 60],
        },
        SceneObjectBounds {
            handle: "o4".into(),
            aabb: [[-0.4, 1.1, 0.0], [0.4, 1.7, 1.1]],
            color: [80, 110, 210],
        },
    ]
}

fn decode_png(path: &Path) -> (u32, u32, Vec<u8>) {
    let file = File::open(path).expect("open png");
    let decoder = png::Decoder::new(file);
    let mut reader = decoder.read_info().expect("read png info");
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).expect("decode png frame");
    assert_eq!(info.color_type, png::ColorType::Rgba);
    buf.truncate(info.buffer_size());
    (info.width, info.height, buf)
}

fn count_distinct_rgb(rgba: &[u8]) -> usize {
    let mut seen = std::collections::HashSet::new();
    for px in rgba.as_chunks::<4>().0 {
        seen.insert((px[0], px[1], px[2]));
    }
    seen.len()
}

#[test]
fn test_staging_dir_is_writable() {
    let dir = staging_dir();
    assert!(dir.is_dir(), "staging_dir must exist: {:?}", dir);
    if Path::new("/dev/shm").is_dir() {
        assert!(
            dir.starts_with("/dev/shm") || dir.starts_with(std::env::temp_dir()),
            "unexpected staging dir: {:?}",
            dir
        );
    }
}

#[test]
fn test_contact_6up_1536x1024_png_and_non_blank() {
    let out = staging_dir().join("test_contact_6up.png");
    let scene = sample_scene();
    let artifact = render_contact_6up(&scene, &out).expect("render_contact_6up");
    assert_eq!(artifact.width, 1536);
    assert_eq!(artifact.height, 1024);

    let (w, h, rgba) = decode_png(&out);
    assert_eq!((w, h), (1536, 1024));
    assert_eq!(rgba.len(), 1536 * 1024 * 4);
    assert!(
        count_distinct_rgb(&rgba) > 10,
        "contact_6up should contain rendered geometry and sky shading, not a blank image"
    );
    let _ = std::fs::remove_file(&out);
}

#[test]
fn test_hero_crops_empty_and_layouts() {
    let scene = sample_scene();
    let empty_out = staging_dir().join("test_hero_empty.png");
    let _ = std::fs::remove_file(&empty_out);

    let empty = render_hero_crops(&scene, &[], &empty_out).expect("empty hero crops");
    assert!(empty.is_none());
    assert!(
        !empty_out.exists(),
        "empty focus_handles must not write file"
    );

    let cases: &[(&[&str], u32, u32, usize)] = &[
        (&["o1"], 512, 512, 1),
        (&["o1", "o2"], 1024, 512, 2),
        (&["o1", "o2", "o3"], 1024, 1024, 3),
        (&["o1", "o2", "o3", "o4"], 1024, 1024, 4),
    ];

    for (idx, (handles, exp_w, exp_h, exp_count)) in cases.iter().enumerate() {
        let out = staging_dir().join(format!("test_hero_{idx}.png"));
        let h_vec: Vec<String> = handles.iter().map(|s| (*s).to_string()).collect();
        let art = render_hero_crops(&scene, &h_vec, &out)
            .expect("hero crops")
            .expect("should return Some");
        assert_eq!((art.width, art.height), (*exp_w, *exp_h));
        assert_eq!(art.handles.len(), *exp_count);
        let (w, h, rgba) = decode_png(&out);
        assert_eq!((w, h), (*exp_w, *exp_h));
        assert!(count_distinct_rgb(&rgba) > 5);
        let _ = std::fs::remove_file(&out);
    }

    let bad = render_hero_crops(&scene, &["o999".into()], &empty_out);
    assert!(matches!(bad, Err(JolteonError::UnknownHandle(_))));
}

#[test]
fn test_render_single_and_software_backend() {
    let scene = sample_scene();
    let out = staging_dir().join("test_single.png");
    let art = render_single(&scene, 256, 256, &out).expect("render_single");
    assert_eq!((art.width, art.height), (256, 256));
    assert!(art.metrics.vis_ok);
    assert_eq!(art.metrics.clip_count, 0);
    let (w, h, rgba) = decode_png(&out);
    assert_eq!((w, h), (256, 256));
    assert!(count_distinct_rgb(&rgba) > 5);
    let _ = std::fs::remove_file(&out);

    let out_sw = staging_dir().join("test_sw_backend.png");
    let mut backend = SoftwareEvalBackend::new(scene);
    assert_eq!(backend.backend_name(), "jolteon_software");
    let resp = backend
        .eval_frame(&EvalRequest {
            scene_path: "mem://scene".into(),
            output_path: out_sw.to_string_lossy().into_owned(),
            width: 128,
            height: 128,
            camera: None,
            tier2_features: vec![],
        })
        .expect("software eval_frame");
    assert!(resp.ok);
    assert!(resp.metrics.is_some());
    let (sw_w, sw_h, _) = decode_png(&out_sw);
    assert_eq!((sw_w, sw_h), (128, 128));
    let _ = std::fs::remove_file(&out_sw);
}

#[test]
fn test_oracle_8_invariants_and_tier2_degradation() {
    let mut metrics = FrameMetrics::passing();
    let report = evaluate_oracle(&metrics, &[]);
    assert_eq!(report.status, "pass");
    assert_eq!(report.invariants.len(), 8);
    assert!(report.advisory.is_empty());
    assert!(report.hints.is_empty());

    // Fail shading/lighting invariants with no Tier-2 features -> hard fail
    metrics.exp_ok = false;
    metrics.furnace_ok = false;
    metrics.var_ok = false;
    metrics.noise_ok = false;
    let hard_fail = evaluate_oracle(&metrics, &[]);
    assert_eq!(hard_fail.status, "fail");
    assert_eq!(hard_fail.invariants.len(), 8);
    assert_eq!(hard_fail.hints.len(), 4);

    // Every Jolteon-unsupported Tier-2 feature defers shading/lighting/noise to advisory -> pass!
    for feat in TIER2_UNSUPPORTED_FEATURES {
        let degraded = evaluate_oracle(&metrics, &[(*feat).to_string()]);
        assert_eq!(
            degraded.status, "pass",
            "Tier-2 feature {feat} must not cause false failure on shading invariants"
        );
        assert_eq!(degraded.invariants.len(), 4);
        assert_eq!(degraded.advisory.len(), 4);
        assert!(degraded.advisory.iter().any(|s| s.starts_with("EXP_OK:")));
        assert!(degraded
            .advisory
            .iter()
            .any(|s| s.starts_with("FURNACE_OK:")));
        assert!(degraded.advisory.iter().any(|s| s.starts_with("VAR_OK:")));
        assert!(degraded.advisory.iter().any(|s| s.starts_with("NOISE_OK:")));
        assert!(degraded.hints.is_empty());
    }

    // Spatial failure STILL fails even when Tier-2 features are present
    metrics.frame_ok = false;
    metrics.crop_margin_pct = 4.2;
    metrics.clip_count = 2;
    let spatial_fail = evaluate_oracle(&metrics, &["MixShader".into(), "LightLinking".into()]);
    assert_eq!(spatial_fail.status, "fail");
    assert_eq!(
        spatial_fail.invariants.get("CLIP"),
        Some(&InvariantValue::Count(2))
    );
    assert_eq!(spatial_fail.hints.len(), 2);

    // Compact text budget check (<= 150 tokens: <= 600 chars and <= 120 ws-punct tokens)
    let worst_case = evaluate_oracle(
        &FrameMetrics {
            cam_clear: false,
            frame_ok: false,
            crop_margin_pct: 12.5,
            clip_count: 5,
            vis_ok: false,
            var_ok: false,
            exp_ok: false,
            mean_luma: 0.01,
            furnace_ok: false,
            noise_ok: false,
            noise_level: 0.42,
        },
        &[],
    );
    let compact = worst_case.to_compact_text();
    assert!(
        compact.chars().count() <= 600,
        "compact text too long: {} chars",
        compact.chars().count()
    );
    let toks = count_ws_punct_tokens(&compact);
    assert!(toks <= 120, "compact text token count too high: {toks}");
}

#[test]
fn test_regression_psnr_and_sky_mae_thresholds() {
    // 100 pixels: 20 sky pixels (first 20), 80 foreground pixels
    let n = 100usize;
    let ref_rgba = vec![100u8; n * 4];
    let mut sky_mask = vec![false; n];
    for m in sky_mask.iter_mut().take(20) {
        *m = true;
    }

    // Exact match -> PSNR = 99.99, sky_mae_u8 = 0.0, pass
    let exact = compute_regression_metrics(
        &ref_rgba,
        &ref_rgba,
        &sky_mask,
        DEFAULT_PSNR_MIN_DB,
        DEFAULT_SKY_MAE_U8_MAX,
    )
    .expect("exact match");
    assert_eq!(exact.psnr_db, 99.99);
    assert_eq!(exact.sky_mae_u8, 0.0);
    assert_eq!(exact.status, "pass");

    // Uniform +1 RGB error -> MSE = 1.0, PSNR = 10*log10(255^2) ~= 48.1308, sky_mae_u8 = 1.0, pass
    let mut plus1 = ref_rgba.clone();
    for px in plus1.as_chunks_mut::<4>().0 {
        px[0] = 101;
        px[1] = 101;
        px[2] = 101;
    }
    let small = compute_regression_metrics(
        &ref_rgba,
        &plus1,
        &sky_mask,
        DEFAULT_PSNR_MIN_DB,
        DEFAULT_SKY_MAE_U8_MAX,
    )
    .expect("small diff");
    let expected_psnr = 10.0 * (255.0_f64 * 255.0).log10();
    assert!((small.psnr_db - expected_psnr).abs() < 1e-6);
    assert!((small.sky_mae_u8 - 1.0).abs() < 1e-6);
    assert_eq!(small.status, "pass");

    // Uniform +10 RGB error -> PSNR ~= 28.13 < 35.0 -> fail
    let mut plus10 = ref_rgba.clone();
    for px in plus10.as_chunks_mut::<4>().0 {
        px[0] = 110;
        px[1] = 110;
        px[2] = 110;
    }
    let psnr_fail = compute_regression_metrics(
        &ref_rgba,
        &plus10,
        &sky_mask,
        DEFAULT_PSNR_MIN_DB,
        DEFAULT_SKY_MAE_U8_MAX,
    )
    .expect("psnr fail");
    assert!(psnr_fail.psnr_db < 35.0);
    assert_eq!(psnr_fail.status, "fail");

    // Sky-only +5 RGB error: overall MSE = 0.2 * 25 = 5.0 -> PSNR ~= 41.14 >= 35.0,
    // but sky_mae_u8 = 5.0 > 2.0 -> MUST fail!
    let mut sky_shift = ref_rgba.clone();
    for i in 0..20 {
        sky_shift[i * 4] = 105;
        sky_shift[i * 4 + 1] = 105;
        sky_shift[i * 4 + 2] = 105;
    }
    let sky_fail = compute_regression_metrics(
        &ref_rgba,
        &sky_shift,
        &sky_mask,
        DEFAULT_PSNR_MIN_DB,
        DEFAULT_SKY_MAE_U8_MAX,
    )
    .expect("sky fail");
    assert!(sky_fail.psnr_db >= 35.0);
    assert!((sky_fail.sky_mae_u8 - 5.0).abs() < 1e-6);
    assert_eq!(sky_fail.status, "fail");
}

#[test]
fn test_process_eval_worker_nul_protocol_and_restart() {
    let python = python_cmd();
    let mock_script = r#"
import sys, json
buf = bytearray()
stdin = sys.stdin.buffer
stdout = sys.stdout.buffer
count = 0
while True:
    b = stdin.read(1)
    if not b:
        break
    if b == b'\x00':
        req = json.loads(buf.decode('utf-8'))
        buf.clear()
        count += 1
        if req.get('scene_path') == 'crash_once' and count == 1:
            sys.exit(1)
        resp = {
            'ok': True,
            'output_path': req['output_path'],
            'render_ms': 7,
            'metrics': None,
            'error': None
        }
        stdout.write(json.dumps(resp).encode('utf-8') + b'\x00')
        stdout.flush()
    else:
        buf.extend(b)
"#;

    let mut worker =
        ProcessEvalWorker::with_args(python, vec!["-u".into(), "-c".into(), mock_script.into()]);
    assert_eq!(worker.backend_name(), "jolteon_process");

    // 1st request: normal resident round-trip
    let out_a = staging_dir().join("test_worker_a.png");
    let out_a_str = out_a.to_string_lossy().into_owned();
    let r1 = worker
        .eval_frame(&EvalRequest {
            scene_path: "scene_a.glb".into(),
            output_path: out_a_str.clone(),
            width: 512,
            height: 512,
            camera: None,
            tier2_features: vec![],
        })
        .expect("round-trip 1");
    assert!(r1.ok);
    assert_eq!(r1.output_path.as_deref(), Some(out_a_str.as_str()));
    assert_eq!(r1.render_ms, 7);

    // 2nd request on same resident process
    let out_b = staging_dir().join("test_worker_b.png");
    let out_b_str = out_b.to_string_lossy().into_owned();
    let r2 = worker
        .eval_frame(&EvalRequest {
            scene_path: "scene_b.glb".into(),
            output_path: out_b_str.clone(),
            width: 512,
            height: 512,
            camera: None,
            tier2_features: vec![],
        })
        .expect("round-trip 2");
    assert!(r2.ok);
    assert_eq!(r2.output_path.as_deref(), Some(out_b_str.as_str()));

    // Simulate crash on first process with a fresh worker that exits on count == 1,
    // wait: if it crashes on count == 1 every time with 'crash_once', the retry would also get count == 1!
    // Let's test restart by using a state file that crashes only once across respawns.
    let marker = staging_dir().join(format!(
        "test_worker_crash_once_{}.flag",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&marker);
    let crash_once_script = format!(
        r#"
import os, sys, json
marker = {marker:?}
buf = bytearray()
stdin = sys.stdin.buffer
stdout = sys.stdout.buffer
while True:
    b = stdin.read(1)
    if not b:
        break
    if b == b'\x00':
        req = json.loads(buf.decode('utf-8'))
        buf.clear()
        if not os.path.exists(marker):
            open(marker, 'w').write('crashed')
            sys.exit(1)
        resp = {{'ok': True, 'output_path': req['output_path'], 'render_ms': 11, 'metrics': None, 'error': None}}
        stdout.write(json.dumps(resp).encode('utf-8') + b'\x00')
        stdout.flush()
    else:
        buf.extend(b)
"#,
        marker = marker.to_string_lossy()
    );

    let mut resilient =
        ProcessEvalWorker::with_args(python, vec!["-u".into(), "-c".into(), crash_once_script]);
    let out_c = staging_dir().join("test_worker_c.png");
    let out_c_str = out_c.to_string_lossy().into_owned();
    let r3 = resilient
        .eval_frame(&EvalRequest {
            scene_path: "scene_c.glb".into(),
            output_path: out_c_str.clone(),
            width: 256,
            height: 256,
            camera: None,
            tier2_features: vec![],
        })
        .expect("worker must auto-restart after crash");
    assert!(r3.ok);
    assert_eq!(r3.output_path.as_deref(), Some(out_c_str.as_str()));
    assert_eq!(r3.render_ms, 11);
    let _ = std::fs::remove_file(&marker);
}
