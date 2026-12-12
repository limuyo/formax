use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const EXCLUSIVITY_SINGLE_PRIMARY: &str = "single_primary";

fn default_excl() -> String {
    EXCLUSIVITY_SINGLE_PRIMARY.into()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectionSpec {
    pub owner_scene: String,
    #[serde(default = "default_excl")]
    pub exclusivity: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StateSpec {
    pub scene: String,
    pub view_layer: String,
    pub active_collections: Vec<String>,
    pub camera: String,
    pub world: Option<String>,
    pub light_linking: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RegressionAnchor {
    pub id: String,
    pub state: String,
    pub psnr_min_db: f32,
    pub sky_mae_u8_max: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SceneManifest {
    pub schema_version: String,
    pub material_cap: usize,
    pub lavapipe_safe: bool,
    pub collections: BTreeMap<String, CollectionSpec>,
    pub states: BTreeMap<String, StateSpec>,
    pub regression_anchors: Vec<RegressionAnchor>,
}

impl Default for SceneManifest {
    fn default() -> Self {
        Self {
            schema_version: "1.0".into(),
            material_cap: 60,
            lavapipe_safe: true,
            collections: BTreeMap::new(),
            states: BTreeMap::new(),
            regression_anchors: Vec::new(),
        }
    }
}

impl SceneManifest {
    pub fn validate(&self) -> Result<(), Vec<String>> {
        let mut errs = Vec::new();
        if self.material_cap == 0 {
            errs.push("material_cap must be > 0".into());
        }
        for (name, spec) in &self.collections {
            if spec.owner_scene.trim().is_empty() {
                errs.push(format!("empty owner_scene '{name}'"));
            }
        }
        let mut primary: BTreeMap<&str, &str> = BTreeMap::new();
        for (st_name, st) in &self.states {
            let mut seen = BTreeSet::new();
            let linked = st.light_linking.values().flatten().map(|c| (false, c));
            for (active, col) in st
                .active_collections
                .iter()
                .map(|c| (true, c))
                .chain(linked)
            {
                if active && !seen.insert(col.as_str()) {
                    errs.push(format!("'{st_name}' duplicate collection '{col}'"));
                    continue;
                }
                match self.collections.get(col) {
                    None => errs.push(format!("'{st_name}' unknown collection '{col}'")),
                    Some(s) if s.exclusivity == EXCLUSIVITY_SINGLE_PRIMARY => {
                        if s.owner_scene != st.scene {
                            errs.push(format!("'{col}' leaked into '{st_name}'"));
                        }
                        if active
                            && primary
                                .insert(col, &st.scene)
                                .is_some_and(|p| p != st.scene)
                        {
                            errs.push(format!("'{col}' used across scenes"));
                        }
                    }
                    Some(_) => {}
                }
            }
        }
        let mut anchors = BTreeSet::new();
        for a in &self.regression_anchors {
            if !anchors.insert(a.id.as_str()) {
                errs.push(format!("duplicate anchor '{}'", a.id));
            }
            if !self.states.contains_key(&a.state) {
                errs.push(format!("anchor '{}' unknown state", a.id));
            }
            if a.psnr_min_db <= 0.0
                || !a.psnr_min_db.is_finite()
                || a.sky_mae_u8_max < 0.0
                || !a.sky_mae_u8_max.is_finite()
            {
                errs.push(format!("anchor '{}' bad thresholds", a.id));
            }
        }
        if errs.is_empty() {
            Ok(())
        } else {
            Err(errs)
        }
    }
}
