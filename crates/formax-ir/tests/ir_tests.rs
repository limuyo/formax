use formax_ir::{
    resolve_socket_index, scene_inspect_json, ApplyRequest, CollectionSpec, EvaluatedGeometry,
    G0Violation, GateConfig, GeometryClass, InspectRequest, InspectResponse, IrError,
    LayerAEvaluator, LayerAOp, LayerBOp, NoopTier2Executor, Owner, RegressionAnchor, SceneManifest,
    SceneOp, SceneState, SceneStore, ShaderGraph, ShaderNode, StateSpec, SupportMode,
    Tier2Executor, UvHandedness, MAX_SUMMARY_JSON_CHARS,
};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;

struct MockEvaluator {
    fail_on_pipe: Option<String>,
}

impl MockEvaluator {
    fn ok() -> Self {
        Self { fail_on_pipe: None }
    }
}

impl LayerAEvaluator for MockEvaluator {
    fn eval_pipe(&self, pipe: &str) -> Result<EvaluatedGeometry, String> {
        if self.fail_on_pipe.as_deref() == Some(pipe) {
            return Err(format!("eval boom on {pipe}"));
        }
        Ok(EvaluatedGeometry {
            aabb: [[-0.4, -0.4, 0.0], [0.4, 0.4, 1.2]],
            glb_bytes: format!("GLB:{pipe}").into_bytes(),
        })
    }
}

#[derive(Default)]
struct RecordingTier2 {
    imported: Vec<(String, String, Vec<u8>)>,
    layer_b_ops: Vec<(String, String, String)>,
    committed: Vec<String>,
    rolled_back: Vec<String>,
    fail_import: bool,
    fail_layer_b: bool,
    fail_commit: bool,
    g0_violations: Vec<G0Violation>,
}

impl Tier2Executor for RecordingTier2 {
    fn import_frozen_glb(
        &mut self,
        tx_id: &str,
        handle: &str,
        glb_bytes: &[u8],
    ) -> Result<(), String> {
        if self.fail_import {
            return Err("import_frozen_glb failed".to_string());
        }
        self.imported
            .push((tx_id.to_string(), handle.to_string(), glb_bytes.to_vec()));
        Ok(())
    }

    fn apply_layer_b(&mut self, tx_id: &str, op: &LayerBOp) -> Result<Vec<String>, String> {
        if self.fail_layer_b {
            return Err("apply_layer_b failed".to_string());
        }
        self.layer_b_ops
            .push((tx_id.to_string(), op.handle.clone(), op.op.clone()));
        Ok(Vec::new())
    }

    fn run_g0(&mut self, _tx_id: &str, _state: &SceneState) -> Result<Vec<G0Violation>, String> {
        Ok(self.g0_violations.clone())
    }

    fn commit(&mut self, tx_id: &str) -> Result<(), String> {
        if self.fail_commit {
            return Err("commit failed".to_string());
        }
        self.committed.push(tx_id.to_string());
        Ok(())
    }

    fn rollback(&mut self, tx_id: &str) -> Result<(), String> {
        self.rolled_back.push(tx_id.to_string());
        Ok(())
    }
}

fn sample_manifest() -> SceneManifest {
    serde_json::from_value(json!({
        "schema_version": "1.0",
        "material_cap": 60,
        "lavapipe_safe": true,
        "collections": {
            "Room_Bedroom": {"owner_scene": "Scene_Interior", "exclusivity": "single_primary"},
            "Rooftop_Sky": {"owner_scene": "Scene_Rooftop", "exclusivity": "single_primary"}
        },
        "states": {
            "Interior_Morning": {
                "scene": "Scene_Interior",
                "view_layer": "VL_Morning",
                "active_collections": ["Room_Bedroom"],
                "camera": "CAM_04_Desk",
                "world": "World_Morning_Mist",
                "light_linking": {"Key_East_Sun": ["Room_Bedroom"]}
            },
            "Rooftop_Night": {
                "scene": "Scene_Rooftop",
                "view_layer": "VL_Night",
                "active_collections": ["Rooftop_Sky"],
                "camera": "CAM_08_Rooftop",
                "world": "World_Comet_Night"
            }
        },
        "regression_anchors": [
            {"id": "CAM_08_Rooftop", "state": "Rooftop_Night", "psnr_min_db": 35.0, "sky_mae_u8_max": 2.0}
        ]
    }))
    .expect("valid sample manifest")
}

#[test]
fn core_types_serialization_and_socket_aliases() {
    assert_eq!(
        serde_json::to_string(&Owner::Tier1Forma).unwrap(),
        "\"tier1_forma\""
    );
    assert_eq!(
        serde_json::to_string(&Owner::Tier2Bpy).unwrap(),
        "\"tier2_bpy\""
    );
    assert_eq!(SupportMode::default(), SupportMode::Grounded);
    assert_eq!(UvHandedness::default(), UvHandedness::AllowMirrored);
    assert_eq!(
        serde_json::from_str::<GeometryClass>("\"solid_mesh\"").unwrap(),
        GeometryClass::SolidMesh
    );
    assert_eq!(
        serde_json::from_str::<GeometryClass>("\"3dgs\"").unwrap(),
        GeometryClass::GaussianSplat3d
    );

    assert_eq!(resolve_socket_index("MixShader", "Fac"), Some(0));
    assert_eq!(resolve_socket_index("MixShader", "Shader_1"), Some(1));
    assert_eq!(resolve_socket_index("MixShader", "Shader_2"), Some(2));
    assert_eq!(resolve_socket_index("AddShader", "Shader_1"), Some(0));
    assert_eq!(resolve_socket_index("AddShader", "Shader_2"), Some(1));
    assert_eq!(resolve_socket_index("PrincipledBSDF", "Base Color"), None);

    let sg = ShaderGraph {
        engine_compat: "5.3".to_string(),
        nodes: vec![
            ShaderNode {
                id: "n1".into(),
                node_type: "ShaderNodeAttribute".into(),
                inputs: BTreeMap::new(),
            },
            ShaderNode {
                id: "n2".into(),
                node_type: "MixShader".into(),
                inputs: BTreeMap::new(),
            },
            ShaderNode {
                id: "n3".into(),
                node_type: "AddShader".into(),
                inputs: BTreeMap::new(),
            },
            ShaderNode {
                id: "n4".into(),
                node_type: "PrincipledVolume".into(),
                inputs: BTreeMap::new(),
            },
            ShaderNode {
                id: "n5".into(),
                node_type: "HairCurves".into(),
                inputs: BTreeMap::new(),
            },
            ShaderNode {
                id: "n6".into(),
                node_type: "3DGS".into(),
                inputs: BTreeMap::new(),
            },
            ShaderNode {
                id: "n7".into(),
                node_type: "LightLinking".into(),
                inputs: BTreeMap::new(),
            },
        ],
        output: "@n2".into(),
    };
    assert_eq!(
        sg.detect_tier2_features(),
        vec![
            "3DGS",
            "AddShader",
            "HairCurves",
            "LightLinking",
            "MixShader",
            "ShaderNodeAttribute",
            "Volume",
        ]
    );
}

#[test]
fn manifest_validation_catches_leaks_and_bad_refs() {
    let valid = sample_manifest();
    assert!(valid.validate().is_ok());

    let mut bad_cap = valid.clone();
    bad_cap.material_cap = 0;
    assert!(bad_cap.validate().is_err());

    let mut leak = valid.clone();
    leak.states
        .get_mut("Interior_Morning")
        .unwrap()
        .active_collections
        .push("Rooftop_Sky".to_string());
    let errs = leak.validate().unwrap_err();
    assert!(errs.iter().any(|e| e.contains("leaked")));

    let mut dup = valid.clone();
    dup.states
        .get_mut("Interior_Morning")
        .unwrap()
        .active_collections
        .push("Room_Bedroom".to_string());
    let errs = dup.validate().unwrap_err();
    assert!(errs.iter().any(|e| e.contains("duplicate")));

    let mut bad_anchor = valid.clone();
    bad_anchor.regression_anchors.push(RegressionAnchor {
        id: "CAM_BAD".into(),
        state: "NonExistent".into(),
        psnr_min_db: 35.0,
        sky_mae_u8_max: 2.0,
    });
    assert!(bad_anchor.validate().is_err());
}

#[test]
fn same_batch_2pc_promotion_and_irreversible_tier2() {
    let mut store = SceneStore::new(sample_manifest()).unwrap();
    let snap_before = store.snapshot();
    assert!(Arc::ptr_eq(&snap_before.objects, &store.state().objects));

    let req: ApplyRequest = serde_json::from_value(json!({
        "tx_id": "tx_0042",
        "state_layer": "Interior_Morning",
        "ops": [
            {
                "layer": "A", "handle": "o1", "collection": "Room_Bedroom",
                "geometry_class": "solid_mesh", "expect_smooth_arc": true, "support_mode": "grounded",
                "pipe": "cyl(r=0.4,h=1.2,seg=32) | bevel(sharp:30,0.015) | translate(0,0,0.6)"
            },
            {
                "layer": "B", "handle": "o2", "collection": "Room_Bedroom",
                "geometry_class": "open_sheet", "uv_handedness": "strict_positive", "support_mode": "grounded",
                "op": "uber_material_bind", "uber_mat": "Uber_BookAtlas",
                "object_attrs": {"spine_idx": 4, "roughness": 0.45}
            },
            {
                "layer": "B", "handle": "o1", "op": "shader_graph", "engine_compat": "5.3",
                "nodes": [
                    {"id": "n1", "type": "PrincipledBSDF", "inputs": {"Base Color": [0.72, 0.12, 0.12, 1.0], "Roughness": 0.25}},
                    {"id": "n2", "type": "GlassBSDF", "inputs": {"IOR": 1.45, "Roughness": 0.05}},
                    {"id": "n3", "type": "MixShader", "inputs": {"Fac": 0.2, "Shader_1": "@n1", "Shader_2": "@n2"}}
                ],
                "output": "@n3"
            }
        ],
        "gate": {"run_g0": true}
    }))
    .expect("RFC 4.2 ApplyRequest deserializes");

    let eval = MockEvaluator::ok();
    let mut t2 = RecordingTier2::default();
    let resp = store.apply_batch(req, &eval, &mut t2);

    assert_eq!(resp.status, "committed");
    assert!(!resp.rolled_back);
    assert_eq!(resp.promoted_handles, vec!["o1"]);
    assert!(resp.g0_violations.is_empty());
    assert_eq!(t2.imported.len(), 1);
    assert_eq!(t2.imported[0].1, "o1");
    assert_eq!(t2.committed, vec!["tx_0042"]);
    assert!(t2.rolled_back.is_empty());
    assert_eq!(store.state().tx_seq, 1);
    assert_eq!(store.state().material_count, 2);
    assert_eq!(snap_before.objects.len(), 0); // O(1) CoW isolation

    let o1 = store.state().objects.get("o1").unwrap();
    assert_eq!(o1.owner, Owner::Tier2Bpy);
    assert!(o1.expect_smooth_arc);
    assert_eq!(o1.tier2_features, vec!["MixShader"]);

    // Applying a Layer A op to an already Tier2Bpy handle MUST fail with ImmutableTier2Handle.
    let bad_req = ApplyRequest {
        tx_id: "tx_0043".into(),
        state_layer: "Interior_Morning".into(),
        ops: vec![SceneOp::LayerA(LayerAOp {
            handle: "o1".into(),
            op: None,
            collection: Some("Room_Bedroom".into()),
            geometry_class: None,
            expect_smooth_arc: None,
            uv_handedness: None,
            support_mode: None,
            pipe: Some("box(1,1,1)".into()),
        })],
        gate: GateConfig::default(),
    };
    let bad_resp = store.apply_batch(bad_req, &eval, &mut t2);
    assert_eq!(bad_resp.status, "rolled_back");
    assert!(bad_resp.rolled_back);
    assert_eq!(
        bad_resp.error,
        Some(IrError::ImmutableTier2Handle {
            handle: "o1".into()
        })
    );
    let err_msg = bad_resp.error.as_ref().unwrap().to_string();
    assert!(err_msg.contains("delete") && err_msg.contains("recreate"));
    assert_eq!(t2.rolled_back, vec!["tx_0043"]);
    assert_eq!(store.state().tx_seq, 1);

    // Explicit delete + recreate works cleanly.
    let delete_req = ApplyRequest {
        tx_id: "tx_0044".into(),
        state_layer: "Interior_Morning".into(),
        ops: vec![
            SceneOp::LayerB(LayerBOp::delete("o1")),
            SceneOp::LayerA(LayerAOp {
                handle: "o3".into(),
                op: None,
                collection: Some("Room_Bedroom".into()),
                geometry_class: Some(GeometryClass::SolidMesh),
                expect_smooth_arc: None,
                uv_handedness: None,
                support_mode: None,
                pipe: Some("box(1,1,1)".into()),
            }),
        ],
        gate: GateConfig::default(),
    };
    let del_resp = store.apply_batch(delete_req, &eval, &mut t2);
    assert_eq!(del_resp.status, "committed");
    assert!(!store.state().objects.contains_key("o1"));
    assert_eq!(
        store.state().objects.get("o3").unwrap().owner,
        Owner::Tier1Forma
    );
}

#[test]
fn rollback_on_material_cap_g0_and_tier2_failures() {
    let mut manifest = sample_manifest();
    manifest.material_cap = 1;
    let mut store = SceneStore::new(manifest).unwrap();
    let eval = MockEvaluator::ok();
    let mut t2 = RecordingTier2::default();

    // Exceeds material_cap = 1 with two distinct uber materials.
    let cap_req = ApplyRequest {
        tx_id: "tx_cap".into(),
        state_layer: "Interior_Morning".into(),
        ops: vec![
            SceneOp::LayerB(LayerBOp {
                handle: "m1".into(),
                op: "uber_material_bind".into(),
                collection: Some("Room_Bedroom".into()),
                uber_mat: Some("Uber_A".into()),
                ..LayerBOp::delete("m1")
            }),
            SceneOp::LayerB(LayerBOp {
                handle: "m2".into(),
                op: "uber_material_bind".into(),
                collection: Some("Room_Bedroom".into()),
                uber_mat: Some("Uber_B".into()),
                ..LayerBOp::delete("m2")
            }),
        ],
        gate: GateConfig::default(),
    };
    let resp = store.apply_batch(cap_req, &eval, &mut t2);
    assert!(resp.rolled_back);
    assert!(matches!(
        resp.error,
        Some(IrError::MaterialCapExceeded { count: 2, cap: 1 })
    ));
    assert_eq!(store.state().objects.len(), 0);
    assert_eq!(t2.rolled_back, vec!["tx_cap"]);

    // Built-in IR G0 catches cross-scene single_primary collection leak on an object.
    let leak_req = ApplyRequest {
        tx_id: "tx_leak".into(),
        state_layer: "Interior_Morning".into(),
        ops: vec![SceneOp::LayerA(LayerAOp {
            handle: "bad_obj".into(),
            op: None,
            collection: Some("Rooftop_Sky".into()),
            geometry_class: None,
            expect_smooth_arc: None,
            uv_handedness: None,
            support_mode: None,
            pipe: Some("box(1,1,1)".into()),
        })],
        gate: GateConfig { run_g0: true },
    };
    let leak_resp = store.apply_batch(leak_req, &eval, &mut t2);
    assert!(leak_resp.rolled_back);
    assert!(leak_resp
        .g0_violations
        .iter()
        .any(|v| v.code == "COLLECTION_EXCLUSIVITY_VIOLATION"));
    assert_eq!(store.state().objects.len(), 0);

    // Tier-2 G0 failure rolls back.
    t2.g0_violations.push(G0Violation {
        code: "NON_MANIFOLD".into(),
        handle: Some("ok_obj".into()),
        message: "NM=2".into(),
    });
    let g0_req = ApplyRequest {
        tx_id: "tx_g0".into(),
        state_layer: "Interior_Morning".into(),
        ops: vec![SceneOp::LayerA(LayerAOp {
            handle: "ok_obj".into(),
            op: None,
            collection: Some("Room_Bedroom".into()),
            geometry_class: None,
            expect_smooth_arc: None,
            uv_handedness: None,
            support_mode: None,
            pipe: Some("box(1,1,1)".into()),
        })],
        gate: GateConfig { run_g0: true },
    };
    let g0_resp = store.apply_batch(g0_req, &eval, &mut t2);
    assert!(g0_resp.rolled_back);
    assert_eq!(g0_resp.g0_violations.len(), 1);
    assert_eq!(store.state().objects.len(), 0);

    // Tier-2 commit failure rolls back.
    t2.g0_violations.clear();
    t2.fail_commit = true;
    let commit_fail_req = ApplyRequest {
        tx_id: "tx_commit_fail".into(),
        state_layer: "Interior_Morning".into(),
        ops: vec![SceneOp::LayerA(LayerAOp {
            handle: "ok_obj".into(),
            op: None,
            collection: Some("Room_Bedroom".into()),
            geometry_class: None,
            expect_smooth_arc: None,
            uv_handedness: None,
            support_mode: None,
            pipe: Some("box(1,1,1)".into()),
        })],
        gate: GateConfig { run_g0: true },
    };
    let cf_resp = store.apply_batch(commit_fail_req, &eval, &mut t2);
    assert!(cf_resp.rolled_back);
    assert_eq!(store.state().objects.len(), 0);
}

#[test]
fn scene_inspect_summary_stays_under_1200_chars_and_is_deterministic() {
    let mut store = SceneStore::new(sample_manifest()).unwrap();
    let eval = MockEvaluator::ok();
    let mut noop = NoopTier2Executor;

    let mut ops = Vec::new();
    for i in 0..50 {
        ops.push(SceneOp::LayerA(LayerAOp {
            handle: format!("room608_prop_handle_{i:03}"),
            op: None,
            collection: Some("Room_Bedroom".into()),
            geometry_class: Some(GeometryClass::SolidMesh),
            expect_smooth_arc: None,
            uv_handedness: None,
            support_mode: None,
            pipe: Some("box(0.5,0.5,0.5)".into()),
        }));
    }
    let resp = store.apply_batch(
        ApplyRequest {
            tx_id: "tx_bulk".into(),
            state_layer: "Interior_Morning".into(),
            ops,
            gate: GateConfig::default(),
        },
        &eval,
        &mut noop,
    );
    assert_eq!(resp.status, "committed");

    let req = InspectRequest::default();
    let json_a = store.inspect_json(&req);
    let json_b = scene_inspect_json(store.state(), &req);
    assert_eq!(json_a, json_b);
    assert!(
        json_a.len() <= MAX_SUMMARY_JSON_CHARS,
        "summary json length {} exceeded {}",
        json_a.len(),
        MAX_SUMMARY_JSON_CHARS
    );

    let parsed = store.inspect(&req);
    match parsed {
        InspectResponse::Summary(s) => {
            assert_eq!(s.object_count, 50);
            assert_eq!(s.material_cap, 60);
            assert!(s.truncated);
            assert!(!s.items.is_empty());
        }
        InspectResponse::Full(_) => panic!("expected summary response"),
    }

    // Also verify CollectionSpec / StateSpec round-trip cleanly with BTreeMap determinism.
    let mut m = SceneManifest::default();
    m.collections.insert(
        "ColB".into(),
        CollectionSpec {
            owner_scene: "S1".into(),
            exclusivity: "single_primary".into(),
        },
    );
    m.collections.insert(
        "ColA".into(),
        CollectionSpec {
            owner_scene: "S1".into(),
            exclusivity: "single_primary".into(),
        },
    );
    m.states.insert(
        "St1".into(),
        StateSpec {
            scene: "S1".into(),
            view_layer: "VL1".into(),
            active_collections: vec!["ColA".into(), "ColB".into()],
            camera: "Cam1".into(),
            world: None,
            light_linking: BTreeMap::new(),
        },
    );
    let m_json = serde_json::to_string(&m).unwrap();
    assert!(m_json.find("ColA").unwrap() < m_json.find("ColB").unwrap());
}

#[test]
fn scene_inspect_mode_full_overrides_default_summary_only() {
    let mut store = SceneStore::new(sample_manifest()).unwrap();
    let eval = MockEvaluator::ok();
    let mut noop = NoopTier2Executor;
    let resp = store.apply_batch(
        ApplyRequest {
            tx_id: "tx_inspect_full".into(),
            state_layer: "Interior_Morning".into(),
            ops: vec![SceneOp::LayerA(LayerAOp {
                handle: "desk_lamp".into(),
                op: None,
                collection: Some("Room_Bedroom".into()),
                geometry_class: Some(GeometryClass::SolidMesh),
                expect_smooth_arc: Some(true),
                uv_handedness: None,
                support_mode: Some(SupportMode::Grounded),
                pipe: Some("cyl(r=0.2,h=0.5,seg=24)".into()),
            })],
            gate: GateConfig::default(),
        },
        &eval,
        &mut noop,
    );
    assert_eq!(resp.status, "committed");

    // Deserializing {"mode": "full"} leaves summary_only at its default (true),
    // yet scene_inspect MUST still return InspectFull.
    let full_req: InspectRequest = serde_json::from_value(json!({"mode": "full"})).unwrap();
    assert!(full_req.summary_only);
    match store.inspect(&full_req) {
        InspectResponse::Full(full) => {
            assert_eq!(full.object_count, 1);
            assert_eq!(full.objects.len(), 1);
            assert_eq!(full.objects[0].handle, "desk_lamp");
            assert_eq!(full.manifest.material_cap, 60);
            assert!(!full.truncated);
        }
        InspectResponse::Summary(_) => panic!("expected full response for mode=full"),
    }

    // Default summary mode with summary_only: true still returns InspectSummary <= 1200 chars.
    let sum_req: InspectRequest =
        serde_json::from_value(json!({"mode": "summary", "summary_only": true})).unwrap();
    let sum_json = store.inspect_json(&sum_req);
    assert!(sum_json.len() <= MAX_SUMMARY_JSON_CHARS);
    assert!(matches!(
        store.inspect(&sum_req),
        InspectResponse::Summary(_)
    ));
}

#[test]
fn apply_batch_respects_sequential_order_for_promote_then_edit_and_delete_then_create() {
    let mut store = SceneStore::new(sample_manifest()).unwrap();
    let eval = MockEvaluator::ok();
    let mut t2 = RecordingTier2::default();

    // Seed Tier-1 object "x".
    let seed = store.apply_batch(
        ApplyRequest {
            tx_id: "tx_seed".into(),
            state_layer: "Interior_Morning".into(),
            ops: vec![SceneOp::LayerA(LayerAOp {
                handle: "x".into(),
                op: None,
                collection: Some("Room_Bedroom".into()),
                geometry_class: Some(GeometryClass::SolidMesh),
                expect_smooth_arc: None,
                uv_handedness: None,
                support_mode: None,
                pipe: Some("box(1,1,1)".into()),
            })],
            gate: GateConfig::default(),
        },
        &eval,
        &mut t2,
    );
    assert_eq!(seed.status, "committed");
    assert_eq!(
        store.state().objects.get("x").unwrap().owner,
        Owner::Tier1Forma
    );
    assert_eq!(store.state().tx_seq, 1);

    // [LayerB(promote "x"), LayerA(edit "x")] MUST fail with ImmutableTier2Handle and roll back.
    let bad_order = store.apply_batch(
        ApplyRequest {
            tx_id: "tx_promote_then_edit".into(),
            state_layer: "Interior_Morning".into(),
            ops: vec![
                SceneOp::LayerB(LayerBOp {
                    handle: "x".into(),
                    op: "uber_material_bind".into(),
                    collection: Some("Room_Bedroom".into()),
                    uber_mat: Some("Uber_Wood".into()),
                    ..LayerBOp::default()
                }),
                SceneOp::LayerA(LayerAOp {
                    handle: "x".into(),
                    op: None,
                    collection: Some("Room_Bedroom".into()),
                    geometry_class: None,
                    expect_smooth_arc: None,
                    uv_handedness: None,
                    support_mode: None,
                    pipe: Some("box(2,2,2)".into()),
                }),
            ],
            gate: GateConfig::default(),
        },
        &eval,
        &mut t2,
    );
    assert_eq!(bad_order.status, "rolled_back");
    assert!(bad_order.rolled_back);
    assert!(bad_order.promoted_handles.is_empty());
    assert_eq!(
        bad_order.error,
        Some(IrError::ImmutableTier2Handle { handle: "x".into() })
    );
    assert_eq!(t2.rolled_back, vec!["tx_promote_then_edit"]);
    assert_eq!(store.state().tx_seq, 1);
    assert_eq!(
        store.state().objects.get("x").unwrap().owner,
        Owner::Tier1Forma
    );
    assert_eq!(
        store.state().objects.get("x").unwrap().pipe.as_deref(),
        Some("box(1,1,1)")
    );

    // Promote "x" legitimately to Tier-2, then test [LayerB(delete "x"), LayerA(create "x")].
    let promote = store.apply_batch(
        ApplyRequest {
            tx_id: "tx_promote".into(),
            state_layer: "Interior_Morning".into(),
            ops: vec![SceneOp::LayerB(LayerBOp {
                handle: "x".into(),
                op: "uber_material_bind".into(),
                collection: Some("Room_Bedroom".into()),
                uber_mat: Some("Uber_Wood".into()),
                ..LayerBOp::default()
            })],
            gate: GateConfig::default(),
        },
        &eval,
        &mut t2,
    );
    assert_eq!(promote.status, "committed");
    assert_eq!(
        store.state().objects.get("x").unwrap().owner,
        Owner::Tier2Bpy
    );

    let del_and_recreate = store.apply_batch(
        ApplyRequest {
            tx_id: "tx_del_create".into(),
            state_layer: "Interior_Morning".into(),
            ops: vec![
                SceneOp::LayerB(LayerBOp::delete("x")),
                SceneOp::LayerA(LayerAOp {
                    handle: "x".into(),
                    op: None,
                    collection: Some("Room_Bedroom".into()),
                    geometry_class: Some(GeometryClass::SolidMesh),
                    expect_smooth_arc: None,
                    uv_handedness: None,
                    support_mode: None,
                    pipe: Some("box(3,3,3)".into()),
                }),
            ],
            gate: GateConfig::default(),
        },
        &eval,
        &mut t2,
    );
    assert_eq!(del_and_recreate.status, "committed");
    assert!(!del_and_recreate.rolled_back);
    let x_new = store.state().objects.get("x").unwrap();
    assert_eq!(x_new.owner, Owner::Tier1Forma);
    assert_eq!(x_new.pipe.as_deref(), Some("box(3,3,3)"));
    assert!(x_new.uber_mat.is_none());
}
