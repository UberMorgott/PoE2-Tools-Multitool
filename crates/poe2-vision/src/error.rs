use std::path::PathBuf;

use thiserror::Error;

/// Errors returned by `poe2-vision` capture, icon matching, and OCR routines.
#[derive(Debug, Error)]
pub enum VisionError {
    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("PNG decode error: {0}")]
    PngDecode(String),
    #[error("PNG encode error: {0}")]
    PngEncode(String),
    #[error("invalid image buffer: {0}")]
    InvalidImage(String),
    #[error("target window `{0}` was not found")]
    WindowNotFound(String),
    #[error("target window is minimized and cannot be captured")]
    WindowMinimized,
    #[error("captured frame was empty or completely blank")]
    EmptyFrame,
    #[error("passive window capture failed: {0}")]
    CaptureFailed(String),
    #[error("passive window capture is only supported on Windows")]
    UnsupportedPlatform,
}

pub type Result<T> = std::result::Result<T, VisionError>;
