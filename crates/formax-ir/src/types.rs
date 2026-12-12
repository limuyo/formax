use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub enum Owner {
    #[default]
    #[serde(rename = "tier1_forma")]
    Tier1Forma,
    #[serde(rename = "tier2_bpy")]
    Tier2Bpy,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum GeometryClass {
    #[default]
    SolidMesh,
    OpenSheet,
    Cloth,
    Curves,
    Volume,
    #[serde(alias = "3dgs", alias = "gaussian_splat_3d")]
    GaussianSplat3d,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum SupportMode {
    #[default]
    Grounded,
    Wall,
    Ceiling,
    Sky,
    Floating,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum UvHandedness {
    #[default]
    AllowMirrored,
    StrictPositive,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShaderNode {
    pub id: String,
    #[serde(rename = "type")]
    pub node_type: String,
    #[serde(default)]
    pub inputs: BTreeMap<String, serde_json::Value>,
}

fn default_engine_compat() -> String {
    "5.3".into()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShaderGraph {
    #[serde(default = "default_engine_compat")]
    pub engine_compat: String,
    #[serde(default)]
    pub nodes: Vec<ShaderNode>,
    pub output: String,
}

/// Deterministic socket alias mapping for Blender 5.3+ nodes with duplicate socket names.
pub fn resolve_socket_index(node_type: &str, socket_name: &str) -> Option<usize> {
    let nt = node_type.strip_prefix("ShaderNode").unwrap_or(node_type);
    match (nt, socket_name) {
        ("MixShader", "Fac") => Some(0),
        ("MixShader", "Shader_1") => Some(1),
        ("MixShader", "Shader_2") => Some(2),
        ("AddShader", "Shader_1") => Some(0),
        ("AddShader", "Shader_2") => Some(1),
        _ => None,
    }
}

impl ShaderGraph {
    /// Automatically detects Tier-2-only features present in this shader graph.
    pub fn detect_tier2_features(&self) -> Vec<String> {
        let mut out = BTreeSet::new();
        for node in &self.nodes {
            let nt = node
                .node_type
                .strip_prefix("ShaderNode")
                .unwrap_or(&node.node_type);
            let tag = match nt {
                "MixShader" => Some("MixShader"),
                "AddShader" => Some("AddShader"),
                "Attribute" => Some("ShaderNodeAttribute"),
                "LightLinking" => Some("LightLinking"),
                "3DGS" | "GaussianSplat3d" => Some("3DGS"),
                "HairCurves" | "PrincipledHairBSDF" | "BsdfHairPrincipled" => Some("HairCurves"),
                s if s.contains("Volume") => Some("Volume"),
                _ => None,
            };
            if let Some(t) = tag {
                out.insert(t.to_string());
            }
        }
        out.into_iter().collect()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ObjectRecord {
    pub handle: String,
    pub owner: Owner,
    pub collection: String,
    pub state_layer: String,
    pub geometry_class: GeometryClass,
    pub expect_smooth_arc: bool,
    pub uv_handedness: UvHandedness,
    pub support_mode: SupportMode,
    pub pipe: Option<String>,
    pub aabb: [[f32; 3]; 2],
    pub uber_mat: Option<String>,
    pub object_attrs: BTreeMap<String, serde_json::Value>,
    pub shader_graph: Option<ShaderGraph>,
    pub tier2_features: Vec<String>,
}

impl ObjectRecord {
    pub fn new(handle: String, owner: Owner, state_layer: String) -> Self {
        Self {
            handle,
            owner,
            state_layer,
            ..Self::default()
        }
    }

    pub fn refresh_tier2_features(&mut self, extra: &[String]) {
        let mut set: BTreeSet<String> = self.tier2_features.iter().cloned().collect();
        let geo = match self.geometry_class {
            GeometryClass::Volume => Some("Volume"),
            GeometryClass::GaussianSplat3d => Some("3DGS"),
            GeometryClass::Curves => Some("HairCurves"),
            _ => None,
        };
        set.extend(geo.map(str::to_string));
        if let Some(sg) = &self.shader_graph {
            set.extend(sg.detect_tier2_features());
        }
        set.extend(extra.iter().filter(|s| !s.is_empty()).cloned());
        self.tier2_features = set.into_iter().collect();
    }
}
