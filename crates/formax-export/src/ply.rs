use std::fmt::Write;

use crate::{clean_ascii_f32, normal_at, NamedMesh};

pub(crate) fn encode_ply(meshes: &[NamedMesh]) -> Vec<u8> {
    let total_verts: usize = meshes.iter().map(|m| m.mesh.positions.len()).sum();
    let total_faces: usize = meshes.iter().map(|m| m.mesh.indices.len() / 3).sum();

    let mut out = String::with_capacity(256 + total_verts * 64 + total_faces * 24);
    let _ = writeln!(out, "ply");
    let _ = writeln!(out, "format ascii 1.0");
    let _ = writeln!(out, "comment FormaX PLY export");
    let _ = writeln!(out, "element vertex {total_verts}");
    let _ = writeln!(out, "property float x");
    let _ = writeln!(out, "property float y");
    let _ = writeln!(out, "property float z");
    let _ = writeln!(out, "property float nx");
    let _ = writeln!(out, "property float ny");
    let _ = writeln!(out, "property float nz");
    let _ = writeln!(out, "element face {total_faces}");
    let _ = writeln!(out, "property list uchar int vertex_indices");
    let _ = writeln!(out, "end_header");

    for named in meshes {
        for (i, p) in named.mesh.positions.iter().enumerate() {
            let n = normal_at(&named.mesh, i);
            let x = clean_ascii_f32(p[0]);
            let y = clean_ascii_f32(p[1]);
            let z = clean_ascii_f32(p[2]);
            let nx = clean_ascii_f32(n[0]);
            let ny = clean_ascii_f32(n[1]);
            let nz = clean_ascii_f32(n[2]);
            let _ = writeln!(out, "{x:.6} {y:.6} {z:.6} {nx:.6} {ny:.6} {nz:.6}");
        }
    }

    let mut vertex_offset: usize = 0;
    for named in meshes {
        for tri in named.mesh.indices.as_chunks::<3>().0 {
            let i0 = vertex_offset + tri[0] as usize;
            let i1 = vertex_offset + tri[1] as usize;
            let i2 = vertex_offset + tri[2] as usize;
            let _ = writeln!(out, "3 {i0} {i1} {i2}");
        }
        vertex_offset += named.mesh.positions.len();
    }

    out.into_bytes()
}
