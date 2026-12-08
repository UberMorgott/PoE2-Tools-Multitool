use std::fmt;
use std::path::PathBuf;

/// Unified error type for `poe2-data`.
#[derive(Debug)]
pub enum DataError {
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    BundleFormat(String),
    Decompress {
        chunk_index: usize,
        message: String,
    },
    VirtualFileNotFound(String),
    Dat64Format {
        table: String,
        message: String,
    },
    DdsDecode {
        path: String,
        message: String,
    },
    PngEncode {
        path: String,
        message: String,
    },
    Sqlite(rusqlite::Error),
    Json(serde_json::Error),
    Validation(String),
}

impl fmt::Display for DataError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => write!(f, "I/O error at {}: {source}", path.display()),
            Self::BundleFormat(msg) => write!(f, "invalid Bundles2 container or index: {msg}"),
            Self::Decompress {
                chunk_index,
                message,
            } => write!(
                f,
                "Oodle decompression failed for chunk {chunk_index}: {message}"
            ),
            Self::VirtualFileNotFound(path) => {
                write!(f, "requested virtual file not found in index: {path}")
            }
            Self::Dat64Format { table, message } => {
                write!(f, "invalid .datc64 table `{table}`: {message}")
            }
            Self::DdsDecode { path, message } => {
                write!(f, "DDS decode failed for `{path}`: {message}")
            }
            Self::PngEncode { path, message } => {
                write!(f, "PNG encode failed for `{path}`: {message}")
            }
            Self::Sqlite(err) => write!(f, "SQLite error: {err}"),
            Self::Json(err) => write!(f, "JSON serialization error: {err}"),
            Self::Validation(msg) => write!(f, "invalid catalog or weight data: {msg}"),
        }
    }
}

impl std::error::Error for DataError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::Sqlite(err) => Some(err),
            Self::Json(err) => Some(err),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for DataError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Sqlite(err)
    }
}

impl From<serde_json::Error> for DataError {
    fn from(err: serde_json::Error) -> Self {
        Self::Json(err)
    }
}

pub type Result<T> = std::result::Result<T, DataError>;

impl DataError {
    pub(crate) fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }
}
