mod obj;
mod ply;
mod stl;

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use formax_prim::MeshData;

pub(crate) const FALLBACK_NORMAL: [f32; 3] = [0.0, 0.0, 1.0];

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Obj,
    Stl,
    Ply,
}

impl ExportFormat {
    pub fn parse(s: &str) -> Option<Self> {
        let trimmed = s.trim();
        if trimmed.eq_ignore_ascii_case("obj") {
            Some(Self::Obj)
        } else if trimmed.eq_ignore_ascii_case("stl") {
            Some(Self::Stl)
        } else if trimmed.eq_ignore_ascii_case("ply") {
            Some(Self::Ply)
        } else {
            None
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Obj => "obj",
            Self::Stl => "stl",
            Self::Ply => "ply",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportError {
    InvalidMesh(String),
    Io(String),
}

impl fmt::Display for ExportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidMesh(msg) => write!(f, "invalid mesh: {msg}"),
            Self::Io(msg) => write!(f, "io error: {msg}"),
        }
    }
}

impl std::error::Error for ExportError {}

#[derive(Debug, Clone)]
pub struct NamedMesh {
    pub handle: String,
    pub mesh: MeshData,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportStats {
    pub format: &'static str,
    pub bytes_written: usize,
    pub object_count: usize,
    pub vertex_count: usize,
    pub triangle_count: usize,
}

pub fn export_to_bytes(meshes: &[NamedMesh], format: ExportFormat) -> Result<Vec<u8>, ExportError> {
    validate_meshes(meshes)?;
    match format {
        ExportFormat::Obj => Ok(obj::encode_obj(meshes)),
        ExportFormat::Stl => stl::encode_stl(meshes),
        ExportFormat::Ply => Ok(ply::encode_ply(meshes)),
    }
}

pub fn export_to_file(
    meshes: &[NamedMesh],
    format: ExportFormat,
    path: &Path,
) -> Result<ExportStats, ExportError> {
    let bytes = export_to_bytes(meshes, format)?;

    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| ExportError::Io(e.to_string()))?;
        }
    }

    let tmp_path = temp_path_for(path);
    if let Err(e) = std::fs::write(&tmp_path, &bytes) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(ExportError::Io(e.to_string()));
    }
    if let Err(e) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(ExportError::Io(e.to_string()));
    }

    let vertex_count = meshes.iter().map(|m| m.mesh.positions.len()).sum();
    let triangle_count = meshes.iter().map(|m| m.mesh.indices.len() / 3).sum();

    Ok(ExportStats {
        format: format.as_str(),
        bytes_written: bytes.len(),
        object_count: meshes.len(),
        vertex_count,
        triangle_count,
    })
}

fn temp_path_for(path: &Path) -> PathBuf {
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let stem = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("export");
    let tmp_name = format!(".{stem}.formax.{pid}.{seq}.tmp");
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(tmp_name),
        _ => PathBuf::from(tmp_name),
    }
}

fn validate_meshes(meshes: &[NamedMesh]) -> Result<(), ExportError> {
    for named in meshes {
        validate_mesh(&named.handle, &named.mesh)?;
    }
    Ok(())
}

fn validate_mesh(handle: &str, mesh: &MeshData) -> Result<(), ExportError> {
    if !mesh.indices.len().is_multiple_of(3) {
        return Err(ExportError::InvalidMesh(format!(
            "mesh '{handle}' index count {} is not a multiple of 3",
            mesh.indices.len()
        )));
    }
    if !mesh.normals.is_empty() && mesh.normals.len() != mesh.positions.len() {
        return Err(ExportError::InvalidMesh(format!(
            "mesh '{handle}' normal count {} does not match position count {}",
            mesh.normals.len(),
            mesh.positions.len()
        )));
    }
    for (vi, p) in mesh.positions.iter().enumerate() {
        if !p.iter().all(|c| c.is_finite()) {
            return Err(ExportError::InvalidMesh(format!(
                "mesh '{handle}' has non-finite position at vertex {vi}"
            )));
        }
    }
    for (ni, n) in mesh.normals.iter().enumerate() {
        if !n.iter().all(|c| c.is_finite()) {
            return Err(ExportError::InvalidMesh(format!(
                "mesh '{handle}' has non-finite normal at vertex {ni}"
            )));
        }
    }
    let pos_len = mesh.positions.len();
    for (ii, &idx) in mesh.indices.iter().enumerate() {
        if (idx as usize) >= pos_len {
            return Err(ExportError::InvalidMesh(format!(
                "mesh '{handle}' index {idx} at offset {ii} out of bounds for {pos_len} vertices"
            )));
        }
    }
    Ok(())
}

pub(crate) fn normal_at(mesh: &MeshData, idx: usize) -> [f32; 3] {
    mesh.normals.get(idx).copied().unwrap_or(FALLBACK_NORMAL)
}

pub(crate) fn clean_f32(v: f32) -> f32 {
    if v == 0.0 {
        0.0
    } else {
        v
    }
}

pub(crate) fn clean_ascii_f32(v: f32) -> f32 {
    if v == 0.0 || v.abs() <= 5e-7 {
        0.0
    } else {
        v
    }
}
