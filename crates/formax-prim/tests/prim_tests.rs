use formax_prim::{eval_pipe, MeshData, PrimError, ScultaAdapter};
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;

fn quantize(p: [f32; 3]) -> [i32; 3] {
    [
        (p[0] * 10_000.0).round() as i32,
        (p[1] * 10_000.0).round() as i32,
        (p[2] * 10_000.0).round() as i32,
    ]
}

fn assert_watertight_and_outward(m: &MeshData, name: &str) {
    assert!(!m.positions.is_empty(), "{name}: empty positions");
    assert_eq!(
        m.positions.len(),
        m.normals.len(),
        "{name}: pos/norm length mismatch"
    );
    assert_eq!(m.indices.len() % 3, 0, "{name}: non-triangle indices");

    let mut edges: HashMap<([i32; 3], [i32; 3]), usize> = HashMap::new();
    for tri in m.indices.as_chunks::<3>().0 {
        let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
        let (p0, p1, p2) = (m.positions[i0], m.positions[i1], m.positions[i2]);
        let e1 = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
        let e2 = [p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2]];
        let cx = [
            e1[1] * e2[2] - e1[2] * e2[1],
            e1[2] * e2[0] - e1[0] * e2[2],
            e1[0] * e2[1] - e1[1] * e2[0],
        ];
        let avg_n = [
            m.normals[i0][0] + m.normals[i1][0] + m.normals[i2][0],
            m.normals[i0][1] + m.normals[i1][1] + m.normals[i2][1],
            m.normals[i0][2] + m.normals[i1][2] + m.normals[i2][2],
        ];
        let dot = cx[0] * avg_n[0] + cx[1] * avg_n[1] + cx[2] * avg_n[2];
        assert!(
            dot > 0.0,
            "{name}: inverted winding on triangle {tri:?} (dot={dot})"
        );

        let (q0, q1, q2) = (quantize(p0), quantize(p1), quantize(p2));
        for (a, b) in [(q0, q1), (q1, q2), (q2, q0)] {
            assert_ne!(a, b, "{name}: degenerate edge");
            *edges.entry((a, b)).or_insert(0) += 1;
        }
    }
    for (&(a, b), &count) in &edges {
        let rev = edges.get(&(b, a)).copied().unwrap_or(0);
        assert_eq!(
            count, rev,
            "{name}: non-watertight edge {a:?}->{b:?} (fwd={count}, rev={rev})"
        );
    }
}

fn assert_aabb_close(actual: [[f32; 3]; 2], expected: [[f32; 3]; 2], tol: f32) {
    for k in 0..2 {
        for c in 0..3 {
            let diff = (actual[k][c] - expected[k][c]).abs();
            assert!(
                diff <= tol,
                "AABB mismatch at [{k}][{c}]: got {}, expected {} (diff={diff})",
                actual[k][c],
                expected[k][c]
            );
        }
    }
}

#[test]
fn rfc_pipe_cyl_bevel_translate_aabb_and_watertight() {
    let pipe = "cyl(r=0.4,h=1.2,seg=32) | bevel(sharp:30,0.015) | translate(0,0,0.6)";
    let mesh = eval_pipe(pipe).expect("RFC pipe should evaluate");
    assert_aabb_close(mesh.aabb(), [[-0.4, -0.4, 0.0], [0.4, 0.4, 1.2]], 1e-4);
    assert_watertight_and_outward(&mesh, "rfc_cyl");
}

#[test]
fn glb_export_header_alignment_and_json_schema() {
    let mesh =
        eval_pipe("cyl(r=0.4,h=1.2,seg=32) | bevel(sharp:30,0.015) | translate(0,0,0.6)").unwrap();
    let glb = mesh.to_glb_bytes();

    assert!(glb.len() >= 28);
    assert_eq!(
        u32::from_le_bytes(glb[0..4].try_into().unwrap()),
        0x46546C67
    );
    assert_eq!(u32::from_le_bytes(glb[4..8].try_into().unwrap()), 2);
    assert_eq!(
        u32::from_le_bytes(glb[8..12].try_into().unwrap()) as usize,
        glb.len()
    );

    let json_len = u32::from_le_bytes(glb[12..16].try_into().unwrap()) as usize;
    assert_eq!(json_len % 4, 0);
    assert_eq!(
        u32::from_le_bytes(glb[16..20].try_into().unwrap()),
        0x4E4F534A
    );
    let json_slice = &glb[20..20 + json_len];
    let v: Value = serde_json::from_slice(json_slice).expect("valid glTF JSON");

    assert_eq!(v["asset"]["version"], "2.0");
    assert_eq!(v["asset"]["generator"], "formax-prim");
    assert_eq!(v["scene"], 0);
    assert_eq!(v["accessors"][0]["count"], mesh.positions.len());
    assert_eq!(v["accessors"][1]["count"], mesh.normals.len());
    assert_eq!(v["accessors"][2]["count"], mesh.indices.len());
    assert_eq!(v["accessors"][2]["componentType"], 5125);
    assert_eq!(v["accessors"][2]["type"], "SCALAR");

    let min_arr = v["accessors"][0]["min"].as_array().unwrap();
    let max_arr = v["accessors"][0]["max"].as_array().unwrap();
    assert!((min_arr[0].as_f64().unwrap() - (-0.4)).abs() < 1e-4);
    assert!((max_arr[2].as_f64().unwrap() - 1.2).abs() < 1e-4);

    let bin_off = 20 + json_len;
    let bin_len = u32::from_le_bytes(glb[bin_off..bin_off + 4].try_into().unwrap()) as usize;
    assert_eq!(bin_len % 4, 0);
    assert_eq!(
        u32::from_le_bytes(glb[bin_off + 4..bin_off + 8].try_into().unwrap()),
        0x004E4942
    );
    assert_eq!(bin_off + 8 + bin_len, glb.len());
    assert_eq!(v["buffers"][0]["byteLength"], bin_len);
}

#[test]
fn all_primitives_and_bevels() {
    let c = eval_pipe("cube(2.0)").unwrap();
    assert_eq!(c.positions.len(), 24);
    assert_eq!(c.indices.len(), 36);
    assert_aabb_close(c.aabb(), [[-1.0, -1.0, -1.0], [1.0, 1.0, 1.0]], 1e-5);
    assert_watertight_and_outward(&c, "cube");

    let b = eval_pipe("box(w=2.0, d=1.0, h=0.5) | bevel(0.1)").unwrap();
    assert_aabb_close(b.aabb(), [[-1.0, -0.5, -0.25], [1.0, 0.5, 0.25]], 1e-5);
    assert_watertight_and_outward(&b, "beveled_box");

    // Excessive bevel should clamp safely and stay watertight
    let b_clamp = eval_pipe("box(1, 1, 1) | bevel(5.0)").unwrap();
    assert_aabb_close(b_clamp.aabb(), [[-0.5, -0.5, -0.5], [0.5, 0.5, 0.5]], 1e-5);
    assert_watertight_and_outward(&b_clamp, "clamped_box");

    let s = eval_pipe("sphere(r=0.5, seg=24)").unwrap();
    assert_aabb_close(s.aabb(), [[-0.5, -0.5, -0.5], [0.5, 0.5, 0.5]], 1e-4);
    assert_watertight_and_outward(&s, "sphere");

    let cone = eval_pipe("cone(r=0.5, h=1.0, seg=32) | bevel(0.05)").unwrap();
    assert_aabb_close(cone.aabb(), [[-0.5, -0.5, -0.5], [0.5, 0.5, 0.5]], 1e-4);
    assert_watertight_and_outward(&cone, "beveled_cone");

    let pl = eval_pipe("plane(w=2.0, d=4.0)").unwrap();
    assert_eq!(pl.positions.len(), 4);
    assert_eq!(pl.indices.len(), 6);
    assert_aabb_close(pl.aabb(), [[-1.0, -2.0, 0.0], [1.0, 2.0, 0.0]], 1e-5);
}

#[test]
fn transforms_scale_and_rotate_update_positions_and_normals() {
    let m = eval_pipe("cube(1.0) | scale(2, 4, 6)").unwrap();
    assert_aabb_close(m.aabb(), [[-1.0, -2.0, -3.0], [1.0, 2.0, 3.0]], 1e-5);
    assert_watertight_and_outward(&m, "scaled_cube");

    let u = eval_pipe("cube(1.0) | scale(3)").unwrap();
    assert_aabb_close(u.aabb(), [[-1.5, -1.5, -1.5], [1.5, 1.5, 1.5]], 1e-5);

    // Rotate plane (+Z normal) by 90 deg around X -> normal becomes -Y
    let r = eval_pipe("plane(2, 2) | rotate(90, 0, 0)").unwrap();
    assert_aabb_close(r.aabb(), [[-1.0, 0.0, -1.0], [1.0, 0.0, 1.0]], 1e-4);
    for n in &r.normals {
        assert!((n[0]).abs() < 1e-4 && (n[1] - (-1.0)).abs() < 1e-4 && (n[2]).abs() < 1e-4);
    }
}

#[test]
fn error_cases_and_sculta_adapter_fallback() {
    assert_eq!(eval_pipe("   "), Err(PrimError::EmptyPipe));
    assert!(matches!(
        eval_pipe("unknown_op(1)"),
        Err(PrimError::UnknownOp(_))
    ));
    assert!(matches!(
        eval_pipe("cube(1) | scale(0, 1, 1)"),
        Err(PrimError::InvalidArg(_))
    ));

    let adapter = ScultaAdapter {
        binary_path: PathBuf::from("/nonexistent/path/to/sculta-binary"),
    };
    assert_eq!(
        adapter.eval_pipe_external("cyl(r=0.5,h=1.0)"),
        Err(PrimError::ScultaUnavailable)
    );
}

#[test]
fn non_finite_inputs_are_rejected() {
    let bad_pipes = [
        "cyl(r=NaN,h=1.0,seg=16)",
        "cyl(r=inf,h=1.0,seg=16)",
        "cyl(r=0.5,h=-inf,seg=16)",
        "box(w=NaN,d=1,h=1)",
        "box(w=1,d=inf,h=1)",
        "cube(NaN)",
        "sphere(r=inf,seg=16)",
        "cone(r=NaN,h=1,seg=16)",
        "plane(w=1,d=-inf)",
        "cube(1) | bevel(sharp:30,NaN)",
        "cube(1) | bevel(sharp:inf,0.01)",
        "cube(1) | bevel(inf)",
        "cube(1) | translate(NaN,0,0)",
        "cube(1) | translate(0,inf,0)",
        "cube(1) | scale(NaN)",
        "cube(1) | scale(1,-inf,1)",
        "cube(1) | rotate(NaN,0,0)",
        "cube(1) | rotate(0,0,inf)",
    ];
    for pipe in bad_pipes {
        let res = eval_pipe(pipe);
        assert!(
            matches!(res, Err(PrimError::InvalidArg(_))),
            "expected InvalidArg for '{pipe}', got {res:?}"
        );
    }
}

#[test]
fn edge_cases_reflection_parse_errors_and_empty_glb() {
    // Reflection / negative scale preserves outward winding and watertightness
    for pipe in [
        "cube(1.0) | scale(-1, 1, 1)",
        "cube(1.0) | scale(-1, -1, -1)",
        "cube(1.0) | scale(-1, -1, 1)",
    ] {
        let m = eval_pipe(pipe).expect("negative scale should evaluate");
        assert_aabb_close(m.aabb(), [[-0.5, -0.5, -0.5], [0.5, 0.5, 0.5]], 1e-5);
        assert_watertight_and_outward(&m, pipe);
    }

    // Malformed parentheses return ParseError; transform without mesh returns InvalidArg
    assert!(matches!(
        eval_pipe("cyl(r=0.5"),
        Err(PrimError::ParseError(_))
    ));
    assert!(matches!(eval_pipe("cyl)"), Err(PrimError::ParseError(_))));
    assert!(matches!(
        eval_pipe("translate(0, 0, 1)"),
        Err(PrimError::InvalidArg(_))
    ));
    assert!(matches!(
        eval_pipe("cube(1) | bevel(sharp:-10, 0.01)"),
        Err(PrimError::InvalidArg(_))
    ));
    assert!(matches!(
        eval_pipe("cube(1) | bevel(-0.01)"),
        Err(PrimError::InvalidArg(_))
    ));

    // Empty MeshData still produces a valid 4-byte-aligned GLB 2.0 container
    let glb = MeshData::default().to_glb_bytes();
    assert_eq!(glb.len() % 4, 0);
    assert_eq!(
        u32::from_le_bytes(glb[0..4].try_into().unwrap()),
        0x46546C67
    );
    assert_eq!(
        u32::from_le_bytes(glb[8..12].try_into().unwrap()) as usize,
        glb.len()
    );
    let json_len = u32::from_le_bytes(glb[12..16].try_into().unwrap()) as usize;
    assert_eq!(json_len % 4, 0);
    let v: Value = serde_json::from_slice(&glb[20..20 + json_len]).expect("valid empty glTF JSON");
    assert_eq!(v["buffers"][0]["byteLength"], 0);
    assert_eq!(v["accessors"][0]["count"], 0);

    // ScultaAdapter handles failing/empty-stdout child process cleanly without hanging
    let adapter = ScultaAdapter {
        binary_path: PathBuf::from("/bin/false"),
    };
    assert_eq!(
        adapter.eval_pipe_external("cube(1)"),
        Err(PrimError::ScultaUnavailable)
    );
}
