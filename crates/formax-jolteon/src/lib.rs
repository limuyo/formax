pub mod compositor;
pub mod oracle;
pub mod regression;
pub mod worker;

use std::fmt;
use std::io;

pub use compositor::{
    encode_rgba_png, render_contact_6up, render_hero_crops, render_single, HeroCropsArtifact,
    RenderArtifact, SceneObjectBounds,
};
pub use oracle::{
    evaluate_oracle, FrameMetrics, InvariantValue, OracleReport, TIER2_UNSUPPORTED_FEATURES,
};
pub use regression::{
    compute_regression_metrics, AnchorResult, DEFAULT_PSNR_MIN_DB, DEFAULT_SKY_MAE_U8_MAX,
};
pub use worker::{
    staging_dir, CameraView, EvalBackend, EvalRequest, EvalResponse, FrameBuffer,
    ProcessEvalWorker, SoftwareEvalBackend,
};

#[derive(Debug)]
pub enum JolteonError {
    Io(io::Error),
    Json(serde_json::Error),
    PngEncode(png::EncodingError),
    PngDecode(png::DecodingError),
    InvalidInput(String),
    UnknownHandle(String),
    WorkerProtocol(String),
}

impl fmt::Display for JolteonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "io error: {e}"),
            Self::Json(e) => write!(f, "json error: {e}"),
            Self::PngEncode(e) => write!(f, "png encode error: {e}"),
            Self::PngDecode(e) => write!(f, "png decode error: {e}"),
            Self::InvalidInput(msg) => write!(f, "invalid input: {msg}"),
            Self::UnknownHandle(h) => write!(f, "unknown handle: {h}"),
            Self::WorkerProtocol(msg) => write!(f, "worker protocol error: {msg}"),
        }
    }
}

impl std::error::Error for JolteonError {}

impl From<io::Error> for JolteonError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<serde_json::Error> for JolteonError {
    fn from(e: serde_json::Error) -> Self {
        Self::Json(e)
    }
}

impl From<png::EncodingError> for JolteonError {
    fn from(e: png::EncodingError) -> Self {
        Self::PngEncode(e)
    }
}

impl From<png::DecodingError> for JolteonError {
    fn from(e: png::DecodingError) -> Self {
        Self::PngDecode(e)
    }
}
