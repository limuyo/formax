use crate::manifest::SceneManifest;
use crate::store::{SceneState, SceneStore};
use crate::types::{ObjectRecord, Owner};
use serde::{Deserialize, Serialize};

pub const MAX_SUMMARY_JSON_CHARS: usize = 1200;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct InspectRequest {
    pub mode: String,
    pub state_layer: Option<String>,
    pub summary_only: bool,
    pub top_k: usize,
}

impl Default for InspectRequest {
    fn default() -> Self {
        Self {
            mode: "summary".into(),
            state_layer: None,
            summary_only: true,
            top_k: 20,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InspectSummaryItem {
    pub h: String,
    pub owner: Owner,
    pub col: String,
    pub aabb: [[f32; 3]; 2],
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InspectSummary {
    pub object_count: usize,
    pub material_count: usize,
    pub material_cap: usize,
    pub items: Vec<InspectSummaryItem>,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InspectFull {
    pub object_count: usize,
    pub material_count: usize,
    pub material_cap: usize,
    pub manifest: SceneManifest,
    pub objects: Vec<ObjectRecord>,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum InspectResponse {
    Summary(InspectSummary),
    Full(InspectFull),
}

pub fn scene_inspect(state: &SceneState, req: &InspectRequest) -> InspectResponse {
    let flt = req.state_layer.as_deref().filter(|s| !s.is_empty());
    let matched: Vec<&ObjectRecord> = state
        .objects
        .values()
        .map(AsRef::as_ref)
        .filter(|o| flt.is_none_or(|l| o.state_layer == l))
        .collect();
    let total = matched.len();
    if !req.summary_only || req.mode == "full" {
        let lim = if req.top_k == 0 { total } else { req.top_k };
        let objects: Vec<ObjectRecord> = matched.into_iter().take(lim).cloned().collect();
        return InspectResponse::Full(InspectFull {
            object_count: total,
            material_count: state.material_count,
            material_cap: state.manifest.material_cap,
            manifest: (*state.manifest).clone(),
            truncated: total > objects.len(),
            objects,
        });
    }
    let items: Vec<InspectSummaryItem> = matched
        .into_iter()
        .take(req.top_k)
        .map(|o| InspectSummaryItem {
            h: o.handle.clone(),
            owner: o.owner,
            col: o.collection.clone(),
            aabb: o.aabb,
        })
        .collect();
    let mut s = InspectSummary {
        object_count: total,
        material_count: state.material_count,
        material_cap: state.manifest.material_cap,
        truncated: total > items.len(),
        items,
    };
    while serde_json::to_string(&s).is_ok_and(|j| j.len() > MAX_SUMMARY_JSON_CHARS)
        && !s.items.is_empty()
    {
        s.items.pop();
        s.truncated = true;
    }
    InspectResponse::Summary(s)
}

pub fn scene_inspect_json(state: &SceneState, req: &InspectRequest) -> String {
    serde_json::to_string(&scene_inspect(state, req)).unwrap_or_else(|_| "{}".into())
}

impl SceneStore {
    pub fn inspect(&self, req: &InspectRequest) -> InspectResponse {
        scene_inspect(self.state(), req)
    }
    pub fn inspect_json(&self, req: &InspectRequest) -> String {
        scene_inspect_json(self.state(), req)
    }
}
