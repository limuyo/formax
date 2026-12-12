use crate::{clean_f32, ExportError, NamedMesh};

const STL_HEADER_PREFIX: &[u8] = b"FormaX Binary STL v0.1.0";

pub(crate) fn encode_stl(meshes: &[NamedMesh]) -> Result<Vec<u8>, ExportError> {
    let total_tris: usize = meshes.iter().map(|m| m.mesh.indices.len() / 3).sum();
    let tri_count_u32 = u32::try_from(total_tris).map_err(|_| {
        ExportError::InvalidMesh(format!("triangle count {total_tris} exceeds u32::MAX"))
    })?;

    let mut out = Vec::with_capacity(84 + 50 * total_tris);

    let mut header = [0u8; 80];
    header[..STL_HEADER_PREFIX.len()].copy_from_slice(STL_HEADER_PREFIX);
    out.extend_from_slice(&header);
    out.extend_from_slice(&tri_count_u32.to_le_bytes());

    for named in meshes {
        let positions = &named.mesh.positions;
        for tri in named.mesh.indices.as_chunks::<3>().0 {
            let v0 = positions.get(tri[0] as usize).copied().ok_or_else(|| {
                ExportError::InvalidMesh(format!("mesh '{}' index out of bounds", named.handle))
            })?;
            let v1 = positions.get(tri[1] as usize).copied().ok_or_else(|| {
                ExportError::InvalidMesh(format!("mesh '{}' index out of bounds", named.handle))
            })?;
            let v2 = positions.get(tri[2] as usize).copied().ok_or_else(|| {
                ExportError::InvalidMesh(format!("mesh '{}' index out of bounds", named.handle))
            })?;

            let normal = facet_normal(v0, v1, v2);
            write_vec3(&mut out, normal);
            write_vec3(&mut out, v0);
            write_vec3(&mut out, v1);
            write_vec3(&mut out, v2);
            out.extend_from_slice(&0u16.to_le_bytes());
        }
    }

    Ok(out)
}

fn write_vec3(out: &mut Vec<u8>, v: [f32; 3]) {
    for c in v {
        out.extend_from_slice(&clean_f32(c).to_le_bytes());
    }
}

fn facet_normal(v0: [f32; 3], v1: [f32; 3], v2: [f32; 3]) -> [f32; 3] {
    let e1 = [v1[0] - v0[0], v1[1] - v0[1], v1[2] - v0[2]];
    let e2 = [v2[0] - v0[0], v2[1] - v0[1], v2[2] - v0[2]];
    let cross = [
        e1[1] * e2[2] - e1[2] * e2[1],
        e1[2] * e2[0] - e1[0] * e2[2],
        e1[0] * e2[1] - e1[1] * e2[0],
    ];
    let len_sq = cross[0] * cross[0] + cross[1] * cross[1] + cross[2] * cross[2];
    if !len_sq.is_finite() || len_sq <= 1e-24 {
        [0.0, 0.0, 0.0]
    } else {
        let len = len_sq.sqrt();
        [
            clean_f32(cross[0] / len),
            clean_f32(cross[1] / len),
            clean_f32(cross[2] / len),
        ]
    }
}
