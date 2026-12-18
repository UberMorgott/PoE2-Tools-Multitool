//! Async safe disk-cached `PoE` CDN icon downloader with strict host allowlist, PNG/WebP
//! validation, atomic writes, rate-limit handling, and polite request spacing.

use std::collections::HashMap;
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use poe2_core::CatalogIconEntry;
use reqwest::Client;
use tokio::sync::Mutex;

use crate::error::{MarketError, Result};
use crate::live_feeds::{atomic_write_bytes, build_http_client, parse_retry_after_secs};

const ALLOWED_CDN_HOSTS: &[&str] = &["web.poecdn.com", "assets.poe.ninja"];
const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
const RIFF_MAGIC: &[u8; 4] = b"RIFF";
const WEBP_FOURCC: &[u8; 4] = b"WEBP";
const MAX_ICON_BYTES: usize = 2 * 1024 * 1024;
const DEFAULT_REQUEST_SPACING: Duration = Duration::from_millis(120);

/// Validated image container format for cached CDN icons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IconFormat {
    Png,
    Webp,
}

impl IconFormat {
    /// File extension corresponding to this validated image format.
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Webp => "webp",
        }
    }
}

/// Summary of a bounded batch icon sync operation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IconSyncReport {
    pub cached: Vec<(String, PathBuf)>,
    pub failed: Vec<(String, String)>,
    pub rate_limited_retry_after_secs: Option<u64>,
}

/// Safe disk-backed async cache for `web.poecdn.com` and `assets.poe.ninja` item art (PNG/WebP).
#[derive(Debug)]
pub struct IconCache {
    icons_dir: PathBuf,
    http: Client,
    min_request_spacing: Duration,
    last_fetch: Mutex<Option<Instant>>,
}

impl IconCache {
    /// Creates an [`IconCache`] storing icons under `cache_dir/icons/` with polite default
    /// request spacing.
    ///
    /// # Errors
    /// Returns [`MarketError::Http`] if HTTP client initialization fails.
    pub fn new(cache_dir: &Path) -> Result<Self> {
        Self::with_spacing(cache_dir, DEFAULT_REQUEST_SPACING)
    }

    /// Creates an [`IconCache`] with a custom minimum delay between uncached CDN fetches.
    ///
    /// # Errors
    /// Returns [`MarketError::Http`] if HTTP client initialization fails.
    pub fn with_spacing(cache_dir: &Path, min_request_spacing: Duration) -> Result<Self> {
        let http = build_http_client()?;
        Ok(Self {
            icons_dir: cache_dir.join("icons"),
            http,
            min_request_spacing,
            last_fetch: Mutex::new(None),
        })
    }

    /// Returns the deterministic local cache path for a validated [`CatalogIconEntry`].
    ///
    /// # Errors
    /// Returns [`MarketError::InvalidImageUrl`] if `entry.image_url` is not an allowed CDN URL.
    pub fn icon_path(&self, entry: &CatalogIconEntry) -> Result<PathBuf> {
        let clean_url = validate_cdn_image_url(&entry.image_url)?;
        let format = infer_format_from_url(clean_url);
        Ok(self.icon_path_for_format(entry, clean_url, format))
    }

    fn icon_path_for_format(
        &self,
        entry: &CatalogIconEntry,
        clean_url: &str,
        format: IconFormat,
    ) -> PathBuf {
        let hash = fnv1a_64(clean_url.as_bytes());
        let safe_prefix = sanitize_filename_prefix(&entry.canonical_id);
        let ext = format.extension();
        self.icons_dir
            .join(format!("{safe_prefix}_{hash:016x}.{ext}"))
    }

    fn find_valid_cached_icon(&self, entry: &CatalogIconEntry, clean_url: &str) -> Option<PathBuf> {
        let preferred_format = infer_format_from_url(clean_url);
        let alt_format = match preferred_format {
            IconFormat::Png => IconFormat::Webp,
            IconFormat::Webp => IconFormat::Png,
        };
        for format in [preferred_format, alt_format] {
            let candidate = self.icon_path_for_format(entry, clean_url, format);
            if candidate.is_file()
                && let Ok(existing) = fs::read(&candidate)
                && validate_icon_bytes(&existing).ok() == Some(format)
            {
                return Some(candidate);
            }
        }
        None
    }

    /// Loads all already-cached, format-validated PNG/WebP icon paths for `entries` purely from
    /// disk without performing any network requests (useful on startup or after an HTTP `429`
    /// stops an online sync partway through).
    #[must_use]
    pub fn load_cached_icons_offline(
        &self,
        entries: &[CatalogIconEntry],
    ) -> HashMap<String, PathBuf> {
        let mut cached = HashMap::new();
        for entry in entries {
            if cached.contains_key(&entry.canonical_id) {
                continue;
            }
            let Ok(clean_url) = validate_cdn_image_url(&entry.image_url) else {
                continue;
            };
            if let Some(path) = self.find_valid_cached_icon(entry, clean_url) {
                cached.insert(entry.canonical_id.clone(), path);
            }
        }
        cached
    }

    /// Ensures the icon for `entry` is cached on disk as a validated PNG or WebP, downloading it
    /// from an allowlisted CDN host only when missing or invalid.
    ///
    /// # Errors
    /// Returns [`MarketError`] on disallowed URL, HTTP failure/429, oversized/invalid image data,
    /// or disk I/O error.
    pub async fn ensure_icon(&self, entry: &CatalogIconEntry) -> Result<PathBuf> {
        let clean_url = validate_cdn_image_url(&entry.image_url)?;
        if let Some(candidate) = self.find_valid_cached_icon(entry, clean_url) {
            return Ok(candidate);
        }

        self.wait_for_rate_slot().await;

        let mut resp = self
            .http
            .get(clean_url)
            .send()
            .await
            .map_err(|e| MarketError::Http(e.to_string()))?;
        let status = resp.status().as_u16();
        if status == 429 {
            let retry_after_secs = parse_retry_after_secs(resp.headers());
            return Err(MarketError::RateLimited { retry_after_secs });
        }
        if !(200..300).contains(&status) {
            return Err(MarketError::Status {
                status,
                body: clean_url.to_owned(),
            });
        }

        let mut bytes = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| MarketError::Http(e.to_string()))?
        {
            if bytes.len().saturating_add(chunk.len()) > MAX_ICON_BYTES {
                return Err(MarketError::InvalidImage(
                    "icon exceeded maximum 2 MiB limit".to_owned(),
                ));
            }
            bytes.extend_from_slice(&chunk);
        }

        let detected_format = validate_icon_bytes(&bytes)?;
        let path = self.icon_path_for_format(entry, clean_url, detected_format);
        atomic_write_bytes(&path, &bytes)?;
        Ok(path)
    }

    /// Downloads up to `limit` uncached icons politely, skipping already-cached icons before
    /// counting against `limit` so repeated runs make forward progress, and stopping immediately
    /// on HTTP `429` rate-limit responses while recording per-item failures for non-rate-limit
    /// errors.
    pub async fn sync_top_icons(
        &self,
        entries: &[CatalogIconEntry],
        limit: usize,
    ) -> IconSyncReport {
        self.sync_top_icons_with(entries, limit, |entry| self.ensure_icon(entry))
            .await
    }

    pub(crate) async fn sync_top_icons_with<'a, F, Fut>(
        &self,
        entries: &'a [CatalogIconEntry],
        limit: usize,
        mut fetch: F,
    ) -> IconSyncReport
    where
        F: FnMut(&'a CatalogIconEntry) -> Fut,
        Fut: Future<Output = Result<PathBuf>>,
    {
        let mut report = IconSyncReport::default();
        let mut uncached_attempts = 0_usize;
        for entry in entries {
            if uncached_attempts >= limit {
                break;
            }
            if let Ok(clean_url) = validate_cdn_image_url(&entry.image_url)
                && let Some(path) = self.find_valid_cached_icon(entry, clean_url)
            {
                report.cached.push((entry.canonical_id.clone(), path));
                continue;
            }
            uncached_attempts += 1;
            match fetch(entry).await {
                Ok(path) => report.cached.push((entry.canonical_id.clone(), path)),
                Err(MarketError::RateLimited { retry_after_secs }) => {
                    report.rate_limited_retry_after_secs = Some(retry_after_secs);
                    report.failed.push((
                        entry.canonical_id.clone(),
                        MarketError::RateLimited { retry_after_secs }.to_string(),
                    ));
                    break;
                }
                Err(err) => report
                    .failed
                    .push((entry.canonical_id.clone(), err.to_string())),
            }
        }
        report
    }

    async fn wait_for_rate_slot(&self) {
        if self.min_request_spacing.is_zero() {
            return;
        }
        let mut guard = self.last_fetch.lock().await;
        if let Some(prev) = *guard
            && let Some(remaining) = self.min_request_spacing.checked_sub(prev.elapsed())
            && !remaining.is_zero()
        {
            tokio::time::sleep(remaining).await;
        }
        *guard = Some(Instant::now());
    }
}

#[cfg(test)]
pub(crate) async fn sync_entries_with_async<'a, F, Fut>(
    entries: &'a [CatalogIconEntry],
    limit: usize,
    mut fetch: F,
) -> IconSyncReport
where
    F: FnMut(&'a CatalogIconEntry) -> Fut,
    Fut: Future<Output = Result<PathBuf>>,
{
    let mut report = IconSyncReport::default();
    for entry in entries.iter().take(limit) {
        match fetch(entry).await {
            Ok(path) => report.cached.push((entry.canonical_id.clone(), path)),
            Err(MarketError::RateLimited { retry_after_secs }) => {
                report.rate_limited_retry_after_secs = Some(retry_after_secs);
                report.failed.push((
                    entry.canonical_id.clone(),
                    MarketError::RateLimited { retry_after_secs }.to_string(),
                ));
                break;
            }
            Err(err) => report
                .failed
                .push((entry.canonical_id.clone(), err.to_string())),
        }
    }
    report
}

/// Strictly validates that `url` is an HTTPS URL pointing exclusively to `web.poecdn.com` or
/// `assets.poe.ninja` with no credentials, custom port, control characters, or path traversal
/// segments.
///
/// # Errors
/// Returns [`MarketError::InvalidImageUrl`] if the URL violates any allowlist or safety rule.
pub fn validate_cdn_image_url(url: &str) -> Result<&str> {
    if url.is_empty() || url.bytes().any(|b| b <= 0x20 || b == 0x7F) {
        return Err(MarketError::InvalidImageUrl(
            "URL is empty or contains whitespace/control characters".to_owned(),
        ));
    }
    let Some(without_scheme) = url.strip_prefix("https://") else {
        return Err(MarketError::InvalidImageUrl(
            "URL must use https:// scheme".to_owned(),
        ));
    };
    let Some((authority, path)) = without_scheme.split_once('/') else {
        return Err(MarketError::InvalidImageUrl(
            "URL missing path after host".to_owned(),
        ));
    };
    if !ALLOWED_CDN_HOSTS
        .iter()
        .any(|host| authority.eq_ignore_ascii_case(host))
    {
        return Err(MarketError::InvalidImageUrl(format!(
            "host `{authority}` is not in CDN allowlist"
        )));
    }
    if path.is_empty()
        || path.contains('\\')
        || path
            .split(['/', '?', '#'])
            .any(|seg| seg == ".." || seg == ".")
    {
        return Err(MarketError::InvalidImageUrl(
            "URL path is empty or contains forbidden traversal segments".to_owned(),
        ));
    }
    Ok(url)
}

/// Validates that `bytes` are either a valid PNG or a valid WebP image, returning the detected
/// [`IconFormat`].
///
/// # Errors
/// Returns [`MarketError::InvalidImage`] if `bytes` is not a valid PNG or WebP image.
pub fn validate_icon_bytes(bytes: &[u8]) -> Result<IconFormat> {
    if bytes.starts_with(PNG_MAGIC) {
        validate_png_bytes(bytes).map(|()| IconFormat::Png)
    } else if bytes.starts_with(RIFF_MAGIC) {
        validate_webp_bytes(bytes).map(|()| IconFormat::Webp)
    } else {
        Err(MarketError::InvalidImage(
            "unsupported icon format (expected PNG or WebP)".to_owned(),
        ))
    }
}

/// Validates that `bytes` represent a structurally framed WebP container (`RIFF....WEBP` followed
/// by a valid `VP8 `, `VP8L`, or `VP8X` chunk header and bounded chunks).
///
/// # Errors
/// Returns [`MarketError::InvalidImage`] if the WebP container is truncated or malformed.
pub fn validate_webp_bytes(bytes: &[u8]) -> Result<()> {
    if bytes.len() < 20 || &bytes[0..4] != RIFF_MAGIC || &bytes[8..12] != WEBP_FOURCC {
        return Err(MarketError::InvalidImage(
            "missing RIFF/WEBP header".to_owned(),
        ));
    }
    let riff_size = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
    let Some(riff_end) = riff_size.checked_add(8) else {
        return Err(MarketError::InvalidImage(
            "WebP RIFF size overflow".to_owned(),
        ));
    };
    if riff_size < 12 || riff_end != bytes.len() {
        return Err(MarketError::InvalidImage(
            "WebP RIFF size does not match payload length".to_owned(),
        ));
    }

    let mut offset = 12_usize;
    while offset < riff_end {
        if offset + 8 > riff_end {
            return Err(MarketError::InvalidImage(
                "truncated WebP chunk header".to_owned(),
            ));
        }
        let chunk_type = &bytes[offset..offset + 4];
        let chunk_len = u32::from_le_bytes([
            bytes[offset + 4],
            bytes[offset + 5],
            bytes[offset + 6],
            bytes[offset + 7],
        ]) as usize;

        if offset == 12 {
            match chunk_type {
                b"VP8X" if chunk_len == 10 => {}
                b"VP8 " | b"VP8L" if chunk_len > 0 => {}
                _ => {
                    return Err(MarketError::InvalidImage(
                        "missing or invalid WebP VP8/VP8L/VP8X primary chunk".to_owned(),
                    ));
                }
            }
        }

        let Some(data_end) = offset.checked_add(8).and_then(|v| v.checked_add(chunk_len)) else {
            return Err(MarketError::InvalidImage(
                "WebP chunk length overflow".to_owned(),
            ));
        };
        if data_end > riff_end {
            return Err(MarketError::InvalidImage(
                "truncated WebP chunk payload".to_owned(),
            ));
        }

        // RIFF pads odd-length chunks with 1 trailing byte when not already at EOF.
        let pad = usize::from(chunk_len % 2 == 1 && data_end < riff_end);
        offset = data_end + pad;
    }

    Ok(())
}

fn infer_format_from_url(clean_url: &str) -> IconFormat {
    let path_only = clean_url.split(['?', '#']).next().unwrap_or(clean_url);
    if path_only
        .as_bytes()
        .last_chunk::<5>()
        .is_some_and(|suffix| suffix.eq_ignore_ascii_case(b".webp"))
    {
        IconFormat::Webp
    } else {
        IconFormat::Png
    }
}

/// Validates that `bytes` represent a structurally framed PNG starting with `\x89PNG\r\n\x1a\n`
/// and terminating cleanly with a 0-length `IEND` chunk.
///
/// # Errors
/// Returns [`MarketError::InvalidImage`] if the PNG framing is invalid or truncated.
pub fn validate_png_bytes(bytes: &[u8]) -> Result<()> {
    if bytes.len() < PNG_MAGIC.len() + 12 || !bytes.starts_with(PNG_MAGIC) {
        return Err(MarketError::InvalidImage(
            "missing PNG signature header".to_owned(),
        ));
    }

    let mut offset = PNG_MAGIC.len();
    let mut saw_ihdr = false;
    while offset + 12 <= bytes.len() {
        let chunk_len = u32::from_be_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ]) as usize;
        let chunk_type = &bytes[offset + 4..offset + 8];
        let Some(next_offset) = offset
            .checked_add(12)
            .and_then(|v| v.checked_add(chunk_len))
        else {
            return Err(MarketError::InvalidImage(
                "PNG chunk length overflow".to_owned(),
            ));
        };
        if next_offset > bytes.len() {
            return Err(MarketError::InvalidImage(
                "truncated PNG chunk payload".to_owned(),
            ));
        }

        if offset == PNG_MAGIC.len() && chunk_type == b"IHDR" {
            saw_ihdr = true;
        }
        if chunk_type == b"IEND" {
            if chunk_len == 0 && next_offset == bytes.len() && saw_ihdr {
                return Ok(());
            }
            return Err(MarketError::InvalidImage(
                "malformed PNG IEND chunk or missing IHDR".to_owned(),
            ));
        }
        offset = next_offset;
    }

    Err(MarketError::InvalidImage(
        "missing PNG IEND trailer".to_owned(),
    ))
}

fn sanitize_filename_prefix(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if out.len() >= 48 {
            break;
        }
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        "icon".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}
