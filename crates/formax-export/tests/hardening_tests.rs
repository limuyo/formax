use formax_export::{export_to_bytes, export_to_file, ExportError, ExportFormat, NamedMesh};
use formax_prim::{eval_pipe, MeshData};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

static DIR_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(tag: &str) -> Self {
        let seq = DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "formax_export_harden_{tag}_{}_{}",
            std::process::id(),
            seq
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn single_triangle_mesh(positions: [[f32; 3]; 3], normals: Vec<[f32; 3]>) -> NamedMesh {
    NamedMesh {
        handle: "tri".into(),
        mesh: MeshData {
            positions: positions.to_vec(),
            normals,
            indices: vec![0, 1, 2],
        },
    }
}

fn make_grid_mesh(nx: usize, ny: usize) -> MeshData {
    let mut positions = Vec::with_capacity((nx + 1) * (ny + 1));
    let mut normals = Vec::with_capacity((nx + 1) * (ny + 1));
    let mut indices = Vec::with_capacity(nx * ny * 6);

    for j in 0..=ny {
        for i in 0..=nx {
            positions.push([i as f32 * 0.1, j as f32 * 0.1, ((i ^ j) & 1) as f32 * 0.01]);
            normals.push([0.0, 0.0, 1.0]);
        }
    }
    let stride = nx + 1;
    for j in 0..ny {
        for i in 0..nx {
            let a = (j * stride + i) as u32;
            let b = a + 1;
            let c = ((j + 1) * stride + i) as u32;
            let d = c + 1;
            indices.extend_from_slice(&[a, b, d, a, d, c]);
        }
    }
    MeshData {
        positions,
        normals,
        indices,
    }
}

#[test]
fn boundary_and_malformed_mesh_validation_matrix() {
    let malformed_cases: Vec<(&str, NamedMesh)> = vec![
        (
            "nan_pos_x",
            single_triangle_mesh(
                [[f32::NAN, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                vec![],
            ),
        ),
        (
            "pos_inf_pos_y",
            single_triangle_mesh(
                [[0.0, f32::INFINITY, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                vec![],
            ),
        ),
        (
            "neg_inf_pos_z",
            single_triangle_mesh(
                [
                    [0.0, 0.0, f32::NEG_INFINITY],
                    [1.0, 0.0, 0.0],
                    [0.0, 1.0, 0.0],
                ],
                vec![],
            ),
        ),
        (
            "nan_normal",
            single_triangle_mesh(
                [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                vec![[0.0, 0.0, f32::NAN], [0.0, 0.0, 1.0], [0.0, 0.0, 1.0]],
            ),
        ),
        (
            "inf_normal",
            single_triangle_mesh(
                [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                vec![[f32::INFINITY, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, 0.0, 1.0]],
            ),
        ),
        (
            "oob_index_exact_len",
            NamedMesh {
                handle: "oob_len".into(),
                mesh: MeshData {
                    positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                    normals: vec![],
                    indices: vec![0, 1, 3],
                },
            },
        ),
        (
            "oob_index_u32_max",
            NamedMesh {
                handle: "oob_max".into(),
                mesh: MeshData {
                    positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                    normals: vec![],
                    indices: vec![0, 1, u32::MAX],
                },
            },
        ),
        (
            "indices_with_empty_positions",
            NamedMesh {
                handle: "no_verts".into(),
                mesh: MeshData {
                    positions: vec![],
                    normals: vec![],
                    indices: vec![0, 0, 0],
                },
            },
        ),
        (
            "non_multiple_of_3_len_1",
            NamedMesh {
                handle: "mod1".into(),
                mesh: MeshData {
                    positions: vec![[0.0, 0.0, 0.0]],
                    normals: vec![],
                    indices: vec![0],
                },
            },
        ),
        (
            "non_multiple_of_3_len_4",
            NamedMesh {
                handle: "mod4".into(),
                mesh: MeshData {
                    positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                    normals: vec![],
                    indices: vec![0, 1, 2, 0],
                },
            },
        ),
        (
            "too_many_normals",
            NamedMesh {
                handle: "extra_n".into(),
                mesh: MeshData {
                    positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                    normals: vec![[0.0, 0.0, 1.0]; 4],
                    indices: vec![0, 1, 2],
                },
            },
        ),
    ];

    for (label, bad) in &malformed_cases {
        for fmt in [ExportFormat::Obj, ExportFormat::Stl, ExportFormat::Ply] {
            let err = export_to_bytes(std::slice::from_ref(bad), fmt)
                .expect_err(&format!("case '{label}' must fail for {}", fmt.as_str()));
            assert!(
                matches!(err, ExportError::InvalidMesh(_)),
                "case '{label}' expected InvalidMesh, got {err:?}"
            );
        }
    }
}

#[test]
fn empty_and_degenerate_zero_area_meshes_export_safely() {
    // 1. Named empty mesh mixed with a valid mesh preserves offsets.
    let empty_named = NamedMesh {
        handle: "   ".into(),
        mesh: MeshData::default(),
    };
    let valid_named =
        single_triangle_mesh([[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]], vec![]);
    let mixed = vec![empty_named, valid_named];

    let obj = String::from_utf8(export_to_bytes(&mixed, ExportFormat::Obj).unwrap()).unwrap();
    assert!(obj.contains("o ___\n"));
    assert!(obj.contains("f 1//1 2//2 3//3\n"));

    let stl = export_to_bytes(&mixed, ExportFormat::Stl).unwrap();
    assert_eq!(stl.len(), 84 + 50);

    let ply = String::from_utf8(export_to_bytes(&mixed, ExportFormat::Ply).unwrap()).unwrap();
    assert!(ply.contains("element vertex 3\n"));
    assert!(ply.contains("element face 1\n"));
    assert!(ply.contains("3 0 1 2\n"));

    // 2. Empty handle string falls back to "object" in OBJ.
    let unnamed = NamedMesh {
        handle: String::new(),
        mesh: MeshData::default(),
    };
    let unnamed_obj =
        String::from_utf8(export_to_bytes(&[unnamed], ExportFormat::Obj).unwrap()).unwrap();
    assert!(unnamed_obj.contains("o object\n"));

    // 3. Degenerate zero-area triangles (collinear + coincident) produce zero normal in STL (no NaN).
    let degenerate = NamedMesh {
        handle: "degen".into(),
        mesh: MeshData {
            positions: vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [2.0, 0.0, 0.0],
                [5.0, 5.0, 5.0],
            ],
            normals: vec![],
            indices: vec![0, 1, 2, 3, 3, 3],
        },
    };
    let degen_stl = export_to_bytes(&[degenerate], ExportFormat::Stl).unwrap();
    assert_eq!(degen_stl.len(), 84 + 50 * 2);
    for tri_idx in 0..2 {
        let base = 84 + tri_idx * 50;
        for c in 0..3 {
            let off = base + c * 4;
            let val = f32::from_le_bytes(degen_stl[off..off + 4].try_into().unwrap());
            assert!(val.is_finite(), "STL normal must be finite");
            assert_eq!(val.to_bits(), 0.0_f32.to_bits());
        }
    }
}

#[test]
fn negative_zero_normalization_across_obj_stl_and_ply() {
    let neg_zero_mesh = NamedMesh {
        handle: "neg_zero".into(),
        mesh: MeshData {
            positions: vec![
                [-0.0_f32, -1e-7_f32, -0.0_f32],
                [1.0_f32, -0.0_f32, -4e-7_f32],
                [-0.0_f32, 1.0_f32, -0.0_f32],
            ],
            normals: vec![
                [-0.0_f32, -0.0_f32, 1.0_f32],
                [-2e-7_f32, -0.0_f32, 1.0_f32],
                [-0.0_f32, -3e-7_f32, 1.0_f32],
            ],
            indices: vec![0, 1, 2],
        },
    };

    // OBJ: zero "-0.000000"
    let obj_txt = String::from_utf8(
        export_to_bytes(std::slice::from_ref(&neg_zero_mesh), ExportFormat::Obj).unwrap(),
    )
    .unwrap();
    assert!(
        !obj_txt.contains("-0.000000"),
        "OBJ leaked negative zero:\n{obj_txt}"
    );

    // PLY: zero "-0.000000"
    let ply_txt = String::from_utf8(
        export_to_bytes(std::slice::from_ref(&neg_zero_mesh), ExportFormat::Ply).unwrap(),
    )
    .unwrap();
    assert!(
        !ply_txt.contains("-0.000000"),
        "PLY leaked negative zero:\n{ply_txt}"
    );

    // Binary STL: zero IEEE-754 negative-zero bit patterns (0x8000_0000) in normals or vertices.
    let exact_neg_zero = NamedMesh {
        handle: "stl_neg_zero".into(),
        mesh: MeshData {
            positions: vec![
                [-0.0_f32, -0.0_f32, -0.0_f32],
                [1.0_f32, -0.0_f32, -0.0_f32],
                [-0.0_f32, 1.0_f32, -0.0_f32],
            ],
            normals: vec![],
            indices: vec![0, 1, 2],
        },
    };
    let stl_bytes = export_to_bytes(&[exact_neg_zero], ExportFormat::Stl).unwrap();
    assert_eq!(stl_bytes.len(), 84 + 50);
    for f_idx in 0..12 {
        let off = 84 + f_idx * 4;
        let bits = u32::from_le_bytes(stl_bytes[off..off + 4].try_into().unwrap());
        assert_ne!(
            bits, 0x8000_0000,
            "STL float #{f_idx} emitted negative zero bit pattern"
        );
    }
}

#[test]
fn byte_for_byte_determinism_across_repeated_exports_and_formats() {
    let scene = vec![
        NamedMesh {
            handle: "alpha".into(),
            mesh: eval_pipe("box(1.5, 0.8, 2.2) | bevel(0.05) | rotate(15, 30, 45)").unwrap(),
        },
        NamedMesh {
            handle: "beta".into(),
            mesh: eval_pipe("cyl(r=0.45, h=1.8, seg=24) | translate(-1.5, 0.5, 0.9)").unwrap(),
        },
        NamedMesh {
            handle: "gamma".into(),
            mesh: eval_pipe("sphere(r=0.7, seg=20) | scale(1.2, 0.8, 1.0)").unwrap(),
        },
    ];

    let guard = TempDirGuard::new("determinism");
    for fmt in [ExportFormat::Obj, ExportFormat::Stl, ExportFormat::Ply] {
        let baseline = export_to_bytes(&scene, fmt).unwrap();
        for run in 0..5 {
            let bytes = export_to_bytes(&scene, fmt).unwrap();
            assert_eq!(
                bytes,
                baseline,
                "in-memory determinism failed for {} run {run}",
                fmt.as_str()
            );

            let path = guard.path().join(format!("run_{run}.{}", fmt.as_str()));
            let stats = export_to_file(&scene, fmt, &path).unwrap();
            let disk = fs::read(&path).unwrap();
            assert_eq!(disk, baseline);
            assert_eq!(stats.bytes_written, baseline.len());
        }
    }
}

#[test]
fn large_mesh_export_speed_and_structural_validity() {
    // 80 x 80 quad grid => 6,561 vertices, 12,800 triangles.
    let grid = make_grid_mesh(80, 80);
    let expected_verts = grid.positions.len();
    let expected_tris = grid.indices.len() / 3;
    assert_eq!(expected_verts, 6561);
    assert_eq!(expected_tris, 12800);

    let scene = vec![NamedMesh {
        handle: "terrain_grid".into(),
        mesh: grid,
    }];

    let t0 = Instant::now();
    let stl = export_to_bytes(&scene, ExportFormat::Stl).unwrap();
    let obj = export_to_bytes(&scene, ExportFormat::Obj).unwrap();
    let ply = export_to_bytes(&scene, ExportFormat::Ply).unwrap();
    let elapsed = t0.elapsed();

    assert!(
        elapsed.as_secs_f64() < 5.0,
        "large mesh export took too long: {elapsed:?}"
    );

    // Binary STL exact size: 84 + 50 * tris
    assert_eq!(stl.len(), 84 + 50 * expected_tris);
    let decoded_tris = u32::from_le_bytes(stl[80..84].try_into().unwrap()) as usize;
    assert_eq!(decoded_tris, expected_tris);
    // Spot-check first and last triangle attribute byte counts == 0 and finite floats.
    for tri_idx in [0, expected_tris / 2, expected_tris - 1] {
        let base = 84 + tri_idx * 50;
        for f_idx in 0..12 {
            let off = base + f_idx * 4;
            let val = f32::from_le_bytes(stl[off..off + 4].try_into().unwrap());
            assert!(val.is_finite());
        }
        let attr = u16::from_le_bytes(stl[base + 48..base + 50].try_into().unwrap());
        assert_eq!(attr, 0);
    }

    // OBJ counts
    let obj_txt = String::from_utf8(obj).unwrap();
    assert_eq!(
        obj_txt.lines().filter(|l| l.starts_with("v ")).count(),
        expected_verts
    );
    assert_eq!(
        obj_txt.lines().filter(|l| l.starts_with("vn ")).count(),
        expected_verts
    );
    assert_eq!(
        obj_txt.lines().filter(|l| l.starts_with("f ")).count(),
        expected_tris
    );

    // PLY counts
    let ply_txt = String::from_utf8(ply).unwrap();
    assert!(ply_txt.contains(&format!("element vertex {expected_verts}\n")));
    assert!(ply_txt.contains(&format!("element face {expected_tris}\n")));
    let header_end = ply_txt
        .lines()
        .position(|l| l == "end_header")
        .expect("end_header");
    let body_lines = ply_txt.lines().count() - (header_end + 1);
    assert_eq!(body_lines, expected_verts + expected_tris);
}

#[test]
fn atomic_file_write_leaves_zero_temp_files_on_success_overwrite_and_error() {
    let guard = TempDirGuard::new("atomic");
    let scene = vec![NamedMesh {
        handle: "box1".into(),
        mesh: eval_pipe("box(1,1,1)").unwrap(),
    }];

    // 1. Fresh writes + overwrites leave only final target files.
    let mut expected_files = Vec::new();
    for fmt in [ExportFormat::Obj, ExportFormat::Stl, ExportFormat::Ply] {
        let fname = format!("asset.{}", fmt.as_str());
        let target = guard.path().join(&fname);
        export_to_file(&scene, fmt, &target).unwrap();
        // Overwrite the exact same file atomically.
        export_to_file(&scene, fmt, &target).unwrap();
        expected_files.push(fname);
    }

    let mut entries: Vec<String> = fs::read_dir(guard.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    entries.sort();
    expected_files.sort();
    assert_eq!(
        entries, expected_files,
        "unexpected leftover files in target dir: {entries:?}"
    );

    // 2. Invalid mesh write fails before touching filesystem -> zero temp or target files created.
    let err_dir = TempDirGuard::new("atomic_invalid");
    let bad = NamedMesh {
        handle: "bad".into(),
        mesh: MeshData {
            positions: vec![[f32::NAN, 0.0, 0.0]],
            normals: vec![],
            indices: vec![],
        },
    };
    let bad_target = err_dir.path().join("should_not_exist.stl");
    let err = export_to_file(&[bad], ExportFormat::Stl, &bad_target).unwrap_err();
    assert!(matches!(err, ExportError::InvalidMesh(_)));
    assert_eq!(fs::read_dir(err_dir.path()).unwrap().count(), 0);

    // 3. Rename failure (target path is an existing directory) cleans up its own temp file.
    let io_dir = TempDirGuard::new("atomic_io_err");
    let target_is_dir = io_dir.path().join("occupied.obj");
    fs::create_dir(&target_is_dir).unwrap();
    let io_err = export_to_file(&scene, ExportFormat::Obj, &target_is_dir).unwrap_err();
    assert!(matches!(io_err, ExportError::Io(_)));
    let remaining: Vec<String> = fs::read_dir(io_dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        remaining,
        vec!["occupied.obj"],
        "temp file leaked after rename error: {remaining:?}"
    );
}

#[test]
fn export_format_parse_edge_cases() {
    assert_eq!(ExportFormat::parse("  obj  "), Some(ExportFormat::Obj));
    assert_eq!(ExportFormat::parse("\tStL\n"), Some(ExportFormat::Stl));
    assert_eq!(ExportFormat::parse(" pLy "), Some(ExportFormat::Ply));
    assert_eq!(ExportFormat::parse(""), None);
    assert_eq!(ExportFormat::parse("   "), None);
    assert_eq!(ExportFormat::parse("glb"), None);
    assert_eq!(ExportFormat::parse("blend"), None);
    assert_eq!(ExportFormat::parse("fbx"), None);
}
