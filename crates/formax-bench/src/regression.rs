use crate::profile::PrimLayerAEvaluator;
use formax_ir::{
    ApplyRequest, GateConfig, LayerAOp, LayerBOp, NoopTier2Executor, SceneManifest, SceneOp,
    SceneStore, ShaderNode,
};
use formax_jolteon::{
    compute_regression_metrics, evaluate_oracle, CameraView, FrameMetrics, InvariantValue,
    SceneObjectBounds, SoftwareEvalBackend, DEFAULT_PSNR_MIN_DB, DEFAULT_SKY_MAE_U8_MAX,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

const RENDER_SIZE: u32 = 128;

type ObjectPipe = (&'static str, &'static str);
type SceneSpec = (&'static str, &'static [ObjectPipe], ExpectedOracle);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SceneRegressionResult {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub fnv1a_64: String,
    pub deterministic: bool,
    pub self_psnr_db: f64,
    pub self_sky_mae_u8: f64,
    pub perturbation_detected: bool,
    pub perturbed_psnr_db: f64,
    pub oracle_status: String,
    pub clip_count: u32,
    pub advisory: Vec<String>,
    pub oracle_matched: bool,
    pub pass: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RegressionReport {
    pub total_scenes: usize,
    pub passed_scenes: usize,
    pub pass: bool,
    pub scenes: Vec<SceneRegressionResult>,
}

#[derive(Clone, Copy)]
enum ExpectedOracle {
    Pass,
    FailWithClip,
    PassWithAdvisory(&'static str),
}

struct CanonicalSceneSpec {
    name: &'static str,
    ops: Vec<SceneOp>,
    expected: ExpectedOracle,
}

pub fn fnv1a_64_hex(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

fn scene_a(
    name: &'static str,
    pairs: &[ObjectPipe],
    expected: ExpectedOracle,
) -> CanonicalSceneSpec {
    let ops = pairs
        .iter()
        .map(|&(h, p)| {
            SceneOp::LayerA(LayerAOp {
                handle: h.into(),
                pipe: Some(p.into()),
                ..LayerAOp::default()
            })
        })
        .collect();
    CanonicalSceneSpec {
        name,
        ops,
        expected,
    }
}

fn canonical_scenes() -> Vec<CanonicalSceneSpec> {
    const SPECS: &[SceneSpec] = &[
        (
            "tower_plaza",
            &[
                ("plaza_slab", "box(4,4,0.2)|translate(0,0,0.1)"),
                ("central_tower", "cyl(0.55,2.4,16)|translate(0,0,1.4)"),
                ("flank_pavilion", "box(0.9,0.9,0.9)|translate(1.3,0.4,0.65)"),
            ],
            ExpectedOracle::Pass,
        ),
        (
            "arch_corridor",
            &[
                ("pillar_left", "box(0.5,0.6,2.0)|translate(-1.0,0,1.0)"),
                ("pillar_right", "box(0.5,0.6,2.0)|translate(1.0,0,1.0)"),
                ("lintel_beam", "box(2.6,0.6,0.4)|translate(0,0,2.2)"),
            ],
            ExpectedOracle::Pass,
        ),
        (
            "stacked_monolith",
            &[
                ("tier_base", "box(2.2,2.2,0.6)|translate(0,0,0.3)"),
                ("tier_mid", "box(1.5,1.5,0.8)|translate(0,0,1.0)"),
                ("tier_crown", "cone(0.55,0.9,16)|translate(0,0,1.85)"),
            ],
            ExpectedOracle::Pass,
        ),
        (
            "overlap_clip_canary",
            &[
                ("block_a", "box(1.4,1.4,1.4)|translate(0,0,0.7)"),
                ("block_b", "box(1.4,1.4,1.4)|translate(0.5,0.2,0.7)"),
            ],
            ExpectedOracle::FailWithClip,
        ),
    ];
    let mut out: Vec<CanonicalSceneSpec> = SPECS
        .iter()
        .map(|&(name, pairs, exp)| scene_a(name, pairs, exp))
        .collect();
    let mix_node = ShaderNode {
        id: "mix_0".into(),
        node_type: "ShaderNodeMixShader".into(),
        inputs: BTreeMap::from([("Fac".into(), serde_json::json!(0.5))]),
    };
    let mut t2 = scene_a(
        "tier2_shader_mix",
        &[("hero_box", "box(1.2,1.2,1.2)|translate(0,0,0.6)")],
        ExpectedOracle::PassWithAdvisory("deferred_mix_or_lightlink"),
    );
    t2.ops.push(SceneOp::LayerB(LayerBOp {
        handle: "hero_box".into(),
        op: "shader_graph".into(),
        nodes: vec![mix_node],
        output: Some("mix_0".into()),
        ..LayerBOp::default()
    }));
    out.push(t2);
    out
}

fn framing_camera(objects: &[SceneObjectBounds]) -> CameraView {
    let (mut mn, mut mx) = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
    for obj in objects {
        for a in 0..3 {
            (mn[a], mx[a]) = (mn[a].min(obj.aabb[0][a]), mx[a].max(obj.aabb[1][a]));
        }
    }
    let c = [0, 1, 2].map(|a| (mn[a] + mx[a]) * 0.5);
    let d = [0, 1, 2].map(|a| mx[a] - mn[a]);
    let dist = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt().max(0.2) * 1.55;
    CameraView::perspective(
        [c[0] + dist * 0.65, c[1] - dist * 0.65, c[2] + dist * 0.50],
        c,
        [0.0, 0.0, 1.0],
        45.0,
    )
}

fn eval_scene(spec: CanonicalSceneSpec) -> Result<SceneRegressionResult, String> {
    const PAL: [[u8; 3]; 5] = [
        [165, 155, 140],
        [110, 145, 175],
        [185, 130, 95],
        [120, 165, 130],
        [155, 125, 170],
    ];
    let mut store = SceneStore::new(SceneManifest::default()).map_err(|e| e.to_string())?;
    let req = ApplyRequest {
        tx_id: format!("reg_{}", spec.name),
        state_layer: String::new(),
        ops: spec.ops,
        gate: GateConfig::default(),
    };
    let resp = store.apply_batch(req, &PrimLayerAEvaluator, &mut NoopTier2Executor);
    if resp.status != "committed" {
        return Err(format!("scene '{}' failed: {:?}", spec.name, resp.error));
    }

    let mut objects = Vec::new();
    let mut t2_set = BTreeSet::new();
    for (idx, rec) in store.state().objects.values().enumerate() {
        objects.push(SceneObjectBounds {
            handle: rec.handle.clone(),
            aabb: rec.aabb,
            color: PAL[idx % PAL.len()],
        });
        t2_set.extend(rec.tier2_features.iter().cloned());
    }
    let t2_feats: Vec<String> = t2_set.into_iter().collect();

    let cam = framing_camera(&objects);
    let fb1 = SoftwareEvalBackend::render_view(&objects, &cam, RENDER_SIZE, RENDER_SIZE);
    let fb2 = SoftwareEvalBackend::render_view(&objects, &cam, RENDER_SIZE, RENDER_SIZE);
    let (digest1, digest2) = (fnv1a_64_hex(&fb1.rgba), fnv1a_64_hex(&fb2.rgba));
    let deterministic = fb1.rgba == fb2.rgba && digest1 == digest2;

    let cmp = |rhs: &[u8]| {
        compute_regression_metrics(
            &fb1.rgba,
            rhs,
            &fb1.sky_mask,
            DEFAULT_PSNR_MIN_DB,
            DEFAULT_SKY_MAE_U8_MAX,
        )
        .map_err(|e| e.to_string())
    };
    let self_anc = cmp(&fb2.rgba)?;
    let self_ok =
        self_anc.psnr_db >= 99.0 && self_anc.sky_mae_u8 == 0.0 && self_anc.status == "pass";

    let mut perturbed = fb1.rgba.clone();
    for px in perturbed.as_chunks_mut::<4>().0 {
        for ch in &mut px[..3] {
            *ch = if *ch <= 215 { *ch + 40 } else { *ch - 40 };
        }
    }
    let pert_anc = cmp(&perturbed)?;
    let perturbation_detected = pert_anc.status != "pass" || pert_anc.psnr_db < DEFAULT_PSNR_MIN_DB;

    let oracle = evaluate_oracle(&FrameMetrics::from_framebuffer(&fb1, &objects), &t2_feats);
    let clip_count = match oracle.invariants.get("CLIP") {
        Some(InvariantValue::Count(n)) => *n,
        _ => 0,
    };
    let oracle_matched = match spec.expected {
        ExpectedOracle::Pass => oracle.status == "pass" && clip_count == 0,
        ExpectedOracle::FailWithClip => oracle.status == "fail" && clip_count >= 1,
        ExpectedOracle::PassWithAdvisory(needle) => {
            oracle.status == "pass" && oracle.advisory.iter().any(|a| a.contains(needle))
        }
    };

    Ok(SceneRegressionResult {
        name: spec.name.to_string(),
        width: fb1.width,
        height: fb1.height,
        fnv1a_64: digest1,
        deterministic,
        self_psnr_db: self_anc.psnr_db,
        self_sky_mae_u8: self_anc.sky_mae_u8,
        perturbation_detected,
        perturbed_psnr_db: pert_anc.psnr_db,
        oracle_status: oracle.status,
        clip_count,
        advisory: oracle.advisory,
        oracle_matched,
        pass: deterministic && self_ok && perturbation_detected && oracle_matched,
    })
}

pub fn run_regression_suite() -> Result<RegressionReport, String> {
    let scenes: Vec<SceneRegressionResult> = canonical_scenes()
        .into_iter()
        .map(eval_scene)
        .collect::<Result<_, _>>()?;
    let total_scenes = scenes.len();
    let passed_scenes = scenes.iter().filter(|s| s.pass).count();
    Ok(RegressionReport {
        total_scenes,
        passed_scenes,
        pass: passed_scenes == total_scenes,
        scenes,
    })
}
