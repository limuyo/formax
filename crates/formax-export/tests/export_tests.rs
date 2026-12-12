use formax_export::{export_to_bytes, export_to_file, ExportError, ExportFormat, NamedMesh};
use formax_prim::{eval_pipe, MeshData};

fn sample_scene() -> Vec<NamedMesh> {
    let box_mesh = eval_pipe("box(1.0, 2.0, 0.5)").expect("box pipe");
    let cyl_mesh = eval_pipe("cyl(0.4, 1.5, 16) | translate(2.0, 0.0, 0.0)").expect("cyl pipe");
    let sphere_mesh = eval_pipe("sphere(0.6, 12) | translate(0.0, 2.5, 0.0)").expect("sphere pipe");
    vec![
        NamedMesh {
            handle: "hero box".into(),
            mesh: box_mesh,
        },
        NamedMesh {
            handle: "pillar_cyl".into(),
            mesh: cyl_mesh,
        },
        NamedMesh {
            handle: "orb sphere".into(),
            mesh: sphere_mesh,
        },
    ]
}

#[test]
fn format_parse_and_as_str() {
    assert_eq!(ExportFormat::parse("obj"), Some(ExportFormat::Obj));
    assert_eq!(ExportFormat::parse("OBJ"), Some(ExportFormat::Obj));
    assert_eq!(ExportFormat::parse("Stl"), Some(ExportFormat::Stl));
    assert_eq!(ExportFormat::parse("PLY"), Some(ExportFormat::Ply));
    assert_eq!(ExportFormat::parse("gltf"), None);

    assert_eq!(ExportFormat::Obj.as_str(), "obj");
    assert_eq!(ExportFormat::Stl.as_str(), "stl");
    assert_eq!(ExportFormat::Ply.as_str(), "ply");
}

#[test]
fn obj_multi_object_counts_grouping_and_offsets() {
    let scene = sample_scene();
    let expected_verts: usize = scene.iter().map(|m| m.mesh.positions.len()).sum();
    let expected_tris: usize = scene.iter().map(|m| m.mesh.indices.len() / 3).sum();

    let bytes = export_to_bytes(&scene, ExportFormat::Obj).expect("obj export");
    let text = String::from_utf8(bytes).expect("valid utf8");
    let lines: Vec<&str> = text.lines().collect();

    assert_eq!(lines[0], "# FormaX OBJ export");
    assert!(!text.contains("-0.000000"), "must normalize -0.0");

    let objects: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|l| l.starts_with("o "))
        .collect();
    assert_eq!(objects, vec!["o hero_box", "o pillar_cyl", "o orb_sphere"]);

    let v_count = lines.iter().filter(|l| l.starts_with("v ")).count();
    let vn_count = lines.iter().filter(|l| l.starts_with("vn ")).count();
    let f_lines: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|l| l.starts_with("f "))
        .collect();

    assert_eq!(v_count, expected_verts);
    assert_eq!(vn_count, expected_verts);
    assert_eq!(f_lines.len(), expected_tris);

    let mut max_idx = 0usize;
    let mut min_idx = usize::MAX;
    for f in &f_lines {
        let parts: Vec<&str> = f.split_whitespace().collect();
        assert_eq!(parts.len(), 4);
        for tok in &parts[1..] {
            let (vi, ni) = tok.split_once("//").expect("v//vn format");
            assert_eq!(vi, ni);
            let idx: usize = vi.parse().expect("1-based int");
            min_idx = min_idx.min(idx);
            max_idx = max_idx.max(idx);
        }
    }
    assert_eq!(min_idx, 1);
    assert_eq!(max_idx, expected_verts);
}

#[test]
fn binary_stl_size_header_and_triangle_count() {
    let scene = sample_scene();
    let expected_tris: usize = scene.iter().map(|m| m.mesh.indices.len() / 3).sum();

    let bytes = export_to_bytes(&scene, ExportFormat::Stl).expect("stl export");
    assert_eq!(bytes.len(), 84 + 50 * expected_tris);
    assert!(bytes.starts_with(b"FormaX Binary STL v0.1.0"));
    assert!(bytes[24..80].iter().all(|&b| b == 0));

    let decoded_tris = u32::from_le_bytes([bytes[80], bytes[81], bytes[82], bytes[83]]) as usize;
    assert_eq!(decoded_tris, expected_tris);
}

#[test]
fn ascii_ply_header_matches_emitted_elements() {
    let scene = sample_scene();
    let expected_verts: usize = scene.iter().map(|m| m.mesh.positions.len()).sum();
    let expected_tris: usize = scene.iter().map(|m| m.mesh.indices.len() / 3).sum();

    let bytes = export_to_bytes(&scene, ExportFormat::Ply).expect("ply export");
    let text = String::from_utf8(bytes).expect("valid utf8");
    assert!(!text.contains("-0.000000"), "must normalize -0.0");

    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "ply");
    assert_eq!(lines[1], "format ascii 1.0");
    assert_eq!(lines[2], "comment FormaX PLY export");
    assert_eq!(lines[3], format!("element vertex {expected_verts}"));
    assert_eq!(lines[10], format!("element face {expected_tris}"));
    assert_eq!(lines[12], "end_header");

    let body = &lines[13..];
    assert_eq!(body.len(), expected_verts + expected_tris);

    for vline in &body[..expected_verts] {
        assert_eq!(vline.split_whitespace().count(), 6);
    }
    for fline in &body[expected_verts..] {
        let parts: Vec<&str> = fline.split_whitespace().collect();
        assert_eq!(parts.len(), 4);
        assert_eq!(parts[0], "3");
        for tok in &parts[1..] {
            let idx: usize = tok.parse().expect("0-based int");
            assert!(idx < expected_verts);
        }
    }
}

#[test]
fn byte_determinism_across_repeated_calls() {
    let scene = sample_scene();
    for fmt in [ExportFormat::Obj, ExportFormat::Stl, ExportFormat::Ply] {
        let a = export_to_bytes(&scene, fmt).expect("first export");
        let b = export_to_bytes(&scene, fmt).expect("second export");
        assert_eq!(a, b);
    }
}

#[test]
fn empty_scene_exports_cleanly_for_all_formats() {
    let obj = export_to_bytes(&[], ExportFormat::Obj).expect("empty obj");
    assert_eq!(
        String::from_utf8(obj).expect("utf8"),
        "# FormaX OBJ export\n"
    );

    let stl = export_to_bytes(&[], ExportFormat::Stl).expect("empty stl");
    assert_eq!(stl.len(), 84);
    assert!(stl.starts_with(b"FormaX Binary STL v0.1.0"));
    assert_eq!(u32::from_le_bytes([stl[80], stl[81], stl[82], stl[83]]), 0);

    let ply = export_to_bytes(&[], ExportFormat::Ply).expect("empty ply");
    let ply_text = String::from_utf8(ply).expect("utf8");
    assert!(ply_text.contains("element vertex 0\n"));
    assert!(ply_text.contains("element face 0\n"));
    assert!(ply_text.ends_with("end_header\n"));
}

#[test]
fn empty_normals_uses_unit_z_fallback() {
    let mesh = NamedMesh {
        handle: "tri".into(),
        mesh: MeshData {
            positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            normals: vec![],
            indices: vec![0, 1, 2],
        },
    };
    let obj =
        String::from_utf8(export_to_bytes(std::slice::from_ref(&mesh), ExportFormat::Obj).unwrap())
            .unwrap();
    assert!(obj.contains("vn 0.000000 0.000000 1.000000"));

    let ply = String::from_utf8(export_to_bytes(&[mesh], ExportFormat::Ply).unwrap()).unwrap();
    assert!(ply.contains("0.000000 0.000000 0.000000 0.000000 0.000000 1.000000"));
}

#[test]
fn export_to_file_creates_dirs_and_reports_stats() {
    let scene = sample_scene();
    let expected_verts: usize = scene.iter().map(|m| m.mesh.positions.len()).sum();
    let expected_tris: usize = scene.iter().map(|m| m.mesh.indices.len() / 3).sum();

    let dir = std::env::temp_dir().join(format!("formax_export_test_{}", std::process::id()));
    let path = dir.join("nested").join("scene.stl");

    let stats = export_to_file(&scene, ExportFormat::Stl, &path).expect("export_to_file");
    let disk_bytes = std::fs::read(&path).expect("read written stl");
    let mem_bytes = export_to_bytes(&scene, ExportFormat::Stl).expect("mem stl");

    assert_eq!(disk_bytes, mem_bytes);
    assert_eq!(stats.format, "stl");
    assert_eq!(stats.bytes_written, disk_bytes.len());
    assert_eq!(stats.object_count, 3);
    assert_eq!(stats.vertex_count, expected_verts);
    assert_eq!(stats.triangle_count, expected_tris);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn validation_rejects_invalid_meshes() {
    let oob = NamedMesh {
        handle: "oob".into(),
        mesh: MeshData {
            positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0]],
            normals: vec![],
            indices: vec![0, 1, 2],
        },
    };
    let bad_tri = NamedMesh {
        handle: "bad_tri".into(),
        mesh: MeshData {
            positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            normals: vec![],
            indices: vec![0, 1],
        },
    };
    let nan_vert = NamedMesh {
        handle: "nan_vert".into(),
        mesh: MeshData {
            positions: vec![[f32::NAN, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            normals: vec![],
            indices: vec![0, 1, 2],
        },
    };
    let bad_normals = NamedMesh {
        handle: "bad_normals".into(),
        mesh: MeshData {
            positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            normals: vec![[0.0, 0.0, 1.0]],
            indices: vec![0, 1, 2],
        },
    };

    for bad in [oob, bad_tri, nan_vert, bad_normals] {
        for fmt in [ExportFormat::Obj, ExportFormat::Stl, ExportFormat::Ply] {
            let err = export_to_bytes(std::slice::from_ref(&bad), fmt)
                .expect_err("must reject invalid mesh");
            assert!(matches!(err, ExportError::InvalidMesh(_)));
        }
    }
}
