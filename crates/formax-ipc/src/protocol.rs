use formax_ir::{G0Violation, LayerBOp};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IpcError {
    SpawnFailed(String),
    Io(String),
    Codec(String),
    Timeout { timeout_ms: u64 },
    ProtocolMismatch { expected_id: u64, got_id: u64 },
    WorkerError(String),
    Disconnected(String),
    StagingFailed(String),
}

impl fmt::Display for IpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SpawnFailed(m) => write!(f, "worker spawn failed: {m}"),
            Self::Io(m) => write!(f, "ipc io error: {m}"),
            Self::Codec(m) => write!(f, "ipc codec error: {m}"),
            Self::Timeout { timeout_ms } => write!(f, "worker timed out after {timeout_ms}ms"),
            Self::ProtocolMismatch {
                expected_id,
                got_id,
            } => write!(
                f,
                "response id mismatch: expected {expected_id}, got {got_id}"
            ),
            Self::WorkerError(m) => write!(f, "worker error: {m}"),
            Self::Disconnected(m) => write!(f, "worker disconnected: {m}"),
            Self::StagingFailed(m) => write!(f, "glb staging failed: {m}"),
        }
    }
}

impl std::error::Error for IpcError {}

impl IpcError {
    pub fn is_transport_failure(&self) -> bool {
        matches!(self, Self::Io(_) | Self::Disconnected(_))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkerRequest {
    pub id: u64,
    #[serde(flatten)]
    pub body: WorkerCommand,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[allow(clippy::large_enum_variant)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum WorkerCommand {
    Ping {
        nonce: u64,
    },
    ImportFrozenGlb {
        tx_id: String,
        handle: String,
        glb_b64: Option<String>,
        glb_path: Option<String>,
    },
    ApplyLayerB {
        tx_id: String,
        op: LayerBOp,
    },
    RunG0 {
        tx_id: String,
        handles: Vec<String>,
        material_count: usize,
    },
    Commit {
        tx_id: String,
    },
    Rollback {
        tx_id: String,
    },
    ExportBlend {
        output_path: String,
    },
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkerResponse {
    pub id: u64,
    pub ok: bool,
    #[serde(default)]
    pub elapsed_ms: u64,
    #[serde(default)]
    pub payload: serde_json::Value,
    #[serde(default)]
    pub error: Option<String>,
}

impl WorkerResponse {
    pub fn into_payload<T: DeserializeOwned>(self) -> Result<T, IpcError> {
        if !self.ok {
            return Err(IpcError::WorkerError(
                self.error.unwrap_or_else(|| "unknown worker error".into()),
            ));
        }
        serde_json::from_value(self.payload)
            .map_err(|e| IpcError::Codec(format!("invalid response payload: {e}")))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PingReply {
    pub nonce: u64,
    pub backend: String,
    #[serde(default)]
    pub blender_version: Option<String>,
    pub pid: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportGlbReply {
    pub handle: String,
    pub bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyLayerBReply {
    #[serde(default)]
    pub tier2_features: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunG0Reply {
    #[serde(default)]
    pub violations: Vec<G0Violation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TxReply {
    pub tx_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportBlendReply {
    pub output_path: String,
    pub bytes_written: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShutdownReply {
    pub bye: bool,
}
