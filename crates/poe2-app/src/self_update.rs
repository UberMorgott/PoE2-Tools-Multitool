//! Rate-limit-free GitHub Releases self-updater: checks `releases/latest` via HTTP 302
//! `Location` redirect (zero GitHub REST API calls), verifies SHA-256 against `SHA256SUMS.txt`,
//! and performs an atomic Windows same-directory executable swap + rollback.

use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{BufWriter, Write as _};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use reqwest::Client;
use reqwest::header::LOCATION;
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::portable::constant_time_eq;

/// Public GitHub origin used for zero-API release checks and binary downloads.
pub const GITHUB_ORIGIN: &str = "https://github.com";
/// Hard cap on downloaded update executable size (128 MiB).
pub const MAX_UPDATE_BYTES: u64 = 128 * 1024 * 1024;
/// Hard cap on `SHA256SUMS.txt` response size (256 KiB).
pub const MAX_CHECKSUM_BYTES: usize = 256 * 1024;
/// Fallback release asset filename when `current_exe` does not end with `.exe`.
pub const DEFAULT_ASSET_NAME: &str = "poe2-app.exe";
/// CLI flag passed to the respawned binary so it waits briefly for the old lock and cleans `.old`.
pub const AFTER_UPDATE_ARG: &str = "--after-update";
/// CLI flag prefix carrying the exiting parent process ID (`--after-update=<pid>`).
pub const AFTER_UPDATE_PREFIX: &str = "--after-update=";

const UPDATE_USER_AGENT: &str = concat!("poe2-craft/", env!("CARGO_PKG_VERSION"), " (self-update)");
const CHECK_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_OLD_SUFFIX: u32 = 63;

/// Live self-update status returned by `/api/updates/*`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct UpdateStatus {
    pub current_version: String,
    pub latest_version: Option<String>,
    #[serde(default)]
    pub checked_repo: Option<String>,
    pub update_available: bool,
    pub checking: bool,
    pub installing: bool,
    pub release_url: Option<String>,
    pub last_error: Option<String>,
}

impl Default for UpdateStatus {
    fn default() -> Self {
        Self {
            current_version: env!("CARGO_PKG_VERSION").to_owned(),
            latest_version: None,
            checked_repo: None,
            update_available: false,
            checking: false,
            installing: false,
            release_url: None,
            last_error: None,
        }
    }
}

/// Result of a verified download + atomic executable swap ready for respawn.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstalledUpdate {
    pub tag: String,
    pub asset_name: String,
    pub sha256_hex: String,
    pub exe_path: PathBuf,
    pub backup_path: PathBuf,
}

/// Builds a `reqwest` client with redirects disabled for zero-API `releases/latest` checks.
///
/// # Errors
/// Returns an error if TLS or HTTP client initialization fails.
pub fn build_check_client() -> Result<Client, String> {
    Client::builder()
        .user_agent(UPDATE_USER_AGENT)
        .redirect(Policy::none())
        .timeout(CHECK_TIMEOUT)
        .build()
        .map_err(|e| format!("failed to build update check HTTP client: {e}"))
}

/// Builds a `reqwest` client with bounded redirects for downloading GitHub Release assets.
///
/// # Errors
/// Returns an error if TLS or HTTP client initialization fails.
pub fn build_download_client() -> Result<Client, String> {
    Client::builder()
        .user_agent(UPDATE_USER_AGENT)
        .redirect(Policy::limited(5))
        .timeout(DOWNLOAD_TIMEOUT)
        .build()
        .map_err(|e| format!("failed to build update download HTTP client: {e}"))
}

/// Validates a GitHub `owner/repo` slug against path/URL injection characters.
///
/// # Errors
/// Returns an error if `repo` is not a clean `owner/repo` pair.
pub fn validate_repo_slug(repo: &str) -> Result<&str, String> {
    let trimmed = repo.trim();
    let Some((owner, name)) = trimmed.split_once('/') else {
        return Err("repository must be in owner/repo format".to_owned());
    };
    let valid_part = |s: &str| {
        !s.is_empty()
            && s.len() <= 100
            && s != "."
            && !s.contains("..")
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    if !valid_part(owner) || !valid_part(name) || name.contains('/') {
        return Err(format!("invalid GitHub repository slug: {trimmed}"));
    }
    Ok(trimmed)
}

/// Alias for [`validate_repo_slug`].
///
/// # Errors
/// Returns an error if `repo` is not a clean `owner/repo` pair.
pub fn validate_repo(repo: &str) -> Result<&str, String> {
    validate_repo_slug(repo)
}

/// Validates a release tag segment (e.g. `v0.2.0`) against path traversal or query injection.
///
/// # Errors
/// Returns an error if `tag` is empty or contains disallowed characters.
pub fn validate_tag(tag: &str) -> Result<&str, String> {
    let trimmed = tag.trim();
    if trimmed.is_empty()
        || trimmed.len() > 64
        || trimmed.contains("..")
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+'))
    {
        return Err(format!("invalid release tag: {trimmed}"));
    }
    Ok(trimmed)
}

/// Parses a `major.minor.patch` tuple from a version or release tag (with optional leading `v`).
#[must_use]
pub fn parse_semver_tuple(raw: &str) -> Option<(u64, u64, u64)> {
    let stripped = raw.trim().strip_prefix(['v', 'V']).unwrap_or(raw.trim());
    let core = stripped.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

fn is_prerelease(raw: &str) -> bool {
    let stripped = raw.trim().strip_prefix(['v', 'V']).unwrap_or(raw.trim());
    let without_build = stripped.split('+').next().unwrap_or(stripped);
    without_build.contains('-')
}

/// Returns `true` when `latest` represents a strictly newer semantic version than `current`.
#[must_use]
pub fn is_newer_version(current: &str, latest: &str) -> bool {
    let (Some(cur), Some(lat)) = (parse_semver_tuple(current), parse_semver_tuple(latest)) else {
        return false;
    };
    if lat != cur {
        return lat > cur;
    }
    // Same major.minor.patch: stable release is newer than a pre-release of the same version.
    is_prerelease(current) && !is_prerelease(latest)
}

/// Extracts the release tag from a GitHub `releases/latest` redirect `Location` header
/// (e.g. `https://github.com/owner/repo/releases/tag/v0.2.0` -> `Some("v0.2.0")`).
#[must_use]
pub fn parse_tag_from_location(location: &str) -> Option<String> {
    let clean = location.trim().split(['?', '#']).next()?;
    let (_, after) = clean.rsplit_once("/releases/tag/")?;
    let tag = after.split('/').next()?;
    validate_tag(tag).ok().map(str::to_owned)
}

/// Checks the latest release tag on `https://github.com/{repo}/releases/latest` using an HTTP
/// redirect header (`Policy::none()`), consuming zero GitHub REST API rate-limit quota.
///
/// # Errors
/// Returns an error if `repo` is invalid, the HTTP request fails, or no valid `Location` tag is
/// returned.
pub async fn check_latest_tag(client: &Client, repo: &str) -> Result<String, String> {
    check_latest_tag_with_base(client, GITHUB_ORIGIN, repo).await
}

/// Same as [`check_latest_tag`] with an injectable `base_url` for local integration tests.
///
/// # Errors
/// Returns an error if `repo` is invalid, the HTTP request fails, or no valid `Location` tag is
/// returned.
pub async fn check_latest_tag_with_base(
    client: &Client,
    base_url: &str,
    repo: &str,
) -> Result<String, String> {
    let repo = validate_repo(repo)?;
    let url = format!("{}/{repo}/releases/latest", base_url.trim_end_matches('/'));
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("failed to reach {url}: {e}"))?;

    let status = resp.status();
    if status.is_redirection() {
        let loc = resp
            .headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| "GitHub redirect missing Location header".to_owned())?;
        return parse_tag_from_location(loc)
            .ok_or_else(|| format!("release tag not found in Location header: {loc}"));
    }

    if status.as_u16() == 404 {
        return Err("Релизы в указанном репозитории пока не опубликованы (404).".to_owned());
    }
    Err(format!(
        "unexpected HTTP status {status} while checking latest release"
    ))
}

/// Parses standard `sha256sum` output (`<64-hex>  <filename>` or `<64-hex> *<filename>`) and
/// returns the lowercase 64-char SHA-256 hex digest matching `asset_name`.
#[must_use]
pub fn parse_sha256sums(text: &str, asset_name: &str) -> Option<String> {
    let wanted = asset_name.trim();
    if wanted.is_empty() {
        return None;
    }

    let mut ci_fallback: Option<String> = None;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.splitn(2, char::is_whitespace);
        let hex = parts.next()?.trim();
        let rest = parts.next()?.trim();
        if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let file = rest
            .strip_prefix('*')
            .unwrap_or(rest)
            .trim()
            .strip_prefix("./")
            .unwrap_or_else(|| rest.strip_prefix('*').unwrap_or(rest).trim());
        let basename = file.rsplit(['/', '\\']).next().unwrap_or(file);
        if basename == wanted {
            return Some(hex.to_ascii_lowercase());
        }
        if ci_fallback.is_none() && basename.eq_ignore_ascii_case(wanted) {
            ci_fallback = Some(hex.to_ascii_lowercase());
        }
    }
    ci_fallback
}

/// Resolves the GitHub release asset filename corresponding to `current_exe`, falling back to
/// [`DEFAULT_ASSET_NAME`] (`"poe2-app.exe"`).
#[must_use]
pub fn resolve_asset_name(current_exe: &Path) -> String {
    if let Some(name) = current_exe.file_name().and_then(|n| n.to_str())
        && name.len() <= 128
        && name.to_ascii_lowercase().ends_with(".exe")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return name.to_owned();
    }
    DEFAULT_ASSET_NAME.to_owned()
}

/// Downloads `SHA256SUMS.txt` and the executable for `tag` from GitHub Releases, verifies the
/// streamed SHA-256 digest (128 MiB cap), and atomically swaps `current_exe` in place.
///
/// # Errors
/// Returns an error if validation, network download, size limit, SHA-256 verification, or file
/// swap fails.
pub async fn download_and_install(
    client: &Client,
    repo: &str,
    tag: &str,
    current_exe: &Path,
) -> Result<InstalledUpdate, String> {
    download_and_install_with_base(client, GITHUB_ORIGIN, repo, tag, current_exe).await
}

/// Same as [`download_and_install`] with an injectable `base_url` for local integration tests.
///
/// # Errors
/// Returns an error if validation, network download, size limit, SHA-256 verification, or file
/// swap fails.
pub async fn download_and_install_with_base(
    client: &Client,
    base_url: &str,
    repo: &str,
    tag: &str,
    current_exe: &Path,
) -> Result<InstalledUpdate, String> {
    let repo = validate_repo(repo)?;
    let tag = validate_tag(tag)?;
    let parent = current_exe
        .parent()
        .ok_or_else(|| "cannot resolve parent directory of current executable".to_owned())?;
    let exe_name = current_exe
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "cannot resolve filename of current executable".to_owned())?;
    let asset_name = resolve_asset_name(current_exe);

    let origin = base_url.trim_end_matches('/');
    let sums_url = format!("{origin}/{repo}/releases/download/{tag}/SHA256SUMS.txt");
    let sums_text = fetch_limited_text(client, &sums_url, MAX_CHECKSUM_BYTES).await?;
    let expected_hex = parse_sha256sums(&sums_text, &asset_name)
        .ok_or_else(|| format!("SHA256SUMS.txt does not contain checksum for {asset_name}"))?;

    let bin_url = format!("{origin}/{repo}/releases/download/{tag}/{asset_name}");
    let mut resp = client
        .get(&bin_url)
        .send()
        .await
        .map_err(|e| format!("failed to download {bin_url}: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "release asset download failed with HTTP {}",
            resp.status()
        ));
    }
    if let Some(len) = resp.content_length()
        && len > MAX_UPDATE_BYTES
    {
        return Err(format!(
            "update binary exceeds maximum allowed size ({len} > {MAX_UPDATE_BYTES} bytes)"
        ));
    }

    let new_path = parent.join(format!(".{exe_name}.new"));
    let actual_hex = match stream_verified_file(&mut resp, &new_path).await {
        Ok(hex) => hex,
        Err(err) => {
            let _ = fs::remove_file(&new_path);
            return Err(err);
        }
    };

    if !constant_time_eq(&actual_hex, &expected_hex) {
        let _ = fs::remove_file(&new_path);
        return Err(format!(
            "SHA-256 mismatch for {asset_name}: expected {expected_hex}, got {actual_hex}"
        ));
    }

    let backup_path = swap_executable_files(current_exe, &new_path)?;
    Ok(InstalledUpdate {
        tag: tag.to_owned(),
        asset_name,
        sha256_hex: actual_hex,
        exe_path: current_exe.to_path_buf(),
        backup_path,
    })
}

async fn fetch_limited_text(
    client: &Client,
    url: &str,
    max_bytes: usize,
) -> Result<String, String> {
    let mut resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("failed to fetch {url}: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "failed to fetch checksums ({url}): HTTP {}",
            resp.status()
        ));
    }
    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("error reading {url}: {e}"))?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(format!("checksums file exceeds {max_bytes} byte limit"));
        }
        buf.extend_from_slice(&chunk);
    }
    String::from_utf8(buf).map_err(|e| format!("SHA256SUMS.txt is not valid UTF-8: {e}"))
}

async fn stream_verified_file(
    resp: &mut reqwest::Response,
    dest_path: &Path,
) -> Result<String, String> {
    let file = File::create(dest_path)
        .map_err(|e| format!("failed to create staging file {}: {e}", dest_path.display()))?;
    let mut writer = BufWriter::new(file);
    let mut hasher = Sha256::new();
    let mut written: u64 = 0;

    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("error streaming update binary: {e}"))?
    {
        written = written.saturating_add(chunk.len() as u64);
        if written > MAX_UPDATE_BYTES {
            return Err(format!(
                "update download exceeded maximum allowed size ({MAX_UPDATE_BYTES} bytes)"
            ));
        }
        hasher.update(&chunk);
        writer
            .write_all(&chunk)
            .map_err(|e| format!("failed writing staging file: {e}"))?;
    }

    if written == 0 {
        return Err("downloaded update binary is empty".to_owned());
    }

    writer
        .flush()
        .map_err(|e| format!("failed flushing staging file: {e}"))?;
    let file = writer
        .into_inner()
        .map_err(|e| format!("failed finalizing staging file: {e}"))?;
    let _ = file.sync_all();

    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    Ok(hex)
}

/// Atomically swaps `current_exe` -> `.<exe>.old[.N]` and `new_path` -> `current_exe` within the
/// same directory. Rolls back to `current_exe` if the second rename fails.
///
/// # Errors
/// Returns an error if no backup slot is free or either filesystem rename fails.
pub fn swap_executable_files(current_exe: &Path, new_path: &Path) -> Result<PathBuf, String> {
    let parent = current_exe
        .parent()
        .ok_or_else(|| "executable has no parent directory".to_owned())?;
    let exe_name = current_exe
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "executable has no valid UTF-8 filename".to_owned())?;

    let backup_path = find_free_backup_path(parent, exe_name)
        .ok_or_else(|| "no free .old backup slot available in executable directory".to_owned())?;

    if let Err(err) = fs::rename(current_exe, &backup_path) {
        let _ = fs::remove_file(new_path);
        return Err(format!(
            "failed to move current executable aside to {}: {err}",
            backup_path.display()
        ));
    }

    if let Err(err) = fs::rename(new_path, current_exe) {
        // Attempt rollback so the user is never left without a binary.
        let rollback_err = fs::rename(&backup_path, current_exe).err();
        let _ = fs::remove_file(new_path);
        return match rollback_err {
            None => Err(format!(
                "failed to promote staged binary (rolled back cleanly): {err}"
            )),
            Some(rb) => Err(format!(
                "failed to promote staged binary ({err}) and rollback failed ({rb})"
            )),
        };
    }

    Ok(backup_path)
}

fn find_free_suffixed_path(parent: &Path, exe_name: &str, tag: &str) -> Option<PathBuf> {
    let first = parent.join(format!(".{exe_name}.{tag}"));
    if !first.exists() {
        return Some(first);
    }
    for idx in 1..=MAX_OLD_SUFFIX {
        let cand = parent.join(format!(".{exe_name}.{tag}.{idx}"));
        if !cand.exists() {
            return Some(cand);
        }
    }
    None
}

fn find_free_backup_path(parent: &Path, exe_name: &str) -> Option<PathBuf> {
    find_free_suffixed_path(parent, exe_name, "old")
}

fn find_latest_backup_path(parent: &Path, exe_name: &str) -> Option<PathBuf> {
    for idx in (1..=MAX_OLD_SUFFIX).rev() {
        let cand = parent.join(format!(".{exe_name}.old.{idx}"));
        if cand.is_file() {
            return Some(cand);
        }
    }
    let first = parent.join(format!(".{exe_name}.old"));
    first.is_file().then_some(first)
}

/// Attempts to roll back a broken freshly-updated executable by moving `current_exe` aside to
/// `.<exe>.failed[.N]` and restoring the most recent `.<exe>.old[.N]` backup back to `current_exe`.
///
/// # Errors
/// Returns an error if no `.old` backup exists or renaming fails.
pub fn rollback_after_failed_update(current_exe: &Path) -> Result<PathBuf, String> {
    let parent = current_exe
        .parent()
        .ok_or_else(|| "executable has no parent directory".to_owned())?;
    let exe_name = current_exe
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "executable has no valid UTF-8 filename".to_owned())?;
    let backup_path = find_latest_backup_path(parent, exe_name)
        .ok_or_else(|| "no .old backup executable found for rollback".to_owned())?;
    let failed_path = find_free_suffixed_path(parent, exe_name, "failed")
        .ok_or_else(|| "no free .failed slot available in executable directory".to_owned())?;

    fs::rename(current_exe, &failed_path).map_err(|e| {
        format!(
            "failed to move broken executable aside to {}: {e}",
            failed_path.display()
        )
    })?;

    if let Err(err) = fs::rename(&backup_path, current_exe) {
        let _ = fs::rename(&failed_path, current_exe);
        return Err(format!(
            "failed to restore backup {} to {}: {err}",
            backup_path.display(),
            current_exe.display()
        ));
    }

    Ok(backup_path)
}

/// Best-effort startup cleanup removing leftover `.<exe>.old[.N]`, `.<exe>.failed[.N]`, and
/// `.<exe>.new` staging files in `current_exe`'s directory. Returns the number of files deleted.
#[must_use]
pub fn cleanup_old_binaries(current_exe: &Path) -> usize {
    let Some(parent) = current_exe.parent() else {
        return 0;
    };
    let Some(exe_name) = current_exe.file_name().and_then(|n| n.to_str()) else {
        return 0;
    };
    let old_exact = format!(".{exe_name}.old");
    let old_prefix = format!(".{exe_name}.old.");
    let failed_exact = format!(".{exe_name}.failed");
    let failed_prefix = format!(".{exe_name}.failed.");
    let new_exact = format!(".{exe_name}.new");

    let Ok(entries) = fs::read_dir(parent) else {
        return 0;
    };

    let is_numbered = |name: &str, prefix: &str| {
        name.strip_prefix(prefix)
            .is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()))
    };

    let mut removed = 0usize;
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if (name == old_exact
            || name == failed_exact
            || name == new_exact
            || is_numbered(name, &old_prefix)
            || is_numbered(name, &failed_prefix))
            && fs::remove_file(entry.path()).is_ok()
        {
            removed += 1;
        }
    }
    removed
}

/// Spawns the newly installed executable with the current CLI arguments plus
/// `--after-update=<parent_pid>`.
///
/// # Errors
/// Returns an error if spawning the new process fails.
pub fn spawn_updated_process(exe_path: &Path) -> Result<(), String> {
    let mut cmd = Command::new(exe_path);
    for arg in std::env::args_os().skip(1) {
        let is_after_update = arg == AFTER_UPDATE_ARG
            || arg
                .to_str()
                .is_some_and(|s| s.starts_with(AFTER_UPDATE_PREFIX));
        if !is_after_update {
            cmd.arg(arg);
        }
    }
    cmd.arg(format!("{AFTER_UPDATE_PREFIX}{}", std::process::id()));
    cmd.spawn().map_err(|e| {
        format!(
            "failed to launch updated binary {}: {e}",
            exe_path.display()
        )
    })?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use axum::Router;
    use axum::http::header::LOCATION;
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::get;
    use sha2::{Digest, Sha256};
    use tokio::net::TcpListener;

    use super::*;

    fn temp_test_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "poe2_self_update_{tag}_{}",
            crate::portable::generate_session_token().unwrap()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        use std::fmt::Write as _;
        let digest = Sha256::digest(bytes);
        let mut s = String::with_capacity(64);
        for b in digest {
            let _ = write!(s, "{b:02x}");
        }
        s
    }

    #[test]
    fn semver_parsing_and_comparison_handles_v_prefix() {
        assert_eq!(parse_semver_tuple("0.1.0"), Some((0, 1, 0)));
        assert_eq!(parse_semver_tuple("v1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_semver_tuple("V10.20.30+build"), Some((10, 20, 30)));
        assert_eq!(parse_semver_tuple("1.2"), None);
        assert_eq!(parse_semver_tuple("not-a-ver"), None);

        assert!(is_newer_version("0.1.0", "v0.2.0"));
        assert!(is_newer_version("v0.1.0", "0.1.1"));
        assert!(is_newer_version("0.1.0-rc.1", "v0.1.0"));
        assert!(!is_newer_version("0.2.0", "v0.2.0"));
        assert!(!is_newer_version("0.2.0", "v0.1.9"));
        assert!(!is_newer_version("0.2.0", "v0.2.0-rc.1"));
    }

    #[test]
    fn location_header_and_sha256sums_parsing() {
        assert_eq!(
            parse_tag_from_location(
                "https://github.com/UberMorgott/PoE2-Tools-Multitool/releases/tag/v0.4.2"
            )
            .as_deref(),
            Some("v0.4.2")
        );
        assert_eq!(
            parse_tag_from_location(
                "https://github.com/UberMorgott/PoE2-Tools-Multitool/releases/tag/v1.0.0?foo=bar"
            )
            .as_deref(),
            Some("v1.0.0")
        );
        assert_eq!(
            parse_tag_from_location("https://github.com/owner/repo/releases"),
            None
        );

        let digest_a = "a".repeat(64);
        let digest_b = "B".repeat(64);
        let sums = format!(
            "# checksums\n{digest_a}  poe2-app.exe\n{digest_b} *./other-tool.exe\ninvalid short line\n"
        );
        assert_eq!(
            parse_sha256sums(&sums, "poe2-app.exe").as_deref(),
            Some(digest_a.as_str())
        );
        assert_eq!(
            parse_sha256sums(&sums, "other-tool.exe").as_deref(),
            Some("b".repeat(64).as_str())
        );
        assert_eq!(parse_sha256sums(&sums, "missing.exe"), None);
    }

    #[test]
    fn swap_rollback_and_cleanup_work_in_temp_dir() {
        let dir = temp_test_dir("swap");
        let exe = dir.join("poe2-app.exe");
        let new_file = dir.join(".poe2-app.exe.new");
        fs::write(&exe, b"old-binary-v1").unwrap();
        fs::write(&new_file, b"new-binary-v2").unwrap();

        let backup = swap_executable_files(&exe, &new_file).expect("first swap succeeds");
        assert_eq!(fs::read(&exe).unwrap(), b"new-binary-v2");
        assert_eq!(fs::read(&backup).unwrap(), b"old-binary-v1");
        assert_eq!(
            backup.file_name().and_then(|n| n.to_str()),
            Some(".poe2-app.exe.old")
        );

        // Second swap picks `.old.1` while `.old` is still present.
        fs::write(&new_file, b"new-binary-v3").unwrap();
        let backup2 = swap_executable_files(&exe, &new_file).expect("second swap succeeds");
        assert_eq!(
            backup2.file_name().and_then(|n| n.to_str()),
            Some(".poe2-app.exe.old.1")
        );
        assert_eq!(fs::read(&exe).unwrap(), b"new-binary-v3");

        // Rollback when `new_path` does not exist: exe stays intact at v3.
        let missing_new = dir.join(".poe2-app.exe.missing");
        let err = swap_executable_files(&exe, &missing_new).unwrap_err();
        assert!(err.contains("rolled back"), "unexpected error: {err}");
        assert_eq!(fs::read(&exe).unwrap(), b"new-binary-v3");

        // Cleanup removes all `.old`, `.old.N`, `.failed`, and `.new` files while keeping `poe2-app.exe`.
        fs::write(&new_file, b"leftover").unwrap();
        let removed = cleanup_old_binaries(&exe);
        assert_eq!(removed, 3);
        assert!(exe.is_file());
        assert!(!backup.exists());
        assert!(!backup2.exists());
        assert!(!new_file.exists());

        // Failed post-update startup rollback restores the latest `.old` backup back to `exe`.
        fs::write(&new_file, b"broken-v4").unwrap();
        let _ = swap_executable_files(&exe, &new_file).expect("swap to v4");
        assert_eq!(fs::read(&exe).unwrap(), b"broken-v4");
        let restored_from = rollback_after_failed_update(&exe).expect("rollback succeeds");
        assert_eq!(
            restored_from.file_name().and_then(|n| n.to_str()),
            Some(".poe2-app.exe.old")
        );
        assert_eq!(fs::read(&exe).unwrap(), b"new-binary-v3");
        assert!(dir.join(".poe2-app.exe.failed").is_file());
        assert_eq!(cleanup_old_binaries(&exe), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_repo_slug_rejects_extra_slashes_and_traversal() {
        assert_eq!(
            validate_repo_slug("UberMorgott/PoE2-Tools-Multitool").unwrap(),
            "UberMorgott/PoE2-Tools-Multitool"
        );
        for bad in [
            "",
            "owner",
            "owner/",
            "/repo",
            "owner/repo/extra",
            "owner/..",
            "./repo",
            "owner/repo?foo=1",
            "owner/repo with space",
        ] {
            assert!(
                validate_repo_slug(bad).is_err(),
                "expected `{bad}` to be rejected"
            );
        }
    }

    #[tokio::test]
    async fn end_to_end_check_download_verify_and_reject_mismatch() {
        let good_payload = b"MZ-verified-release-binary-payload-v0.2.0".to_vec();
        let good_hex = sha256_hex(&good_payload);
        let sums_good = format!("{good_hex}  poe2-app.exe\n");
        let sums_bad = format!("{}  poe2-app.exe\n", "0".repeat(64));

        let good_payload_clone = good_payload.clone();
        let app = Router::new()
            .route(
                "/owner/repo/releases/latest",
                get(|| async {
                    let mut headers = HeaderMap::new();
                    headers.insert(
                        LOCATION,
                        "https://github.com/owner/repo/releases/tag/v0.2.0"
                            .parse()
                            .unwrap(),
                    );
                    (StatusCode::FOUND, headers)
                }),
            )
            .route(
                "/owner/repo/releases/download/v0.2.0/SHA256SUMS.txt",
                get(move || {
                    let body = sums_good.clone();
                    async move { (StatusCode::OK, body) }
                }),
            )
            .route(
                "/owner/repo/releases/download/v0.2.0/poe2-app.exe",
                get(move || {
                    let body = good_payload_clone.clone();
                    async move { (StatusCode::OK, body) }
                }),
            )
            .route(
                "/owner/repo/releases/download/v0.2.1/SHA256SUMS.txt",
                get(move || {
                    let body = sums_bad.clone();
                    async move { (StatusCode::OK, body) }
                }),
            )
            .route(
                "/owner/repo/releases/download/v0.2.1/poe2-app.exe",
                get(|| async { (StatusCode::OK, b"tampered-binary".to_vec()) }),
            );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let base_url = format!("http://{addr}");

        // 1. Check latest tag via 302 Location header without following redirects.
        let check_client = build_check_client().unwrap();
        let tag = check_latest_tag_with_base(&check_client, &base_url, "owner/repo")
            .await
            .expect("check latest tag");
        assert_eq!(tag, "v0.2.0");

        // 2. Reject SHA-256 mismatch without touching the existing binary.
        let dir = temp_test_dir("http");
        let exe = dir.join("poe2-app.exe");
        fs::write(&exe, b"original-v0.1.0").unwrap();

        let dl_client = build_download_client().unwrap();
        let mismatch_err =
            download_and_install_with_base(&dl_client, &base_url, "owner/repo", "v0.2.1", &exe)
                .await
                .unwrap_err();
        assert!(
            mismatch_err.contains("SHA-256 mismatch"),
            "expected mismatch error, got: {mismatch_err}"
        );
        assert_eq!(fs::read(&exe).unwrap(), b"original-v0.1.0");
        assert!(!dir.join(".poe2-app.exe.new").exists());

        // 3. Verified download + atomic swap succeeds.
        let installed =
            download_and_install_with_base(&dl_client, &base_url, "owner/repo", "v0.2.0", &exe)
                .await
                .expect("verified download & swap");
        assert_eq!(installed.tag, "v0.2.0");
        assert_eq!(installed.sha256_hex, good_hex);
        assert_eq!(fs::read(&exe).unwrap(), good_payload);
        assert_eq!(
            fs::read(&installed.backup_path).unwrap(),
            b"original-v0.1.0"
        );

        server_task.abort();
        let _ = fs::remove_dir_all(&dir);
    }
}
