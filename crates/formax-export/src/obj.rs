use std::fmt::Write;

use crate::{clean_ascii_f32, normal_at, NamedMesh};

pub(crate) fn encode_obj(meshes: &[NamedMesh]) -> Vec<u8> {
    let total_verts: usize = meshes.iter().map(|m| m.mesh.positions.len()).sum();
    let total_faces: usize = meshes.iter().map(|m| m.mesh.indices.len() / 3).sum();
    let mut out =
        String::with_capacity(24 + meshes.len() * 24 + total_verts * 68 + total_faces * 28);
    out.push_str("# FormaX OBJ export\n");
    let mut vertex_offset: usize = 0;

    for named in meshes {
        let handle = sanitize_handle(&named.handle);
        let _ = writeln!(out, "o {handle}");

        for p in &named.mesh.positions {
            let x = clean_ascii_f32(p[0]);
            let y = clean_ascii_f32(p[1]);
            let z = clean_ascii_f32(p[2]);
            let _ = writeln!(out, "v {x:.6} {y:.6} {z:.6}");
        }

        for i in 0..named.mesh.positions.len() {
            let n = normal_at(&named.mesh, i);
            let nx = clean_ascii_f32(n[0]);
            let ny = clean_ascii_f32(n[1]);
            let nz = clean_ascii_f32(n[2]);
            let _ = writeln!(out, "vn {nx:.6} {ny:.6} {nz:.6}");
        }

        for tri in named.mesh.indices.as_chunks::<3>().0 {
            let i0 = vertex_offset + tri[0] as usize + 1;
            let i1 = vertex_offset + tri[1] as usize + 1;
            let i2 = vertex_offset + tri[2] as usize + 1;
            let _ = writeln!(out, "f {i0}//{i0} {i1}//{i1} {i2}//{i2}");
        }

        vertex_offset += named.mesh.positions.len();
    }

    out.into_bytes()
}

fn sanitize_handle(handle: &str) -> String {
    let sanitized: String = handle
        .chars()
        .map(|c| if c.is_whitespace() { '_' } else { c })
        .collect();
    if sanitized.is_empty() {
        String::from("object")
    } else {
        sanitized
    }
}
