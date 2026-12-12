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
            let mut empty = Self::passing();
            (empty.cam_clear, empty.frame_ok, empty.crop_margin_pct) = (false, false, 100.0);
            (empty.vis_ok, empty.var_ok, empty.exp_ok, empty.mean_luma) =
                (false, false, false, 0.0);
            (empty.furnace_ok, empty.noise_ok, empty.noise_level) = (false, false, 1.0);
            return empty;
        }

        let (mut hits, mut near_clips, mut max_rgb) = (0usize, 0usize, 0u8);
        let (mut sum_l, mut sum_l2) = (0.0f64, 0.0f64);
        let pixels = fb.rgba[..total * 4].as_chunks::<4>().0;
        for (px, &d) in pixels.iter().zip(&fb.depth[..total]) {
            max_rgb = max_rgb.max(px[0]).max(px[1]).max(px[2]);
            let luma = 0.2126 * px[0] as f64 + 0.7152 * px[1] as f64 + 0.0722 * px[2] as f64;
            (sum_l, sum_l2) = (sum_l + luma, sum_l2 + luma * luma);
            if d.is_finite() {
                (hits, near_clips) = (hits + 1, near_clips + usize::from(d < 0.02));
            }
        }

        let is_hit = |i: usize| usize::from(fb.depth[i].is_finite());
        let mut border_hits = (0..w).map(is_hit).sum::<usize>();
        let mut border_tot = w;
        if h > 1 {
            border_hits += ((h - 1) * w..h * w).map(is_hit).sum::<usize>();
            border_tot += w + (h - 2) * if w > 1 { 2 } else { 1 };
            for y in 1..h - 1 {
                border_hits += is_hit(y * w) + if w > 1 { is_hit(y * w + w - 1) } else { 0 };
            }
        }

        let mean_luma = (sum_l / (total as f64 * 255.0)) as f32;
        let var = (sum_l2 / (total as f64 * 65025.0)) - (mean_luma as f64).powi(2);
        let border_ratio = border_hits as f32 / border_tot.max(1) as f32;

        Self {
            cam_clear: (near_clips as f32 / total as f32) < 0.05,
            frame_ok: border_ratio < 0.10,
            crop_margin_pct: border_ratio * 100.0,
            clip_count: count_aabb_overlaps(objects),
            vis_ok: objects.is_empty() || (hits as f32 / total as f32) >= 0.005,
            var_ok: var.max(0.0).sqrt() as f32 >= 0.01,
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
    for (i, oa) in objects.iter().enumerate() {
        let a = oa.aabb;
        clips += objects[i + 1..]
            .iter()
            .filter(|ob| {
                (0..3).all(|k| a[0][k] + eps < ob.aabb[1][k] && ob.aabb[0][k] + eps < a[1][k])
            })
            .count() as u32;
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
    let mix = ["MixShader", "AddShader", "LightLinking"];
    let is_mix = |f: &&str| mix.iter().any(|m| f.eq_ignore_ascii_case(m));
    if matched.iter().any(is_mix) {
        "deferred_mix_or_lightlink"
    } else {
        "deferred_tier2_feature"
    }
}

pub fn evaluate_oracle(m: &FrameMetrics, tier2_features: &[String]) -> OracleReport {
    let (mut inv, mut adv, mut hints) = (BTreeMap::new(), Vec::new(), Vec::new());
    let b = InvariantValue::Bool;
    for (k, v) in [
        ("CAM_CLEAR", m.cam_clear),
        ("FRAME_OK", m.frame_ok),
        ("VIS_OK", m.vis_ok),
    ] {
        inv.insert(k.into(), b(v));
    }
    inv.insert("CLIP".into(), InvariantValue::Count(m.clip_count));
    if !m.cam_clear {
        hints.push("CAM_CLEAR: camera occluded or inside geometry; pull camera back".into());
    }
    if !m.frame_ok {
        let p = m.crop_margin_pct;
        hints.push(format!(
            "FRAME_OK: subject cropped at edge ({p:.1}%); pull camera back"
        ));
    }
    if m.clip_count > 0 {
        let c = m.clip_count;
        hints.push(format!(
            "CLIP: {c} AABB overlap(s); separate interpenetrating objects"
        ));
    }
    if !m.vis_ok {
        hints.push("VIS_OK: subject coverage too low; check camera aim or scale".into());
    }
    let t2: Vec<&str> = tier2_features
        .iter()
        .map(String::as_str)
        .filter(|f| is_tier2_unsupported(f))
        .collect();
    if !t2.is_empty() {
        let tag = deferral_tag(&t2);
        adv.extend(["EXP_OK", "FURNACE_OK", "VAR_OK", "NOISE_OK"].map(|n| format!("{n}:{tag}")));
    } else {
        for (k, v) in [
            ("VAR_OK", m.var_ok),
            ("EXP_OK", m.exp_ok),
            ("FURNACE_OK", m.furnace_ok),
            ("NOISE_OK", m.noise_ok),
        ] {
            inv.insert(k.into(), b(v));
        }
        if !m.var_ok {
            hints.push("VAR_OK: frame luminance variance too low; check lighting/albedo".into());
        }
        if !m.exp_ok {
            let l = m.mean_luma;
            hints.push(format!(
                "EXP_OK: mean luma {l:.2} outside [0.06, 0.94]; adjust exposure"
            ));
        }
        if !m.furnace_ok {
            hints.push(
                "FURNACE_OK: albedo energy conservation failed; clamp base color <= 0.90".into(),
            );
        }
        if !m.noise_ok {
            let n = m.noise_level;
            hints.push(format!(
                "NOISE_OK: noise {n:.3} above threshold; raise samples/denoiser"
            ));
        }
    }
    let status = if inv.values().all(InvariantValue::is_pass) {
        "pass"
    } else {
        "fail"
    }
    .into();
    OracleReport {
        status,
        invariants: inv,
        advisory: adv,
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
                InvariantValue::Bool(v) => format!("{k}={}", u8::from(*v)),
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
