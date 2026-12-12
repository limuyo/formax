use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use formax_export::{export_to_file, ExportFormat, NamedMesh};
use formax_ipc::BlenderTier2Executor;
use formax_ir::{
    scene_inspect_json, ApplyRequest, EvaluatedGeometry, G0Violation, InspectRequest,
    LayerAEvaluator, LayerBOp, NoopTier2Executor, Owner, SceneState, SceneStore, Tier2Executor,
};
use formax_jolteon::{
    evaluate_oracle, render_contact_6up, render_hero_crops, render_single, CameraView,
    FrameMetrics, SceneObjectBounds, SoftwareEvalBackend, TIER2_UNSUPPORTED_FEATURES,
};
use formax_prim::{eval_pipe, MeshData};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use std::{env, fmt, fs};

use crate::schema::IR_GUIDE_MD;

pub enum Tier2Backend {
    Noop(NoopTier2Executor),
    Blender(Box<BlenderTier2Executor>),
}

impl Default for Tier2Backend {
    fn default() -> Self {
        Self::noop()
    }
}

impl fmt::Debug for Tier2Backend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Noop(_) => "Tier2Backend::Noop",
            Self::Blender(_) => "Tier2Backend::Blender(..)",
        })
    }
}

impl Tier2Backend {
    pub fn noop() -> Self {
        Self::Noop(NoopTier2Executor)
    }

    pub fn from_env() -> Result<Self, String> {
        let get = |k, d: &str| {
            env::var(k)
                .ok()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| d.into())
        };
        let mode = get("FORMAX_WORKER_MODE", "noop")
            .trim()
            .to_ascii_lowercase();
        let ms: u64 = get("FORMAX_IPC_TIMEOUT_MS", "30000")
            .trim()
            .parse()
            .map_err(|e| format!("invalid FORMAX_IPC_TIMEOUT_MS: {e}"))?;
        let (t, s) = (
            Duration::from_millis(ms),
            get("FORMAX_WORKER_SCRIPT", "workers/blender_worker.py"),
        );
        let py_def = if cfg!(windows) { "python" } else { "python3" };
        match mode.as_str() {
            "noop" => Ok(Self::noop()),
            "mock" => Ok(Self::Blender(Box::new(
                BlenderTier2Executor::for_mock_python(get("FORMAX_PYTHON_BIN", py_def), s, t),
            ))),
            "blender" => Ok(Self::Blender(Box::new(BlenderTier2Executor::for_blender(
                get("FORMAX_BLENDER_BIN", "blender"),
                s,
                t,
            )))),
            other => Err(format!("unsupported FORMAX_WORKER_MODE '{other}'")),
        }
    }

    pub fn export_blend(&mut self, path: &Path) -> Result<usize, String> {
        match self {
            Self::Noop(_) => Err("blend export requires a blender or mock Tier-2 worker".into()),
            Self::Blender(e) => e
                .export_blend(path)
                .map(|r| r.bytes_written)
                .map_err(|e| e.to_string()),
        }
    }
}

macro_rules! fwd_t2 {
    ($($fn:ident($($a:ident: $t:ty),*) -> $r:ty;)*) => {
        $(fn $fn(&mut self, $($a: $t),*) -> $r {
            match self { Self::Noop(e) => e.$fn($($a),*), Self::Blender(e) => e.$fn($($a),*) }
        })*
    };
}

impl Tier2Executor for Tier2Backend {
    fwd_t2! {
        import_frozen_glb(tx: &str, h: &str, glb: &[u8]) -> Result<(), String>;
        apply_layer_b(tx: &str, op: &LayerBOp) -> Result<Vec<String>, String>;
        commit(tx: &str) -> Result<(), String>;
        rollback(tx: &str) -> Result<(), String>;
    }
    fn run_g0(&mut self, tx: &str, state: &SceneState) -> Result<Vec<G0Violation>, String> {
        let Self::Blender(e) = self else {
            return Ok(vec![]);
        };
        let mut f = state.clone();
        Arc::make_mut(&mut f.objects).retain(|_, o| o.owner == Owner::Tier2Bpy);
        if f.objects.is_empty() {
            Ok(vec![])
        } else {
            e.run_g0(tx, &f)
        }
    }
}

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
    serde_json::from_value(if args.is_null() { json!({}) } else { args }).map_err(|e| e.to_string())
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
    call_tool_with_tier2(store, &mut Tier2Backend::noop(), name, args)
}

pub fn call_tool_with_tier2(
    store: &mut SceneStore,
    tier2: &mut Tier2Backend,
    name: &str,
    args: Value,
) -> CallToolResult {
    match name {
        "scene_apply" => handle_apply(store, tier2, args),
        "scene_inspect" => handle_inspect(store, args),
        "scene_render" => handle_render(store, args),
        "scene_export" => handle_export_with_tier2(store, tier2, args),
        other => err_json(format!("unknown tool '{other}'")),
    }
}

fn handle_apply(store: &mut SceneStore, tier2: &mut Tier2Backend, args: Value) -> CallToolResult {
    let req: ApplyRequest = match serde_json::from_value(args) {
        Ok(r) => r,
        Err(e) => {
            return CallToolResult::text_err(
                json!({ "status": "fail", "error": e.to_string() }).to_string(),
            )
        }
    };
    let resp = store.apply_batch(req, &PrimLayerAEvaluator, tier2);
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
    let text = if req.mode == "schema" {
        IR_GUIDE_MD.to_string()
    } else {
        scene_inspect_json(store.state(), &req)
    };
    CallToolResult::text_ok(text)
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RenderArgs {
    mode: Option<String>,
    focus_handles: Vec<String>,
    check_anchors: bool,
    include_image_content: Option<bool>,
    output_dir: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
}

fn color_for_handle(handle: &str) -> [u8; 3] {
    let h = handle
        .bytes()
        .fold(2166136261u32, |a, b| (a ^ b as u32).wrapping_mul(16777619));
    [0, 8, 16].map(|s| 80 + (((h >> s) & 0xFF) as u8 % 140))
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
    let (mut lo, mut hi) = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
    for b in bounds {
        for i in 0..3 {
            lo[i] = lo[i].min(b.aabb[0][i]);
            hi[i] = hi[i].max(b.aabb[1][i]);
        }
    }
    let (c, d) = if bounds.is_empty() {
        ([0.0; 3], 3.1)
    } else {
        let (c, s) = (
            [0, 1, 2].map(|i| (lo[i] + hi[i]) * 0.5),
            [0, 1, 2].map(|i| hi[i] - lo[i]),
        );
        (
            c,
            (s[0] * s[0] + s[1] * s[1] + s[2] * s[2]).sqrt().max(0.2) * 1.55,
        )
    };
    let eye = [c[0] + d * 0.65, c[1] - d * 0.65, c[2] + d * 0.50];
    let cam = CameraView::perspective(eye, c, [0.0, 0.0, 1.0], 45.0);
    let fb = SoftwareEvalBackend::render_view(bounds, &cam, w.max(1), h.max(1));
    FrameMetrics::from_framebuffer(&fb, bounds)
}

type RenderTuple = (PathBuf, u32, u32, u64, u64, FrameMetrics, Vec<String>);

fn run_render(
    mode: &str,
    req: &RenderArgs,
    bounds: &[SceneObjectBounds],
    dir: &Path,
    tx: u64,
) -> Result<RenderTuple, String> {
    let (w, h, p) = (
        req.width.unwrap_or(512),
        req.height.unwrap_or(512),
        dir.join(format!("{mode}_tx{tx}.png")),
    );
    let a = match mode {
        "single" => render_single(bounds, w, h, &p).map_err(|e| e.to_string())?,
        "contact_6up" => render_contact_6up(bounds, &p).map_err(|e| e.to_string())?,
        "hero_crops" => {
            if req.focus_handles.is_empty() {
                return Err("hero_crops requires non-empty focus_handles".into());
            }
            let a = render_hero_crops(bounds, &req.focus_handles, &p)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "no hero crops generated".to_string())?;
            let ms = a.hero_crops_ms;
            return Ok((
                a.path,
                a.width,
                a.height,
                ms,
                ms,
                eval_scene_metrics(bounds, w, h),
                a.handles,
            ));
        }
        other => return Err(format!("unsupported render mode '{other}'")),
    };
    Ok((a.path, a.width, a.height, a.render_ms, 0, a.metrics, vec![]))
}

/// Strictly read-only: takes `&SceneStore` so it can never mutate or roll back IR.
pub fn handle_render(store: &SceneStore, args: Value) -> CallToolResult {
    let req: RenderArgs = match parse_args(args) {
        Ok(r) => r,
        Err(e) => return err_json(e),
    };
    let mode = req.mode.as_deref().unwrap_or("single");
    let out_dir = req
        .output_dir
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| env::temp_dir().join("formax-mcp-renders"));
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
        match run_render(mode, &req, &bounds, &out_dir, store.state().tx_seq) {
            Ok(t) => t,
            Err(e) => return err_json(e),
        };
    let tier2_features = collect_tier2_features(store);
    let oracle = evaluate_oracle(&metrics, &tier2_features);
    let payload = json!({
        "mode": mode, "image_path": path.to_string_lossy(), "width": w, "height": h,
        "render_ms": render_ms, "hero_crops_ms": hero_crops_ms, "oracle": oracle,
        "oracle_compact": oracle.to_compact_text(), "tier2_features": tier2_features,
        "check_anchors": req.check_anchors,
        "anchor_count": store.state().manifest.regression_anchors.len(), "handles": handles,
    });
    let mut content = vec![ToolContent::Text {
        text: payload.to_string(),
    }];
    if req.include_image_content.unwrap_or(true) {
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

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ExportArgs {
    format: Option<String>,
    output_path: String,
}

fn eval_scene_meshes(store: &SceneStore) -> Result<(Vec<NamedMesh>, usize), String> {
    let (mut meshes, mut omitted) = (Vec::new(), 0usize);
    for obj in store.state().objects.values() {
        let Some(pipe) = obj.pipe.as_deref() else {
            omitted += 1;
            continue;
        };
        let mesh = eval_pipe(pipe).map_err(|e| format!("handle '{}': {e}", obj.handle))?;
        meshes.push(NamedMesh {
            handle: obj.handle.clone(),
            mesh,
        });
    }
    Ok((meshes, omitted))
}

fn write_glb_meshes(
    meshes: &[NamedMesh],
    out_path: &Path,
) -> Result<(usize, usize, usize, usize), String> {
    let mut combined = MeshData {
        positions: vec![],
        normals: vec![],
        indices: vec![],
    };
    for named in meshes {
        let base = combined.positions.len() as u32;
        combined.positions.extend_from_slice(&named.mesh.positions);
        combined.normals.extend_from_slice(&named.mesh.normals);
        combined
            .indices
            .extend(named.mesh.indices.iter().map(|i| i + base));
    }
    let glb = combined.to_glb_bytes();
    if let Some(parent) = out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::write(out_path, &glb).map_err(|e| e.to_string())?;
    Ok((
        glb.len(),
        meshes.len(),
        combined.positions.len(),
        combined.indices.len() / 3,
    ))
}

pub fn handle_export(store: &SceneStore, args: Value) -> CallToolResult {
    handle_export_with_tier2(store, &mut Tier2Backend::noop(), args)
}

pub fn handle_export_with_tier2(
    store: &SceneStore,
    tier2: &mut Tier2Backend,
    args: Value,
) -> CallToolResult {
    let req: ExportArgs = match parse_args(args) {
        Ok(r) => r,
        Err(e) => return export_fail("unknown", "", e),
    };
    let fmt = req.format.as_deref().unwrap_or("glb").trim();
    if fmt.eq_ignore_ascii_case("blend") {
        if req.output_path.trim().is_empty() {
            return export_fail("blend", "", "output_path is required");
        }
        return match tier2.export_blend(Path::new(&req.output_path)) {
            Ok(bytes_written) => CallToolResult::text_ok(
                json!({
                    "status": "pass", "exit_code": 0, "format": "blend",
                    "output_path": req.output_path, "bytes_written": bytes_written,
                })
                .to_string(),
            ),
            Err(e) => export_fail("blend", &req.output_path, e),
        };
    }
    let mesh_fmt = if fmt.eq_ignore_ascii_case("glb") {
        None
    } else if let Some(ef) = ExportFormat::parse(fmt) {
        Some(ef)
    } else {
        return export_fail(
            fmt,
            &req.output_path,
            format!("unsupported export format '{fmt}'"),
        );
    };
    let fmt_name = mesh_fmt.map_or("glb", ExportFormat::as_str);
    if req.output_path.trim().is_empty() {
        return export_fail(fmt_name, "", "output_path is required");
    }
    let (meshes, omitted_count) = match eval_scene_meshes(store) {
        Ok(v) => v,
        Err(e) => return export_fail(fmt_name, &req.output_path, e),
    };
    let out_path = Path::new(&req.output_path);
    let (bytes_written, mesh_count, vertex_count, triangle_count) = match mesh_fmt {
        Some(ef) => match export_to_file(&meshes, ef, out_path) {
            Ok(s) => (
                s.bytes_written,
                s.object_count,
                s.vertex_count,
                s.triangle_count,
            ),
            Err(e) => return export_fail(fmt_name, &req.output_path, e.to_string()),
        },
        None => match write_glb_meshes(&meshes, out_path) {
            Ok(v) => v,
            Err(e) => return export_fail(fmt_name, &req.output_path, e),
        },
    };
    let mut reasons: BTreeSet<String> = collect_tier2_features(store)
        .into_iter()
        .filter_map(|f| {
            TIER2_UNSUPPORTED_FEATURES
                .iter()
                .find(|t| t.eq_ignore_ascii_case(f.trim()))
                .map(|c| format!("{c}_flattened_for_{fmt_name}_export"))
        })
        .collect();
    if omitted_count > 0 {
        reasons.insert(format!("tier2_bpy_geometry_omitted_in_{fmt_name}"));
    }
    let degraded_reasons: Vec<String> = reasons.into_iter().collect();
    let is_degraded = !degraded_reasons.is_empty();
    let (status, exit_code) = if is_degraded {
        ("degraded", 3)
    } else {
        ("pass", 0)
    };
    let payload = json!({
        "status": status, "exit_code": exit_code, "format": fmt_name,
        "output_path": req.output_path, "bytes_written": bytes_written,
        "mesh_count": mesh_count, "vertex_count": vertex_count,
        "triangle_count": triangle_count, "degraded_reasons": degraded_reasons,
    });
    CallToolResult::text(payload.to_string(), is_degraded)
}
