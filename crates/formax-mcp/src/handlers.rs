use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use formax_ir::{
    scene_inspect_json, ApplyRequest, EvaluatedGeometry, InspectRequest, LayerAEvaluator,
    NoopTier2Executor, SceneStore,
};
use formax_jolteon::{
    evaluate_oracle, render_contact_6up, render_hero_crops, render_single, CameraView,
    FrameMetrics, SceneObjectBounds, SoftwareEvalBackend, TIER2_UNSUPPORTED_FEATURES,
};
use formax_prim::{eval_pipe, MeshData};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::schema::IR_GUIDE_MD;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ToolContent {
    Text {
        text: String,
    },
    Image {
        data: String,
        #[serde(rename = "mimeType")]
        mime_type: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallToolResult {
    pub content: Vec<ToolContent>,
    #[serde(rename = "isError")]
    pub is_error: bool,
}

impl CallToolResult {
    pub fn text(text: String, is_error: bool) -> Self {
        Self {
            content: vec![ToolContent::Text { text }],
            is_error,
        }
    }
    pub fn text_ok(text: String) -> Self {
        Self::text(text, false)
    }
    pub fn text_err(text: String) -> Self {
        Self::text(text, true)
    }
}

fn err_json(msg: impl Into<String>) -> CallToolResult {
    CallToolResult::text_err(json!({ "error": msg.into() }).to_string())
}

fn export_fail(format: &str, path: &str, err: impl Into<String>) -> CallToolResult {
    let v = json!({
        "status": "fail", "exit_code": 1, "format": format,
        "output_path": path, "error": err.into(),
    });
    CallToolResult::text_err(v.to_string())
}

fn parse_args<T: for<'de> Deserialize<'de>>(args: Value) -> Result<T, String> {
    let v = if args.is_null() { json!({}) } else { args };
    serde_json::from_value(v).map_err(|e| e.to_string())
}

pub struct PrimLayerAEvaluator;

impl LayerAEvaluator for PrimLayerAEvaluator {
    fn eval_pipe(&self, pipe: &str) -> Result<EvaluatedGeometry, String> {
        let mesh = eval_pipe(pipe).map_err(|e| e.to_string())?;
        Ok(EvaluatedGeometry {
            aabb: mesh.aabb(),
            glb_bytes: mesh.to_glb_bytes(),
        })
    }
}

pub fn call_tool(store: &mut SceneStore, name: &str, args: Value) -> CallToolResult {
    match name {
        "scene_apply" => handle_apply(store, args),
        "scene_inspect" => handle_inspect(store, args),
        "scene_render" => handle_render(store, args),
        "scene_export" => handle_export(store, args),
        other => err_json(format!("unknown tool '{other}'")),
    }
}

fn handle_apply(store: &mut SceneStore, args: Value) -> CallToolResult {
    let req: ApplyRequest = match serde_json::from_value(args) {
        Ok(r) => r,
        Err(e) => {
            return CallToolResult::text_err(
                json!({ "status": "fail", "error": e.to_string() }).to_string(),
            )
        }
    };
    let resp = store.apply_batch(req, &PrimLayerAEvaluator, &mut NoopTier2Executor);
    let is_error = resp.rolled_back || resp.status != "committed";
    CallToolResult::text(
        serde_json::to_string(&resp).unwrap_or_else(|_| "{}".into()),
        is_error,
    )
}

fn handle_inspect(store: &SceneStore, args: Value) -> CallToolResult {
    let req: InspectRequest = match parse_args(args) {
        Ok(r) => r,
        Err(e) => return err_json(e),
    };
    if req.mode == "schema" {
        CallToolResult::text_ok(IR_GUIDE_MD.to_string())
    } else {
        CallToolResult::text_ok(scene_inspect_json(store.state(), &req))
    }
}

#[derive(Debug, Deserialize)]
#[serde(default)]
struct RenderArgs {
    mode: String,
    focus_handles: Vec<String>,
    check_anchors: bool,
    include_image_content: bool,
    output_dir: Option<String>,
    width: u32,
    height: u32,
}

impl Default for RenderArgs {
    fn default() -> Self {
        Self {
            mode: "single".into(),
            focus_handles: Vec::new(),
            check_anchors: false,
            include_image_content: true,
            output_dir: None,
            width: 512,
            height: 512,
        }
    }
}

fn color_for_handle(handle: &str) -> [u8; 3] {
    let h = handle
        .bytes()
        .fold(2166136261u32, |a, b| (a ^ b as u32).wrapping_mul(16777619));
    [
        80 + ((h & 0xFF) as u8 % 140),
        80 + (((h >> 8) & 0xFF) as u8 % 140),
        80 + (((h >> 16) & 0xFF) as u8 % 140),
    ]
}

fn collect_tier2_features(store: &SceneStore) -> Vec<String> {
    let mut set = BTreeSet::new();
    for obj in store.state().objects.values() {
        set.extend(obj.tier2_features.iter().cloned());
        if let Some(sg) = &obj.shader_graph {
            set.extend(sg.detect_tier2_features());
        }
    }
    set.into_iter().collect()
}

fn eval_scene_metrics(bounds: &[SceneObjectBounds], w: u32, h: u32) -> FrameMetrics {
    let (mut min, mut max) = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
    for b in bounds {
        for i in 0..3 {
            min[i] = min[i].min(b.aabb[0][i]);
            max[i] = max[i].max(b.aabb[1][i]);
        }
    }
    let (c, r) = if bounds.is_empty() {
        ([0.0; 3], 1.0)
    } else {
        let c = [0, 1, 2].map(|i| (min[i] + max[i]) * 0.5);
        let d = [0, 1, 2].map(|i| max[i] - min[i]);
        let rad = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt().max(0.2) * 0.5;
        (c, rad)
    };
    let dist = r * 3.1;
    let cam = CameraView::perspective(
        [c[0] + dist * 0.65, c[1] - dist * 0.65, c[2] + dist * 0.50],
        c,
        [0.0, 0.0, 1.0],
        45.0,
    );
    let fb = SoftwareEvalBackend::render_view(bounds, &cam, w.max(1), h.max(1));
    FrameMetrics::from_framebuffer(&fb, bounds)
}

type RenderTuple = (PathBuf, u32, u32, u64, u64, FrameMetrics, Vec<String>);

fn run_render(
    req: &RenderArgs,
    bounds: &[SceneObjectBounds],
    dir: &Path,
    tx: u64,
) -> Result<RenderTuple, String> {
    match req.mode.as_str() {
        "single" => {
            let p = dir.join(format!("single_tx{tx}.png"));
            let a = render_single(bounds, req.width, req.height, &p).map_err(|e| e.to_string())?;
            Ok((
                a.path,
                a.width,
                a.height,
                a.render_ms,
                0,
                a.metrics,
                Vec::new(),
            ))
        }
        "contact_6up" => {
            let p = dir.join(format!("contact_6up_tx{tx}.png"));
            let a = render_contact_6up(bounds, &p).map_err(|e| e.to_string())?;
            Ok((
                a.path,
                a.width,
                a.height,
                a.render_ms,
                0,
                a.metrics,
                Vec::new(),
            ))
        }
        "hero_crops" => {
            if req.focus_handles.is_empty() {
                return Err("hero_crops requires non-empty focus_handles".into());
            }
            let p = dir.join(format!("hero_crops_tx{tx}.png"));
            let a = render_hero_crops(bounds, &req.focus_handles, &p)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "no hero crops generated".to_string())?;
            let metrics = eval_scene_metrics(bounds, req.width, req.height);
            Ok((
                a.path,
                a.width,
                a.height,
                a.hero_crops_ms,
                a.hero_crops_ms,
                metrics,
                a.handles,
            ))
        }
        other => Err(format!("unsupported render mode '{other}'")),
    }
}

/// Strictly read-only: takes `&SceneStore` so it can never mutate or roll back IR.
pub fn handle_render(store: &SceneStore, args: Value) -> CallToolResult {
    let req: RenderArgs = match parse_args(args) {
        Ok(r) => r,
        Err(e) => return err_json(e),
    };
    let out_dir = req
        .output_dir
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("formax-mcp-renders"));
    if let Err(e) = fs::create_dir_all(&out_dir) {
        return err_json(e.to_string());
    }
    let bounds: Vec<SceneObjectBounds> = store
        .state()
        .objects
        .values()
        .map(|o| SceneObjectBounds {
            handle: o.handle.clone(),
            aabb: o.aabb,
            color: color_for_handle(&o.handle),
        })
        .collect();
    let (path, w, h, render_ms, hero_crops_ms, metrics, handles) =
        match run_render(&req, &bounds, &out_dir, store.state().tx_seq) {
            Ok(t) => t,
            Err(e) => return err_json(e),
        };
    let tier2_features = collect_tier2_features(store);
    let oracle = evaluate_oracle(&metrics, &tier2_features);
    let payload = json!({
        "mode": req.mode, "image_path": path.to_string_lossy(),
        "width": w, "height": h, "render_ms": render_ms,
        "hero_crops_ms": hero_crops_ms, "oracle": oracle,
        "oracle_compact": oracle.to_compact_text(), "tier2_features": tier2_features,
        "check_anchors": req.check_anchors,
        "anchor_count": store.state().manifest.regression_anchors.len(), "handles": handles,
    });
    let mut content = vec![ToolContent::Text {
        text: payload.to_string(),
    }];
    if req.include_image_content {
        match fs::read(&path) {
            Ok(b) => content.push(ToolContent::Image {
                data: BASE64.encode(b),
                mime_type: "image/png".into(),
            }),
            Err(e) => return err_json(format!("failed to read rendered png: {e}")),
        }
    }
    CallToolResult {
        content,
        is_error: false,
    }
}

#[derive(Debug, Deserialize)]
#[serde(default)]
struct ExportArgs {
    format: String,
    output_path: String,
}

impl Default for ExportArgs {
    fn default() -> Self {
        Self {
            format: "glb".into(),
            output_path: String::new(),
        }
    }
}

fn write_scene_glb(store: &SceneStore, out_path: &Path) -> Result<(usize, usize, usize), String> {
    let mut combined = MeshData {
        positions: Vec::new(),
        normals: Vec::new(),
        indices: Vec::new(),
    };
    let (mut count, mut omitted) = (0usize, 0usize);
    for obj in store.state().objects.values() {
        let Some(pipe) = obj.pipe.as_deref() else {
            omitted += 1;
            continue;
        };
        let mesh = eval_pipe(pipe).map_err(|e| format!("handle '{}': {e}", obj.handle))?;
        let base = combined.positions.len() as u32;
        combined.positions.extend_from_slice(&mesh.positions);
        combined.normals.extend_from_slice(&mesh.normals);
        combined
            .indices
            .extend(mesh.indices.iter().map(|i| i + base));
        count += 1;
    }
    let glb = combined.to_glb_bytes();
    if let Some(parent) = out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::write(out_path, &glb).map_err(|e| e.to_string())?;
    Ok((glb.len(), count, omitted))
}

pub fn handle_export(store: &SceneStore, args: Value) -> CallToolResult {
    let req: ExportArgs = match parse_args(args) {
        Ok(r) => r,
        Err(e) => return export_fail("unknown", "", e),
    };
    if !req.format.eq_ignore_ascii_case("glb") {
        return export_fail(
            &req.format,
            &req.output_path,
            format!("unsupported export format '{}'", req.format),
        );
    }
    if req.output_path.trim().is_empty() {
        return export_fail("glb", "", "output_path is required");
    }
    let (bytes_written, mesh_count, omitted_count) =
        match write_scene_glb(store, Path::new(&req.output_path)) {
            Ok(v) => v,
            Err(e) => return export_fail("glb", &req.output_path, e),
        };
    let mut reasons: BTreeSet<String> = collect_tier2_features(store)
        .into_iter()
        .filter_map(|f| {
            TIER2_UNSUPPORTED_FEATURES
                .iter()
                .find(|t| t.eq_ignore_ascii_case(f.trim()))
                .map(|c| format!("{c}_flattened_for_glb_export"))
        })
        .collect();
    if omitted_count > 0 {
        reasons.insert("tier2_bpy_geometry_omitted_in_glb".into());
    }
    let degraded_reasons: Vec<String> = reasons.into_iter().collect();
    let is_degraded = !degraded_reasons.is_empty();
    let (status, exit_code) = if is_degraded {
        ("degraded", 3)
    } else {
        ("pass", 0)
    };
    let payload = json!({
        "status": status, "exit_code": exit_code, "format": "glb",
        "output_path": req.output_path, "bytes_written": bytes_written,
        "mesh_count": mesh_count, "degraded_reasons": degraded_reasons,
    });
    CallToolResult::text(payload.to_string(), is_degraded)
}
