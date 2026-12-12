use crate::manifest::{SceneManifest, EXCLUSIVITY_SINGLE_PRIMARY};
use crate::types::{
    GeometryClass, ObjectRecord, Owner, ShaderGraph, ShaderNode, SupportMode, UvHandedness,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;
use std::time::Instant;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct G0Violation {
    pub code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum IrError {
    ImmutableTier2Handle { handle: String },
    InvalidManifest { reasons: Vec<String> },
    UnknownStateLayer { state_layer: String },
    MaterialCapExceeded { count: usize, cap: usize },
    LayerAEvalFailed { handle: String, reason: String },
    Tier2Failed { op: String, reason: String },
    G0GateFailed { violation_count: usize },
    InvalidOp { reason: String },
}

impl fmt::Display for IrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ImmutableTier2Handle { handle: h } => {
                write!(
                    f,
                    "'{h}' is tier2_bpy (irreversible); delete '{h}' and recreate"
                )
            }
            Self::InvalidManifest { reasons } => write!(f, "manifest: {}", reasons.join("; ")),
            Self::UnknownStateLayer { state_layer: s } => write!(f, "unknown state '{s}'"),
            Self::MaterialCapExceeded { count, cap } => write!(f, "materials {count} > {cap}"),
            Self::LayerAEvalFailed { handle: h, reason } => write!(f, "Layer A '{h}': {reason}"),
            Self::Tier2Failed { op, reason } => write!(f, "Tier 2 '{op}': {reason}"),
            Self::G0GateFailed { violation_count: n } => write!(f, "G0 failed ({n})"),
            Self::InvalidOp { reason } => write!(f, "invalid op: {reason}"),
        }
    }
}

impl std::error::Error for IrError {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[allow(clippy::large_enum_variant)]
#[serde(tag = "layer")]
pub enum SceneOp {
    #[serde(rename = "A")]
    LayerA(LayerAOp),
    #[serde(rename = "B")]
    LayerB(LayerBOp),
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LayerAOp {
    pub handle: String,
    pub op: Option<String>,
    pub collection: Option<String>,
    pub geometry_class: Option<GeometryClass>,
    pub expect_smooth_arc: Option<bool>,
    pub uv_handedness: Option<UvHandedness>,
    pub support_mode: Option<SupportMode>,
    pub pipe: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LayerBOp {
    pub handle: String,
    pub op: String,
    pub collection: Option<String>,
    pub geometry_class: Option<GeometryClass>,
    pub expect_smooth_arc: Option<bool>,
    pub uv_handedness: Option<UvHandedness>,
    pub support_mode: Option<SupportMode>,
    pub uber_mat: Option<String>,
    pub object_attrs: BTreeMap<String, serde_json::Value>,
    pub engine_compat: Option<String>,
    pub nodes: Vec<ShaderNode>,
    pub output: Option<String>,
    pub shader_graph: Option<ShaderGraph>,
    pub light_targets: Vec<String>,
    pub params: BTreeMap<String, serde_json::Value>,
}

impl LayerBOp {
    pub fn delete(handle: impl Into<String>) -> Self {
        Self {
            handle: handle.into(),
            op: "delete".into(),
            ..Self::default()
        }
    }

    pub fn resolved_shader_graph(&self) -> Option<ShaderGraph> {
        self.shader_graph.clone().or_else(|| {
            (!self.nodes.is_empty() || self.output.is_some()).then(|| ShaderGraph {
                engine_compat: self.engine_compat.clone().unwrap_or_else(|| "5.3".into()),
                nodes: self.nodes.clone(),
                output: self.output.clone().unwrap_or_default(),
            })
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GateConfig {
    pub run_g0: bool,
}

impl Default for GateConfig {
    fn default() -> Self {
        Self { run_g0: true }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApplyRequest {
    pub tx_id: String,
    #[serde(default)]
    pub state_layer: String,
    pub ops: Vec<SceneOp>,
    #[serde(default)]
    pub gate: GateConfig,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApplyResponse {
    pub tx_id: String,
    pub status: String,
    pub rolled_back: bool,
    pub promoted_handles: Vec<String>,
    pub g0_violations: Vec<G0Violation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<IrError>,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EvaluatedGeometry {
    pub aabb: [[f32; 3]; 2],
    pub glb_bytes: Vec<u8>,
}

pub trait LayerAEvaluator {
    fn eval_pipe(&self, pipe: &str) -> Result<EvaluatedGeometry, String>;
}

pub trait Tier2Executor {
    fn import_frozen_glb(&mut self, tx_id: &str, handle: &str, glb: &[u8]) -> Result<(), String>;
    fn apply_layer_b(&mut self, tx_id: &str, op: &LayerBOp) -> Result<Vec<String>, String>;
    fn run_g0(&mut self, tx_id: &str, state: &SceneState) -> Result<Vec<G0Violation>, String>;
    fn commit(&mut self, tx_id: &str) -> Result<(), String>;
    fn rollback(&mut self, tx_id: &str) -> Result<(), String>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct NoopTier2Executor;

impl Tier2Executor for NoopTier2Executor {
    fn import_frozen_glb(&mut self, _: &str, _: &str, _: &[u8]) -> Result<(), String> {
        Ok(())
    }
    fn apply_layer_b(&mut self, _: &str, _: &LayerBOp) -> Result<Vec<String>, String> {
        Ok(vec![])
    }
    fn run_g0(&mut self, _: &str, _: &SceneState) -> Result<Vec<G0Violation>, String> {
        Ok(vec![])
    }
    fn commit(&mut self, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn rollback(&mut self, _: &str) -> Result<(), String> {
        Ok(())
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SceneState {
    pub objects: Arc<BTreeMap<String, Arc<ObjectRecord>>>,
    pub manifest: Arc<SceneManifest>,
    pub material_count: usize,
    pub tx_seq: u64,
}

#[derive(Debug, Clone, Default)]
pub struct SceneStore {
    state: SceneState,
}

fn t2_err(op: &str, reason: String) -> IrError {
    IrError::Tier2Failed {
        op: op.into(),
        reason,
    }
}

macro_rules! apply_meta {
    ($r:expr, $o:expr, $l:expr) => {{
        if let Some(c) = &$o.collection {
            $r.collection = c.clone();
        }
        if !$l.is_empty() {
            $r.state_layer = $l.into();
        }
        if let Some(v) = $o.geometry_class {
            $r.geometry_class = v;
        }
        if let Some(v) = $o.expect_smooth_arc {
            $r.expect_smooth_arc = v;
        }
        if let Some(v) = $o.uv_handedness {
            $r.uv_handedness = v;
        }
        if let Some(v) = $o.support_mode {
            $r.support_mode = v;
        }
    }};
}

impl SceneStore {
    pub fn new(manifest: SceneManifest) -> Result<Self, IrError> {
        manifest
            .validate()
            .map_err(|reasons| IrError::InvalidManifest { reasons })?;
        Ok(Self {
            state: SceneState {
                manifest: Arc::new(manifest),
                ..SceneState::default()
            },
        })
    }

    pub fn state(&self) -> &SceneState {
        &self.state
    }
    pub fn snapshot(&self) -> SceneState {
        self.state.clone()
    }

    pub fn apply_batch(
        &mut self,
        req: ApplyRequest,
        ev: &dyn LayerAEvaluator,
        t2: &mut dyn Tier2Executor,
    ) -> ApplyResponse {
        let start = Instant::now();
        let mut draft = self.state.clone();
        let (mut promoted, mut violations) = (Vec::new(), Vec::new());
        let res =
            run_2pc(&req, &mut draft, &mut promoted, &mut violations, ev, t2).and_then(|()| {
                draft.tx_seq += 1;
                t2.commit(&req.tx_id).map_err(|r| t2_err("commit", r))
            });
        let elapsed_ms = start.elapsed().as_millis() as u64;
        let (status, rolled_back, promoted_handles, g0_violations, error) = match res {
            Ok(()) => {
                self.state = draft;
                ("committed", false, promoted, vec![], None)
            }
            Err(err) => {
                drop(draft);
                let _ = t2.rollback(&req.tx_id);
                ("rolled_back", true, vec![], violations, Some(err))
            }
        };
        ApplyResponse {
            tx_id: req.tx_id,
            status: status.into(),
            rolled_back,
            promoted_handles,
            g0_violations,
            error,
            elapsed_ms,
        }
    }
}

fn run_2pc(
    req: &ApplyRequest,
    draft: &mut SceneState,
    promoted: &mut Vec<String>,
    violations: &mut Vec<G0Violation>,
    ev: &dyn LayerAEvaluator,
    t2: &mut dyn Tier2Executor,
) -> Result<(), IrError> {
    let (tx, layer) = (req.tx_id.as_str(), req.state_layer.as_str());
    let states = &draft.manifest.states;
    if !states.is_empty() && !layer.is_empty() && !states.contains_key(layer) {
        return Err(IrError::UnknownStateLayer {
            state_layer: layer.into(),
        });
    }
    let mut cache: BTreeMap<String, EvaluatedGeometry> = BTreeMap::new();
    for op in &req.ops {
        match op {
            SceneOp::LayerA(op) => {
                let (h, objs) = (&op.handle, Arc::make_mut(&mut draft.objects));
                if op.op.as_deref() == Some("delete") {
                    cache.remove(h);
                    promoted.retain(|p| p != h);
                    if objs.remove(h).is_some_and(|r| r.owner == Owner::Tier2Bpy) {
                        t2.apply_layer_b(tx, &LayerBOp::delete(h))
                            .map_err(|r| t2_err("delete", r))?;
                    }
                    continue;
                }
                let prev = objs.get(h);
                if prev.is_some_and(|r| r.owner == Owner::Tier2Bpy) {
                    return Err(IrError::ImmutableTier2Handle { handle: h.clone() });
                }
                let pipe = op.pipe.as_deref().ok_or_else(|| IrError::InvalidOp {
                    reason: format!("'{h}' missing pipe"),
                })?;
                let geom = ev
                    .eval_pipe(pipe)
                    .map_err(|reason| IrError::LayerAEvalFailed {
                        handle: h.clone(),
                        reason,
                    })?;
                let mut rec = prev.map(|r| r.as_ref().clone()).unwrap_or_else(|| {
                    ObjectRecord::new(h.clone(), Owner::Tier1Forma, layer.into())
                });
                apply_meta!(rec, op, layer);
                rec.pipe = Some(pipe.into());
                rec.aabb = geom.aabb;
                rec.refresh_tier2_features(&[]);
                cache.insert(h.clone(), geom);
                objs.insert(h.clone(), Arc::new(rec));
            }
            SceneOp::LayerB(op) => {
                let (h, objs) = (&op.handle, Arc::make_mut(&mut draft.objects));
                if op.op == "delete" {
                    cache.remove(h);
                    promoted.retain(|p| p != h);
                    objs.remove(h);
                    t2.apply_layer_b(tx, op).map_err(|r| t2_err(&op.op, r))?;
                    continue;
                }
                if objs.get(h).is_some_and(|r| r.owner == Owner::Tier1Forma) {
                    let glb = match cache.get(h) {
                        Some(c) => c.glb_bytes.clone(),
                        None => {
                            let p =
                                objs.get(h).and_then(|r| r.pipe.as_deref()).ok_or_else(|| {
                                    IrError::InvalidOp {
                                        reason: format!("'{h}' has no pipe"),
                                    }
                                })?;
                            let f =
                                ev.eval_pipe(p)
                                    .map_err(|reason| IrError::LayerAEvalFailed {
                                        handle: h.clone(),
                                        reason,
                                    })?;
                            let b = f.glb_bytes.clone();
                            cache.insert(h.clone(), f);
                            b
                        }
                    };
                    t2.import_frozen_glb(tx, h, &glb)
                        .map_err(|r| t2_err("import_frozen_glb", r))?;
                    if let Some(rec) = objs.get_mut(h) {
                        Arc::make_mut(rec).owner = Owner::Tier2Bpy;
                    }
                    if !promoted.contains(h) {
                        promoted.push(h.clone());
                    }
                }
                let mut extra = t2.apply_layer_b(tx, op).map_err(|r| t2_err(&op.op, r))?;
                if op.op == "light_link" || !op.light_targets.is_empty() {
                    extra.push("LightLinking".into());
                }
                let entry = objs.entry(h.clone()).or_insert_with(|| {
                    Arc::new(ObjectRecord::new(h.clone(), Owner::Tier2Bpy, layer.into()))
                });
                let rec = Arc::make_mut(entry);
                rec.owner = Owner::Tier2Bpy;
                apply_meta!(rec, op, layer);
                if let Some(mat) = &op.uber_mat {
                    rec.uber_mat = Some(mat.clone());
                }
                rec.object_attrs
                    .extend(op.object_attrs.iter().map(|(k, v)| (k.clone(), v.clone())));
                if let Some(sg) = op.resolved_shader_graph() {
                    rec.shader_graph = Some(sg);
                }
                rec.refresh_tier2_features(&extra);
            }
        }
    }
    let mut uber = BTreeSet::new();
    let mut custom = 0usize;
    for o in draft.objects.values() {
        if let Some(u) = o.uber_mat.as_deref().filter(|s| !s.is_empty()) {
            uber.insert(u);
        }
        if o.shader_graph.is_some() {
            custom += 1;
        }
    }
    draft.material_count = uber.len() + custom;
    let (count, cap) = (draft.material_count, draft.manifest.material_cap);
    if count > cap {
        return Err(IrError::MaterialCapExceeded { count, cap });
    }
    if req.gate.run_g0 {
        *violations = run_ir_g0_checks(draft);
        violations.extend(t2.run_g0(tx, draft).map_err(|r| t2_err("run_g0", r))?);
        if !violations.is_empty() {
            return Err(IrError::G0GateFailed {
                violation_count: violations.len(),
            });
        }
    }
    Ok(())
}

fn run_ir_g0_checks(state: &SceneState) -> Vec<G0Violation> {
    let m = &state.manifest;
    let mut out = Vec::new();
    let mut add = |code: &str, handle: Option<String>, message: String| {
        out.push(G0Violation {
            code: code.into(),
            handle,
            message,
        });
    };
    if let Err(reasons) = m.validate() {
        for msg in reasons {
            add("MANIFEST_INVALID", None, msg);
        }
    }
    if state.material_count > m.material_cap {
        add(
            "MATERIAL_CAP_EXCEEDED",
            None,
            format!("{} > {}", state.material_count, m.material_cap),
        );
    }
    if m.collections.is_empty() {
        return out;
    }
    for o in state.objects.values().filter(|o| !o.collection.is_empty()) {
        let h = Some(o.handle.clone());
        match m.collections.get(&o.collection) {
            None => add(
                "UNKNOWN_COLLECTION",
                h,
                format!("unknown '{}'", o.collection),
            ),
            Some(sp) if sp.exclusivity == EXCLUSIVITY_SINGLE_PRIMARY => {
                if let Some(st) = m
                    .states
                    .get(&o.state_layer)
                    .filter(|s| sp.owner_scene != s.scene)
                {
                    add(
                        "COLLECTION_EXCLUSIVITY_VIOLATION",
                        h,
                        format!(
                            "'{}' in '{}', not '{}'",
                            o.collection, sp.owner_scene, st.scene
                        ),
                    );
                }
            }
            Some(_) => {}
        }
    }
    out
}
