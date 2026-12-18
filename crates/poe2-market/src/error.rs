use thiserror::Error;

/// Errors returned by `poe2-market` economy and Trade2 clients.
#[derive(Debug, Error)]
pub enum MarketError {
    #[error("HTTP request failed: {0}")]
    Http(String),
    #[error("JSON parse error: {0}")]
    Json(String),
    #[error("HTTP status {status}: {body}")]
    Status { status: u16, body: String },
    #[error("rate limited by remote API; retry after {retry_after_secs}s")]
    RateLimited { retry_after_secs: u64 },
    #[error("invalid market input: {0}")]
    InvalidInput(String),
    #[error("response schema error: {0}")]
    Parse(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("rejected icon URL: {0}")]
    InvalidImageUrl(String),
    #[error("invalid image payload: {0}")]
    InvalidImage(String),
}

pub type Result<T> = std::result::Result<T, MarketError>;
