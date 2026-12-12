use formax_ir::{
    resolve_socket_index, scene_inspect_json, ApplyRequest, CollectionSpec, EvaluatedGeometry,
    G0Violation, GateConfig, GeometryClass, InspectRequest, InspectResponse, IrError,
    LayerAEvaluator, LayerAOp, LayerBOp, NoopTier2Executor, Owner, RegressionAnchor, SceneManifest,
    SceneOp, SceneState, SceneStore, ShaderGraph, ShaderNode, StateSpec, SupportMode,
    Tier2Executor, UvHandedness, MAX_SUMMARY_JSON_CHARS,
};
use serde_json::json;
use std::collections::BTreeMap;

struct HardeningEvaluator {
    fail_on_substring: Option<String>,
}

impl HardeningEvaluator {
    fn ok() -> Self {
        Self {
            fail_on_substring: None,
        }
    }

    fn failing_on(substr: impl Into<String>) -> Self {
        Self {
            fail_on_substring: Some(substr.into()),
        }
    }
}

impl LayerAEvaluator for HardeningEvaluator {
    fn eval_pipe(&self, pipe: &str) -> Result<EvaluatedGeometry, String> {
        let lower = pipe.to_ascii_lowercase();
        if lower.contains("nan")
            || lower.contains("inf")
            || lower.contains("scale(0")
            || lower.contains("r=-")
        {
            return Err(format!("non-finite or invalid parameter in pipe '{pipe}'"));
        }
        if let Some(sub) = &self.fail_on_substring {
            if pipe.contains(sub.as_str()) {
                return Err(format!("simulated eval failure on '{pipe}'"));
            }
        }
        Ok(EvaluatedGeometry {
            aabb: [[-0.5, -0.5, 0.0], [0.5, 0.5, 1.0]],
            glb_bytes: format!("glTF:{pipe}").into_bytes(),
        })
    }
}

#[derive(Default)]
struct FaultyTier2 {
    imported: Vec<(String, String)>,
    layer_b_calls: Vec<(String, String, String)>,
    committed: Vec<String>,
    rolled_back: Vec<String>,
    fail_import_on_handle: Option<String>,
    fail_layer_b_on_op: Option<String>,
    fail_layer_b_on_handle: Option<String>,
    fail_g0_rpc: bool,
    fail_commit: bool,
    g0_violations: Vec<G0Violation>,
}

impl Tier2Executor for FaultyTier2 {
    fn import_frozen_glb(&mut self, tx_id: &str, handle: &str, _glb: &[u8]) -> Result<(), String> {
        if self.fail_import_on_handle.as_deref() == Some(handle) {
            return Err(format!("import failed for '{handle}'"));
        }
        self.imported.push((tx_id.into(), handle.into()));
        Ok(())
    }

    fn apply_layer_b(&mut self, tx_id: &str, op: &LayerBOp) -> Result<Vec<String>, String> {
        if self.fail_layer_b_on_op.as_deref() == Some(op.op.as_str())
            || self.fail_layer_b_on_handle.as_deref() == Some(op.handle.as_str())
        {
            return Err(format!("layer_b failed on '{}' op '{}'", op.handle, op.op));
        }
        self.layer_b_calls
            .push((tx_id.into(), op.handle.clone(), op.op.clone()));
        Ok(vec![])
    }

    fn run_g0(&mut self, _tx_id: &str, _state: &SceneState) -> Result<Vec<G0Violation>, String> {
        if self.fail_g0_rpc {
            return Err("g0 worker rpc timeout".into());
        }
        Ok(self.g0_violations.clone())
    }

    fn commit(&mut self, tx_id: &str) -> Result<(), String> {
        if self.fail_commit {
            return Err("commit disk full".into());
        }
        self.committed.push(tx_id.into());
        Ok(())
    }

    fn rollback(&mut self, tx_id: &str) -> Result<(), String> {
        self.rolled_back.push(tx_id.into());
        Ok(())
    }
}

fn manifest_with_two_scenes() -> SceneManifest {
    let mut m = SceneManifest {
        material_cap: 10,
        ..SceneManifest::default()
    };
    m.collections.insert(
        "Col_Interior".into(),
        CollectionSpec {
            owner_scene: "Scene_A".into(),
            exclusivity: "single_primary".into(),
        },
    );
    m.collections.insert(
        "Col_Exterior".into(),
        CollectionSpec {
            owner_scene: "Scene_B".into(),
            exclusivity: "single_primary".into(),
        },
    );
    m.collections.insert(
        "Col_Shared".into(),
        CollectionSpec {
            owner_scene: "Scene_A".into(),
            exclusivity: "shared".into(),
        },
    );
    m.states.insert(
        "State_A".into(),
        StateSpec {
            scene: "Scene_A".into(),
            view_layer: "VL_A".into(),
            active_collections: vec!["Col_Interior".into(), "Col_Shared".into()],
            camera: "Cam_A".into(),
            world: Some("World_A".into()),
            light_linking: BTreeMap::new(),
        },
    );
    m.states.insert(
        "State_B".into(),
        StateSpec {
            scene: "Scene_B".into(),
            view_layer: "VL_B".into(),
            active_collections: vec!["Col_Exterior".into(), "Col_Shared".into()],
            camera: "Cam_B".into(),
            world: None,
            light_linking: BTreeMap::new(),
        },
    );
    m
}

fn layer_a_create(handle: &str, col: &str, pipe: &str) -> SceneOp {
    SceneOp::LayerA(LayerAOp {
        handle: handle.into(),
        op: None,
        collection: Some(col.into()),
        geometry_class: Some(GeometryClass::SolidMesh),
        expect_smooth_arc: None,
        uv_handedness: None,
        support_mode: Some(SupportMode::Grounded),
        pipe: Some(pipe.into()),
    })
}

fn layer_a_delete(handle: &str) -> SceneOp {
    SceneOp::LayerA(LayerAOp {
        handle: handle.into(),
        op: Some("delete".into()),
        ..LayerAOp::default()
    })
}

#[test]
fn two_pc_full_rollback_on_mid_batch_and_last_op_failures() {
    let mut store = SceneStore::new(manifest_with_two_scenes()).unwrap();
    let eval = HardeningEvaluator::failing_on("BOOM");
    let mut t2 = FaultyTier2::default();

    // Seed baseline committed state with one Tier-1 and one Tier-2 object.
    let seed = store.apply_batch(
        ApplyRequest {
            tx_id: "tx_seed".into(),
            state_layer: "State_A".into(),
            ops: vec![
                layer_a_create("keep_t1", "Col_Interior", "box(1,1,1)"),
                layer_a_create("keep_t2", "Col_Interior", "cyl(r=0.3,h=1.0,seg=16)"),
                SceneOp::LayerB(LayerBOp {
                    handle: "keep_t2".into(),
                    op: "uber_material_bind".into(),
                    collection: Some("Col_Interior".into()),
                    uber_mat: Some("Uber_Base".into()),
                    ..LayerBOp::default()
                }),
            ],
            gate: GateConfig::default(),
        },
        &eval,
        &mut t2,
    );
    assert_eq!(seed.status, "committed");
    assert_eq!(store.state().tx_seq, 1);
    let baseline = store.snapshot();

    // Case 1: Mid-batch Layer A eval failure after creating, modifying, and deleting existing objects.
    let mid_fail = store.apply_batch(
        ApplyRequest {
            tx_id: "tx_mid_eval_fail".into(),
            state_layer: "State_A".into(),
            ops: vec![
                layer_a_create("ephemeral_1", "Col_Interior", "box(2,2,2)"),
                SceneOp::LayerB(LayerBOp::delete("keep_t2")),
                layer_a_create("boom_obj", "Col_Interior", "box(BOOM)"),
                layer_a_create("ephemeral_2", "Col_Interior", "cube(1)"),
            ],
            gate: GateConfig::default(),
        },
        &eval,
        &mut t2,
    );
    assert_eq!(mid_fail.status, "rolled_back");
    assert!(mid_fail.rolled_back);
    assert!(mid_fail.promoted_handles.is_empty());
    assert!(matches!(
        mid_fail.error,
        Some(IrError::LayerAEvalFailed { ref handle, .. }) if handle == "boom_obj"
    ));
    assert_eq!(store.snapshot(), baseline);
    assert_eq!(t2.rolled_back, vec!["tx_mid_eval_fail"]);

    // Case 2: Last op fails in Tier-2 apply_layer_b after promoting a Tier-1 handle in the same batch.
    t2.fail_layer_b_on_handle = Some("final_bad".into());
    let last_fail = store.apply_batch(
        ApplyRequest {
            tx_id: "tx_last_t2_fail".into(),
            state_layer: "State_A".into(),
            ops: vec![
                layer_a_create("ephemeral_3", "Col_Interior", "cube(0.5)"),
                SceneOp::LayerB(LayerBOp {
                    handle: "keep_t1".into(),
                    op: "promote".into(),
                    collection: Some("Col_Interior".into()),
                    ..LayerBOp::default()
                }),
                SceneOp::LayerB(LayerBOp {
                    handle: "final_bad".into(),
                    op: "modifier".into(),
                    collection: Some("Col_Interior".into()),
                    ..LayerBOp::default()
                }),
            ],
            gate: GateConfig::default(),
        },
        &eval,
        &mut t2,
    );
    assert_eq!(last_fail.status, "rolled_back");
    assert!(last_fail.rolled_back);
    assert!(last_fail.promoted_handles.is_empty());
    assert!(matches!(
        last_fail.error,
        Some(IrError::Tier2Failed { ref op, .. }) if op == "modifier"
    ));
    assert_eq!(store.snapshot(), baseline);
    assert_eq!(
        store.state().objects.get("keep_t1").unwrap().owner,
        Owner::Tier1Forma
    );
    assert_eq!(t2.rolled_back, vec!["tx_mid_eval_fail", "tx_last_t2_fail"]);

    // Case 3: import_frozen_glb failure rolls back cleanly.
    t2.fail_layer_b_on_handle = None;
    t2.fail_import_on_handle = Some("keep_t1".into());
    let import_fail = store.apply_batch(
        ApplyRequest {
            tx_id: "tx_import_fail".into(),
            state_layer: "State_A".into(),
            ops: vec![
                layer_a_create("ephemeral_4", "Col_Interior", "cube(1.0)"),
                SceneOp::LayerB(LayerBOp {
                    handle: "keep_t1".into(),
                    op: "promote".into(),
                    ..LayerBOp::default()
                }),
            ],
            gate: GateConfig::default(),
        },
        &eval,
        &mut t2,
    );
    assert!(import_fail.rolled_back);
    assert!(matches!(
        import_fail.error,
        Some(IrError::Tier2Failed { ref op, .. }) if op == "import_frozen_glb"
    ));
    assert_eq!(store.snapshot(), baseline);

    // Case 4: G0 worker RPC error rolls back cleanly.
    t2.fail_import_on_handle = None;
    t2.fail_g0_rpc = true;
    let g0_rpc_fail = store.apply_batch(
        ApplyRequest {
            tx_id: "tx_g0_rpc_fail".into(),
            state_layer: "State_A".into(),
            ops: vec![layer_a_create("ephemeral_5", "Col_Interior", "cube(1.0)")],
            gate: GateConfig { run_g0: true },
        },
        &eval,
        &mut t2,
    );
    assert!(g0_rpc_fail.rolled_back);
    assert!(matches!(
        g0_rpc_fail.error,
        Some(IrError::Tier2Failed { ref op, .. }) if op == "run_g0"
    ));
    assert_eq!(store.snapshot(), baseline);
    assert_eq!(t2.committed, vec!["tx_seed"]);
}

#[test]
fn rejects_nan_inf_and_extreme_parameters_in_manifest_and_pipes() {
    // 1. RegressionAnchor threshold validation rejects NaN, +/-Inf, zero/negative PSNR, negative MAE.
    let bad_anchors = [
        (f32::NAN, 1.0),
        (f32::INFINITY, 1.0),
        (f32::NEG_INFINITY, 1.0),
        (0.0, 1.0),
        (-12.5, 1.0),
        (30.0, f32::NAN),
        (30.0, f32::INFINITY),
        (30.0, f32::NEG_INFINITY),
        (30.0, -0.0001),
    ];
    for (idx, (psnr, mae)) in bad_anchors.into_iter().enumerate() {
        let mut m = manifest_with_two_scenes();
        m.regression_anchors.push(RegressionAnchor {
            id: format!("anchor_{idx}"),
            state: "State_A".into(),
            psnr_min_db: psnr,
            sky_mae_u8_max: mae,
        });
        let err = SceneStore::new(m).expect_err("must reject bad anchor thresholds");
        assert!(matches!(err, IrError::InvalidManifest { .. }));
    }

    // Boundary valid anchor: smallest positive PSNR and zero MAE.
    let mut boundary_ok = manifest_with_two_scenes();
    boundary_ok.regression_anchors.push(RegressionAnchor {
        id: "anchor_boundary".into(),
        state: "State_A".into(),
        psnr_min_db: f32::MIN_POSITIVE,
        sky_mae_u8_max: 0.0,
    });
    assert!(SceneStore::new(boundary_ok).is_ok());

    // Empty/whitespace owner_scene and duplicate anchor IDs must be rejected.
    let mut bad_owner = manifest_with_two_scenes();
    bad_owner.collections.insert(
        "Col_EmptyOwner".into(),
        CollectionSpec {
            owner_scene: "   \t  ".into(),
            exclusivity: "single_primary".into(),
        },
    );
    assert!(SceneStore::new(bad_owner).is_err());

    let mut dup_anchor = manifest_with_two_scenes();
    for _ in 0..2 {
        dup_anchor.regression_anchors.push(RegressionAnchor {
            id: "dup_id".into(),
            state: "State_A".into(),
            psnr_min_db: 32.0,
            sky_mae_u8_max: 1.5,
        });
    }
    assert!(SceneStore::new(dup_anchor).is_err());

    // 2. Pipe evaluation with NaN/Inf/degenerate params triggers rollback and preserves store.
    let mut store = SceneStore::new(manifest_with_two_scenes()).unwrap();
    let eval = HardeningEvaluator::ok();
    let mut t2 = FaultyTier2::default();
    let baseline = store.snapshot();

    for (i, bad_pipe) in [
        "box(NaN,1,1)",
        "box(1,inf,1)",
        "box(1,1,-inf)",
        "cube(1) | scale(0,0,0)",
        "cyl(r=-1,h=1,seg=8)",
    ]
    .into_iter()
    .enumerate()
    {
        let resp = store.apply_batch(
            ApplyRequest {
                tx_id: format!("tx_bad_param_{i}"),
                state_layer: "State_A".into(),
                ops: vec![layer_a_create("bad_obj", "Col_Interior", bad_pipe)],
                gate: GateConfig::default(),
            },
            &eval,
            &mut t2,
        );
        assert!(resp.rolled_back, "pipe '{bad_pipe}' should roll back");
        assert!(matches!(resp.error, Some(IrError::LayerAEvalFailed { .. })));
        assert_eq!(store.snapshot(), baseline);
    }

    // 3. Layer A op with missing pipe fails with InvalidOp.
    let missing_pipe = store.apply_batch(
        ApplyRequest {
            tx_id: "tx_missing_pipe".into(),
            state_layer: "State_A".into(),
            ops: vec![SceneOp::LayerA(LayerAOp {
                handle: "no_pipe".into(),
                op: None,
                collection: Some("Col_Interior".into()),
                pipe: None,
                ..LayerAOp::default()
            })],
            gate: GateConfig::default(),
        },
        &eval,
        &mut t2,
    );
    assert!(missing_pipe.rolled_back);
    assert!(matches!(
        missing_pipe.error,
        Some(IrError::InvalidOp { .. })
    ));
    assert_eq!(store.snapshot(), baseline);
}

#[test]
fn duplicate_and_missing_handle_edge_cases() {
    let mut store = SceneStore::new(manifest_with_two_scenes()).unwrap();
    let eval = HardeningEvaluator::ok();
    let mut t2 = FaultyTier2::default();

    // Deleting a non-existent handle via Layer A is a clean no-op without calling Tier2.
    let del_missing_a = store.apply_batch(
        ApplyRequest {
            tx_id: "tx_del_missing_a".into(),
            state_layer: "State_A".into(),
            ops: vec![layer_a_delete("ghost_a")],
            gate: GateConfig::default(),
        },
        &eval,
        &mut t2,
    );
    assert_eq!(del_missing_a.status, "committed");
    assert!(t2.layer_b_calls.is_empty());
    assert!(store.state().objects.is_empty());

    // Deleting a non-existent handle via Layer B forwards delete to Tier2 and keeps store empty.
    let del_missing_b = store.apply_batch(
        ApplyRequest {
            tx_id: "tx_del_missing_b".into(),
            state_layer: "State_A".into(),
            ops: vec![SceneOp::LayerB(LayerBOp::delete("ghost_b"))],
            gate: GateConfig::default(),
        },
        &eval,
        &mut t2,
    );
    assert_eq!(del_missing_b.status, "committed");
    assert_eq!(t2.layer_b_calls.len(), 1);
    assert!(store.state().objects.is_empty());

    // Same handle created, updated, promoted, and given two Layer B ops in one batch -> promoted once.
    let multi_same = store.apply_batch(
        ApplyRequest {
            tx_id: "tx_multi_same".into(),
            state_layer: "State_A".into(),
            ops: vec![
                layer_a_create("hero", "Col_Interior", "box(1,1,1)"),
                layer_a_create("hero", "Col_Interior", "box(2,2,2)"),
                SceneOp::LayerB(LayerBOp {
                    handle: "hero".into(),
                    op: "uber_material_bind".into(),
                    collection: Some("Col_Interior".into()),
                    uber_mat: Some("Uber_Metal".into()),
                    ..LayerBOp::default()
                }),
                SceneOp::LayerB(LayerBOp {
                    handle: "hero".into(),
                    op: "shader_graph".into(),
                    nodes: vec![
                        ShaderNode {
                            id: "n1".into(),
                            node_type: "ShaderNodeMixShader".into(),
                            inputs: BTreeMap::new(),
                        },
                        ShaderNode {
                            id: "n2".into(),
                            node_type: "MixShader".into(),
                            inputs: BTreeMap::new(),
                        },
                    ],
                    output: Some("@n1".into()),
                    ..LayerBOp::default()
                }),
            ],
            gate: GateConfig::default(),
        },
        &eval,
        &mut t2,
    );
    assert_eq!(multi_same.status, "committed");
    assert_eq!(multi_same.promoted_handles, vec!["hero"]);
    assert_eq!(store.state().objects.len(), 1);
    let hero = store.state().objects.get("hero").unwrap();
    assert_eq!(hero.owner, Owner::Tier2Bpy);
    assert_eq!(hero.pipe.as_deref(), Some("box(2,2,2)"));
    assert_eq!(hero.tier2_features, vec!["MixShader"]);

    // Same-batch create -> promote -> delete leaves handle absent and removes it from promoted_handles.
    let create_promote_del = store.apply_batch(
        ApplyRequest {
            tx_id: "tx_cpd".into(),
            state_layer: "State_A".into(),
            ops: vec![
                layer_a_create("temp_x", "Col_Interior", "cube(1)"),
                SceneOp::LayerB(LayerBOp {
                    handle: "temp_x".into(),
                    op: "promote".into(),
                    ..LayerBOp::default()
                }),
                layer_a_delete("temp_x"),
            ],
            gate: GateConfig::default(),
        },
        &eval,
        &mut t2,
    );
    assert_eq!(create_promote_del.status, "committed");
    assert!(create_promote_del.promoted_handles.is_empty());
    assert!(!store.state().objects.contains_key("temp_x"));

    // Unknown state_layer must fail with UnknownStateLayer.
    let unknown_state = store.apply_batch(
        ApplyRequest {
            tx_id: "tx_unknown_state".into(),
            state_layer: "State_Nonexistent".into(),
            ops: vec![layer_a_create("x", "Col_Interior", "cube(1)")],
            gate: GateConfig::default(),
        },
        &eval,
        &mut t2,
    );
    assert!(unknown_state.rolled_back);
    assert_eq!(
        unknown_state.error,
        Some(IrError::UnknownStateLayer {
            state_layer: "State_Nonexistent".into()
        })
    );

    // Empty ops batch commits cleanly and increments tx_seq.
    let seq_before = store.state().tx_seq;
    let empty_batch = store.apply_batch(
        ApplyRequest {
            tx_id: "tx_empty".into(),
            state_layer: "State_A".into(),
            ops: vec![],
            gate: GateConfig::default(),
        },
        &eval,
        &mut t2,
    );
    assert_eq!(empty_batch.status, "committed");
    assert_eq!(store.state().tx_seq, seq_before + 1);

    // Socket alias resolution handles both prefixed and unprefixed node types cleanly.
    assert_eq!(
        resolve_socket_index("ShaderNodeMixShader", "Shader_2"),
        Some(2)
    );
    assert_eq!(
        resolve_socket_index("ShaderNodeAddShader", "Shader_1"),
        Some(0)
    );
    assert_eq!(resolve_socket_index("ShaderNodeMixShader", "Unknown"), None);
}

#[test]
fn deterministic_canonical_serialization_across_insertion_orders() {
    let eval = HardeningEvaluator::ok();
    let mut noop = NoopTier2Executor;

    let mut store_a = SceneStore::new(manifest_with_two_scenes()).unwrap();
    let mut store_b = SceneStore::new(manifest_with_two_scenes()).unwrap();

    // Build store_a in forward order inside a single batch.
    let mut attrs_fwd = BTreeMap::new();
    attrs_fwd.insert("alpha".into(), json!(1));
    attrs_fwd.insert("zeta".into(), json!("hi"));

    let req_a = ApplyRequest {
        tx_id: "tx_fwd".into(),
        state_layer: "State_A".into(),
        ops: vec![
            layer_a_create("alpha_box", "Col_Interior", "box(1,1,1)"),
            layer_a_create("mu_cyl", "Col_Interior", "cyl(r=0.2,h=1.0,seg=12)"),
            layer_a_create("zeta_cube", "Col_Interior", "cube(0.5)"),
            SceneOp::LayerB(LayerBOp {
                handle: "mu_cyl".into(),
                op: "shader_graph".into(),
                collection: Some("Col_Interior".into()),
                uber_mat: Some("Uber_Shared".into()),
                object_attrs: attrs_fwd,
                shader_graph: Some(ShaderGraph {
                    engine_compat: "5.3".into(),
                    nodes: vec![
                        ShaderNode {
                            id: "n1".into(),
                            node_type: "AddShader".into(),
                            inputs: BTreeMap::new(),
                        },
                        ShaderNode {
                            id: "n2".into(),
                            node_type: "MixShader".into(),
                            inputs: BTreeMap::new(),
                        },
                    ],
                    output: "@n2".into(),
                }),
                ..LayerBOp::default()
            }),
        ],
        gate: GateConfig::default(),
    };
    assert_eq!(
        store_a.apply_batch(req_a, &eval, &mut noop).status,
        "committed"
    );

    // Build store_b in reverse order across multiple separate batches.
    let mut attrs_rev = BTreeMap::new();
    attrs_rev.insert("zeta".into(), json!("hi"));
    attrs_rev.insert("alpha".into(), json!(1));

    for (tx, op) in [
        (
            "tx_b1",
            layer_a_create("zeta_cube", "Col_Interior", "cube(0.5)"),
        ),
        (
            "tx_b2",
            layer_a_create("mu_cyl", "Col_Interior", "cyl(r=0.2,h=1.0,seg=12)"),
        ),
        (
            "tx_b3",
            layer_a_create("alpha_box", "Col_Interior", "box(1,1,1)"),
        ),
        (
            "tx_b4",
            SceneOp::LayerB(LayerBOp {
                handle: "mu_cyl".into(),
                op: "shader_graph".into(),
                collection: Some("Col_Interior".into()),
                uber_mat: Some("Uber_Shared".into()),
                object_attrs: attrs_rev,
                shader_graph: Some(ShaderGraph {
                    engine_compat: "5.3".into(),
                    nodes: vec![
                        ShaderNode {
                            id: "n1".into(),
                            node_type: "AddShader".into(),
                            inputs: BTreeMap::new(),
                        },
                        ShaderNode {
                            id: "n2".into(),
                            node_type: "MixShader".into(),
                            inputs: BTreeMap::new(),
                        },
                    ],
                    output: "@n2".into(),
                }),
                ..LayerBOp::default()
            }),
        ),
    ] {
        let r = store_b.apply_batch(
            ApplyRequest {
                tx_id: tx.into(),
                state_layer: "State_A".into(),
                ops: vec![op],
                gate: GateConfig::default(),
            },
            &eval,
            &mut noop,
        );
        assert_eq!(r.status, "committed");
    }

    let summary_req = InspectRequest::default();
    let full_req = InspectRequest {
        mode: "full".into(),
        state_layer: None,
        summary_only: false,
        top_k: 0,
    };

    let sum_a = scene_inspect_json(store_a.state(), &summary_req);
    let sum_b = scene_inspect_json(store_b.state(), &summary_req);
    assert_eq!(sum_a, sum_b);
    assert!(sum_a.len() <= MAX_SUMMARY_JSON_CHARS);

    let full_a = scene_inspect_json(store_a.state(), &full_req);
    let full_b = scene_inspect_json(store_b.state(), &full_req);
    assert_eq!(full_a, full_b);

    // Verify canonical BTreeMap ordering: alpha_box < mu_cyl < zeta_cube.
    if let InspectResponse::Full(full) = store_a.inspect(&full_req) {
        let handles: Vec<&str> = full.objects.iter().map(|o| o.handle.as_str()).collect();
        assert_eq!(handles, vec!["alpha_box", "mu_cyl", "zeta_cube"]);
    } else {
        panic!("expected full inspect response");
    }
}

#[test]
fn clean_state_integrity_across_interleaved_failures_and_commits() {
    let mut manifest = manifest_with_two_scenes();
    manifest.material_cap = 2;
    let mut store = SceneStore::new(manifest).unwrap();
    let eval = HardeningEvaluator::ok();
    let mut t2 = FaultyTier2::default();

    // Commit 1: add obj_1 (Tier-1)
    let r1 = store.apply_batch(
        ApplyRequest {
            tx_id: "tx_1".into(),
            state_layer: "State_A".into(),
            ops: vec![layer_a_create("obj_1", "Col_Interior", "box(1,1,1)")],
            gate: GateConfig::default(),
        },
        &eval,
        &mut t2,
    );
    assert_eq!(r1.status, "committed");
    assert_eq!(store.state().tx_seq, 1);

    // Fail 1: cross-scene exclusivity violation
    let f1 = store.apply_batch(
        ApplyRequest {
            tx_id: "tx_f1".into(),
            state_layer: "State_A".into(),
            ops: vec![layer_a_create("bad_col", "Col_Exterior", "box(1,1,1)")],
            gate: GateConfig { run_g0: true },
        },
        &eval,
        &mut t2,
    );
    assert!(f1.rolled_back);
    assert_eq!(store.state().tx_seq, 1);

    // Fail 2: material cap exceeded (cap = 2, attempting 3 distinct uber_mats)
    let f2 = store.apply_batch(
        ApplyRequest {
            tx_id: "tx_f2".into(),
            state_layer: "State_A".into(),
            ops: (0..3)
                .map(|i| {
                    SceneOp::LayerB(LayerBOp {
                        handle: format!("mat_obj_{i}"),
                        op: "uber_material_bind".into(),
                        collection: Some("Col_Interior".into()),
                        uber_mat: Some(format!("Uber_{i}")),
                        ..LayerBOp::default()
                    })
                })
                .collect(),
            gate: GateConfig::default(),
        },
        &eval,
        &mut t2,
    );
    assert!(f2.rolled_back);
    assert_eq!(store.state().material_count, 0);
    assert_eq!(store.state().tx_seq, 1);

    // Fail 3: commit failure
    t2.fail_commit = true;
    let f3 = store.apply_batch(
        ApplyRequest {
            tx_id: "tx_f3".into(),
            state_layer: "State_A".into(),
            ops: vec![layer_a_create("obj_2", "Col_Interior", "cube(1)")],
            gate: GateConfig::default(),
        },
        &eval,
        &mut t2,
    );
    assert!(f3.rolled_back);
    assert_eq!(store.state().objects.len(), 1);
    assert_eq!(store.state().tx_seq, 1);

    // Commit 2: recover cleanly after all failures
    t2.fail_commit = false;
    let r2 = store.apply_batch(
        ApplyRequest {
            tx_id: "tx_2".into(),
            state_layer: "State_A".into(),
            ops: vec![
                layer_a_create("obj_2", "Col_Interior", "cube(2)"),
                SceneOp::LayerB(LayerBOp {
                    handle: "obj_2".into(),
                    op: "uber_material_bind".into(),
                    collection: Some("Col_Interior".into()),
                    uber_mat: Some("Uber_Clean".into()),
                    uv_handedness: Some(UvHandedness::StrictPositive),
                    ..LayerBOp::default()
                }),
            ],
            gate: GateConfig::default(),
        },
        &eval,
        &mut t2,
    );
    assert_eq!(r2.status, "committed");
    assert_eq!(store.state().tx_seq, 2);
    assert_eq!(store.state().objects.len(), 2);
    assert_eq!(store.state().material_count, 1);
    assert_eq!(t2.committed, vec!["tx_1", "tx_2"]);
    assert_eq!(t2.rolled_back, vec!["tx_f1", "tx_f2", "tx_f3"]);
}
