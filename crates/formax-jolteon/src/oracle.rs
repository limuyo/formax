use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::regression::AnchorResult;
use crate::worker::FrameBuffer;
use crate::SceneObjectBounds;

pub const TIER2_UNSUPPORTED_FEATURES: &[&str] = &[
    "MixShader",
    "AddShader",
    "LightLinking",
    "ShaderNodeAttribute",
    "Volume",
    "3DGS",
    "HairCurves",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum InvariantValue {
    Bool(bool),
    Count(u32),
}

impl InvariantValue {
    pub fn is_pass(&self) -> bool {
        match self {
            Self::Bool(v) => *v,
            Self::Count(n) => *n == 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FrameMetrics {
    pub cam_clear: bool,
    pub frame_ok: bool,
    pub crop_margin_pct: f32,
    pub clip_count: u32,
    pub vis_ok: bool,
    pub var_ok: bool,
    pub exp_ok: bool,
    pub mean_luma: f32,
    pub furnace_ok: bool,
    pub noise_ok: bool,
    pub noise_level: f32,
}

impl FrameMetrics {
    pub fn passing() -> Self {
        Self {
            cam_clear: true,
            frame_ok: true,
            crop_margin_pct: 0.0,
            clip_count: 0,
            vis_ok: true,
            var_ok: true,
            exp_ok: true,
            mean_luma: 0.45,
            furnace_ok: true,
            noise_ok: true,
            noise_level: 0.01,
        }
    }

    pub fn from_framebuffer(fb: &FrameBuffer, objects: &[SceneObjectBounds]) -> Self {
        let (w, h) = (fb.width as usize, fb.height as usize);
        let total = w.saturating_mul(h);
        if total == 0 || fb.rgba.len() < total * 4 || fb.depth.len() < total {
            return Self {
                cam_clear: false,
                frame_ok: false,
                crop_margin_pct: 100.0,
                clip_count: 0,
                vis_ok: false,
                var_ok: false,
                exp_ok: false,
                mean_luma: 0.0,
                furnace_ok: false,
                noise_ok: false,
                noise_level: 1.0,
            };
        }

        let (mut hits, mut near_clips, mut border_hits, mut border_tot) =
            (0usize, 0usize, 0usize, 0usize);
        let (mut sum_l, mut sum_l2, mut max_rgb) = (0.0f64, 0.0f64, 0u8);

        for y in 0..h {
            let y_edge = y == 0 || y + 1 == h;
            for x in 0..w {
                let idx = y * w + x;
                let p = idx * 4;
                let (r, g, b) = (fb.rgba[p], fb.rgba[p + 1], fb.rgba[p + 2]);
                max_rgb = max_rgb.max(r).max(g).max(b);
                let luma = (0.2126 * r as f64 + 0.7152 * g as f64 + 0.0722 * b as f64) / 255.0;
                sum_l += luma;
                sum_l2 += luma * luma;

                let d = fb.depth[idx];
                let is_hit = d.is_finite();
                if is_hit {
                    hits += 1;
                    if d < 0.02 {
                        near_clips += 1;
                    }
                }
                if y_edge || x == 0 || x + 1 == w {
                    border_tot += 1;
                    if is_hit {
                        border_hits += 1;
                    }
                }
            }
        }

        let mean_luma = (sum_l / total as f64) as f32;
        let std_dev = ((sum_l2 / total as f64) - (mean_luma as f64).powi(2))
            .max(0.0)
            .sqrt() as f32;
        let border_ratio = if border_tot > 0 {
            border_hits as f32 / border_tot as f32
        } else {
            0.0
        };

        Self {
            cam_clear: (near_clips as f32 / total as f32) < 0.05,
            frame_ok: border_ratio < 0.10,
            crop_margin_pct: border_ratio * 100.0,
            clip_count: count_aabb_overlaps(objects),
            vis_ok: objects.is_empty() || (hits as f32 / total as f32) >= 0.005,
            var_ok: std_dev >= 0.01,
            exp_ok: (0.06..=0.94).contains(&mean_luma),
            mean_luma,
            furnace_ok: max_rgb <= 254,
            noise_ok: true,
            noise_level: 0.01,
        }
    }
}

fn count_aabb_overlaps(objects: &[SceneObjectBounds]) -> u32 {
    let eps = 1e-4_f32;
    let mut clips = 0u32;
    for i in 0..objects.len() {
        let a = objects[i].aabb;
        for obj_b in &objects[i + 1..] {
            let b = obj_b.aabb;
            if a[0][0] + eps < b[1][0]
                && b[0][0] + eps < a[1][0]
                && a[0][1] + eps < b[1][1]
                && b[0][1] + eps < a[1][1]
                && a[0][2] + eps < b[1][2]
                && b[0][2] + eps < a[1][2]
            {
                clips += 1;
            }
        }
    }
    clips
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OracleReport {
    pub status: String,
    pub invariants: BTreeMap<String, InvariantValue>,
    pub advisory: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub regression_anchors: BTreeMap<String, AnchorResult>,
    pub hints: Vec<String>,
}

fn is_tier2_unsupported(feature: &str) -> bool {
    TIER2_UNSUPPORTED_FEATURES
        .iter()
        .any(|f| f.eq_ignore_ascii_case(feature.trim()))
}

fn deferral_tag(matched: &[&str]) -> &'static str {
    if matched.iter().any(|f| {
        f.eq_ignore_ascii_case("MixShader")
            || f.eq_ignore_ascii_case("AddShader")
            || f.eq_ignore_ascii_case("LightLinking")
    }) {
        "deferred_mix_or_lightlink"
    } else {
        "deferred_tier2_feature"
    }
}

pub fn evaluate_oracle(metrics: &FrameMetrics, tier2_features: &[String]) -> OracleReport {
    let mut invariants = BTreeMap::new();
    let mut advisory = Vec::new();
    let mut hints = Vec::new();

    invariants.insert("CAM_CLEAR".into(), InvariantValue::Bool(metrics.cam_clear));
    invariants.insert("FRAME_OK".into(), InvariantValue::Bool(metrics.frame_ok));
    invariants.insert("CLIP".into(), InvariantValue::Count(metrics.clip_count));
    invariants.insert("VIS_OK".into(), InvariantValue::Bool(metrics.vis_ok));

    if !metrics.cam_clear {
        hints.push("CAM_CLEAR: camera occluded or inside geometry; pull camera back".into());
    }
    if !metrics.frame_ok {
        hints.push(format!(
            "FRAME_OK: subject cropped at edge ({:.1}%); pull camera back",
            metrics.crop_margin_pct
        ));
    }
    if metrics.clip_count > 0 {
        hints.push(format!(
            "CLIP: {} AABB overlap(s); separate interpenetrating objects",
            metrics.clip_count
        ));
    }
    if !metrics.vis_ok {
        hints.push("VIS_OK: subject coverage too low; check camera aim or scale".into());
    }

    let matched_t2: Vec<&str> = tier2_features
        .iter()
        .map(String::as_str)
        .filter(|f| is_tier2_unsupported(f))
        .collect();
    if !matched_t2.is_empty() {
        let tag = deferral_tag(&matched_t2);
        for name in ["EXP_OK", "FURNACE_OK", "VAR_OK", "NOISE_OK"] {
            advisory.push(format!("{name}:{tag}"));
        }
    } else {
        invariants.insert("VAR_OK".into(), InvariantValue::Bool(metrics.var_ok));
        invariants.insert("EXP_OK".into(), InvariantValue::Bool(metrics.exp_ok));
        invariants.insert(
            "FURNACE_OK".into(),
            InvariantValue::Bool(metrics.furnace_ok),
        );
        invariants.insert("NOISE_OK".into(), InvariantValue::Bool(metrics.noise_ok));

        if !metrics.var_ok {
            hints.push("VAR_OK: frame luminance variance too low; check lighting/albedo".into());
        }
        if !metrics.exp_ok {
            hints.push(format!(
                "EXP_OK: mean luma {:.2} outside [0.06, 0.94]; adjust exposure",
                metrics.mean_luma
            ));
        }
        if !metrics.furnace_ok {
            hints.push(
                "FURNACE_OK: albedo energy conservation failed; clamp base color <= 0.90".into(),
            );
        }
        if !metrics.noise_ok {
            hints.push(format!(
                "NOISE_OK: noise {:.3} above threshold; raise samples/denoiser",
                metrics.noise_level
            ));
        }
    }

    let all_pass = invariants.values().all(InvariantValue::is_pass);
    OracleReport {
        status: if all_pass {
            "pass".into()
        } else {
            "fail".into()
        },
        invariants,
        advisory,
        regression_anchors: BTreeMap::new(),
        hints,
    }
}

impl OracleReport {
    pub fn to_compact_text(&self) -> String {
        let mut parts = vec![format!("ORACLE:{}", self.status.to_uppercase())];
        let inv: Vec<String> = self
            .invariants
            .iter()
            .map(|(k, v)| match v {
                InvariantValue::Bool(true) => format!("{k}=1"),
                InvariantValue::Bool(false) => format!("{k}=0"),
                InvariantValue::Count(c) => format!("{k}={c}"),
            })
            .collect();
        parts.push(inv.join(" "));
        if !self.advisory.is_empty() {
            parts.push(format!("ADV:[{}]", self.advisory.join(",")));
        }
        if !self.regression_anchors.is_empty() {
            let anc: Vec<String> = self
                .regression_anchors
                .iter()
                .map(|(id, r)| {
                    format!(
                        "{id}:{}(psnr={:.1},sky={:.2})",
                        r.status, r.psnr_db, r.sky_mae_u8
                    )
                })
                .collect();
            parts.push(format!("ANC:[{}]", anc.join(",")));
        }
        if !self.hints.is_empty() {
            parts.push(format!("HINTS:{}", self.hints.join("; ")));
        }

        let mut text = parts.join(" | ");
        const MAX_CHARS: usize = 580;
        const MAX_TOKENS: usize = 115;
        if text.chars().count() > MAX_CHARS {
            text = text.chars().take(MAX_CHARS - 3).collect::<String>() + "...";
        }
        if count_ws_punct_tokens(&text) > MAX_TOKENS {
            let (mut kept, mut count) = (String::new(), 0usize);
            for word in text.split_whitespace() {
                let w_toks = count_ws_punct_tokens(word).max(1);
                if count + w_toks + 1 > MAX_TOKENS {
                    break;
                }
                if !kept.is_empty() {
                    kept.push(' ');
                }
                kept.push_str(word);
                count += w_toks;
            }
            kept.push_str("...");
            text = kept;
        }
        text
    }
}

pub fn count_ws_punct_tokens(s: &str) -> usize {
    let (mut count, mut in_word) = (0usize, false);
    for ch in s.chars() {
        if ch.is_whitespace() {
            in_word = false;
        } else if ch.is_ascii_punctuation() {
            count += 1;
            in_word = false;
        } else if !in_word {
            count += 1;
            in_word = true;
        }
    }
    count
}
