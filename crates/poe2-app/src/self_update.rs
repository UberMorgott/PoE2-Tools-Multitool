//! Rate-limit-free GitHub Releases self-updater: checks `releases/latest` via HTTP 302
//! `Location` redirect (zero GitHub REST API calls), verifies SHA-256 against `SHA256SUMS.txt`,
//! and performs an atomic Windows same-directory executable swap + rollback.

use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{BufWriter, Read as _, Seek, SeekFrom, Write as _};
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
/// Canonical GitHub release asset filename (independent of how the user renamed the local binary).
pub const DEFAULT_ASSET_NAME: &str = "Hinekora.exe";
/// CLI flag passed to the respawned binary so it waits briefly for the old lock and cleans `.old`.
pub const AFTER_UPDATE_ARG: &str = "--after-update";
/// CLI flag prefix carrying the exiting parent process ID (`--after-update=<pid>`).
pub const AFTER_UPDATE_PREFIX: &str = "--after-update=";
/// CLI flag prefix carrying the exact same-directory backup filename
/// (`--after-update-backup=.<exe>.old[.N]`).
pub const AFTER_UPDATE_BACKUP_PREFIX: &str = "--after-update-backup=";
/// CLI flag prefix carrying the expected SHA-256 hex digest of the newly installed executable
/// (`--after-update-sha256=<64-hex>`).
pub const AFTER_UPDATE_SHA256_PREFIX: &str = "--after-update-sha256=";

const UPDATE_USER_AGENT: &str = concat!("poe2-craft/", env!("CARGO_PKG_VERSION"), " (self-update)");
const CHECK_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_DOWNLOAD_REDIRECTS: usize = 5;
const MAX_OLD_SUFFIX: u32 = 63;
const TRUSTED_DOWNLOAD_HOSTS: &[&str] = &[
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "github-releases.githubusercontent.com",
];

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

/// Error returned when acquiring [`UpdateExeLock`].
#[derive(Debug)]
pub enum UpdateLockError {
    /// Another process is already updating the same executable.
    Busy(String),
    /// Path resolution or filesystem failure while creating/locking the lock file.
    Io(String),
}

impl UpdateLockError {
    #[must_use]
    pub fn into_message(self) -> String {
        match self {
            Self::Busy(msg) | Self::Io(msg) => msg,
        }
    }
}

/// OS-kernel-enforced exclusive lock scoped to `.<exe_name>.update.lock` beside `current_exe`,
/// preventing cross-process self-update collisions across different `--data-dir` instances.
#[derive(Debug)]
pub struct UpdateExeLock {
    _file: File,
    path: PathBuf,
}

impl UpdateExeLock {
    /// Acquires an exclusive non-blocking lock on `.<exe_name>.update.lock` beside `current_exe`.
    ///
    /// # Errors
    /// Returns [`UpdateLockError::Busy`] if another process currently holds the lock, or
    /// [`UpdateLockError::Io`] on path/filesystem errors.
    pub fn acquire(current_exe: &Path) -> Result<Self, UpdateLockError> {
        let parent = current_exe.parent().ok_or_else(|| {
            UpdateLockError::Io(
                "Не удалось определить каталог текущего исполняемого файла.".to_owned(),
            )
        })?;
        let exe_name = current_exe
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| {
                UpdateLockError::Io(
                    "Не удалось определить имя текущего исполняемого файла.".to_owned(),
                )
            })?;
        let path = parent.join(format!(".{exe_name}.update.lock"));
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|e| {
                UpdateLockError::Io(format!(
                    "Не удалось открыть файл блокировки обновления {}: {e}",
                    path.display()
                ))
            })?;

        match file.try_lock() {
            Ok(()) => {
                let _ = file.set_len(0);
                let _ = file.seek(SeekFrom::Start(0));
                let _ = writeln!(file, "pid={}", std::process::id());
                let _ = file.flush();
                Ok(Self { _file: file, path })
            }
            Err(TryLockError::WouldBlock) => Err(UpdateLockError::Busy(
                "Другой экземпляр приложения уже устанавливает обновление этого исполняемого файла."
                    .to_owned(),
            )),
            Err(TryLockError::Error(err)) => Err(UpdateLockError::Io(format!(
                "Не удалось заблокировать файл обновления {}: {err}",
                path.display()
            ))),
        }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Verified downloaded binary staged as `.<exe>.new.<pid>`, ready for atomic executable swap.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StagedUpdate {
    pub tag: String,
    pub asset_name: String,
    pub sha256_hex: String,
    pub exe_path: PathBuf,
    pub new_path: PathBuf,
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

fn is_local_test_url(url: &reqwest::Url) -> bool {
    url.scheme() == "http"
        && url.username().is_empty()
        && url.password().is_none()
        && matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
}

fn same_origin(a: &reqwest::Url, b: &reqwest::Url) -> bool {
    a.scheme() == b.scheme()
        && a.host() == b.host()
        && a.port_or_known_default() == b.port_or_known_default()
}

fn is_github_https_origin(url: &reqwest::Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none_or(|p| p == 443)
        && url
            .host_str()
            .is_some_and(|h| h.eq_ignore_ascii_case("github.com"))
}

/// Returns `true` when `url` is an allowed target for a release download redirect: HTTPS on a
/// trusted GitHub release host, or exact same-origin match on `local_test_origin` when explicitly
/// supplied for a loopback HTTP test server.
#[must_use]
pub fn is_trusted_download_url(
    url: &reqwest::Url,
    local_test_origin: Option<&reqwest::Url>,
) -> bool {
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    if url.scheme() == "https"
        && url.port().is_none_or(|p| p == 443)
        && url.host_str().is_some_and(|h| {
            TRUSTED_DOWNLOAD_HOSTS
                .iter()
                .any(|allowed| h.eq_ignore_ascii_case(allowed))
        })
    {
        return true;
    }
    local_test_origin.is_some_and(|local| is_local_test_url(local) && same_origin(url, local))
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
        .map_err(|e| format!("Не удалось инициализировать HTTP-клиент проверки обновлений: {e}"))
}

/// Builds a `reqwest` client with bounded redirects restricted to HTTPS on trusted GitHub Release
/// hosts (`github.com`, `objects.githubusercontent.com`, `release-assets.githubusercontent.com`,
/// `github-releases.githubusercontent.com`).
///
/// # Errors
/// Returns an error if TLS or HTTP client initialization fails.
pub fn build_download_client() -> Result<Client, String> {
    build_download_client_with_local_origin(None)
}

/// Same as [`build_download_client`], additionally allowing same-origin redirects on `base_url`
/// ONLY when `base_url` is a local loopback HTTP test server (`127.0.0.1` / `localhost`).
///
/// # Errors
/// Returns an error if TLS or HTTP client initialization fails.
pub fn build_download_client_for_base(base_url: &str) -> Result<Client, String> {
    let local_origin = reqwest::Url::parse(base_url).ok().filter(is_local_test_url);
    build_download_client_with_local_origin(local_origin)
}

fn build_download_client_with_local_origin(
    local_origin: Option<reqwest::Url>,
) -> Result<Client, String> {
    let policy = Policy::custom(move |attempt| {
        if attempt.previous().len() >= MAX_DOWNLOAD_REDIRECTS {
            return attempt
                .error("превышено максимальное число перенаправлений при загрузке обновления");
        }
        if is_trusted_download_url(attempt.url(), local_origin.as_ref()) {
            attempt.follow()
        } else {
            let blocked_url = attempt.url().to_string();
            attempt.error(format!(
                "заблокировано перенаправление на недоверенный адрес: {blocked_url}"
            ))
        }
    });
    Client::builder()
        .user_agent(UPDATE_USER_AGENT)
        .redirect(policy)
        .timeout(DOWNLOAD_TIMEOUT)
        .build()
        .map_err(|e| format!("Не удалось инициализировать HTTP-клиент загрузки обновлений: {e}"))
}

/// Validates a GitHub `owner/repo` slug against path/URL injection characters.
///
/// # Errors
/// Returns an error if `repo` is not a clean `owner/repo` pair.
pub fn validate_repo_slug(repo: &str) -> Result<&str, String> {
    let trimmed = repo.trim();
    let Some((owner, name)) = trimmed.split_once('/') else {
        return Err("Репозиторий должен быть указан в формате owner/repo.".to_owned());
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
        return Err(format!(
            "Некорректный репозиторий GitHub: {trimmed} (ожидается формат owner/repo)."
        ));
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
        return Err(format!("Некорректный тег релиза: {trimmed}."));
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
/// (e.g. `https://github.com/owner/repo/releases/tag/v0.2.0` -> `Some("v0.2.0")`), validating the
/// `https://github.com` origin and `/owner/repo/releases/tag/<tag>` path shape.
#[must_use]
pub fn parse_tag_from_location(location: &str) -> Option<String> {
    let url = reqwest::Url::parse(location.trim()).ok()?;
    if !is_github_https_origin(&url) {
        return None;
    }
    let segs: Vec<&str> = url.path_segments()?.collect();
    if segs.len() != 5 || segs[2] != "releases" || segs[3] != "tag" {
        return None;
    }
    validate_repo_slug(&format!("{}/{}", segs[0], segs[1])).ok()?;
    validate_tag(segs[4]).ok().map(str::to_owned)
}

/// Extracts and validates the release tag from a `releases/latest` redirect `Location` header,
/// requiring the resolved origin to be `https://github.com` (or `base_url` itself when `base_url`
/// is a loopback test server) and the path to match `/{repo}/releases/tag/<tag>`.
#[must_use]
pub fn parse_tag_from_location_for_repo(
    location: &str,
    base_url: &str,
    repo: &str,
) -> Option<String> {
    let repo = validate_repo_slug(repo).ok()?;
    let (exp_owner, exp_name) = repo.split_once('/')?;
    let base = reqwest::Url::parse(base_url).ok()?;
    let resolved = base.join(location.trim()).ok()?;
    if !resolved.username().is_empty() || resolved.password().is_some() {
        return None;
    }
    let origin_ok = is_github_https_origin(&resolved)
        || (is_local_test_url(&base) && same_origin(&resolved, &base));
    if !origin_ok {
        return None;
    }
    let segs: Vec<&str> = resolved.path_segments()?.collect();
    if segs.len() != 5 || segs[2] != "releases" || segs[3] != "tag" {
        return None;
    }
    if !segs[0].eq_ignore_ascii_case(exp_owner) || !segs[1].eq_ignore_ascii_case(exp_name) {
        return None;
    }
    validate_tag(segs[4]).ok().map(str::to_owned)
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
    let parsed_base = reqwest::Url::parse(base_url)
        .map_err(|_| format!("Некорректный базовый URL проверки обновлений: {base_url}."))?;
    if !is_github_https_origin(&parsed_base) && !is_local_test_url(&parsed_base) {
        return Err(format!(
            "Недоверенный базовый URL проверки обновлений: {base_url}."
        ));
    }
    let url = format!("{}/{repo}/releases/latest", base_url.trim_end_matches('/'));
    let resp = client.get(&url).send().await.map_err(|e| {
        if e.is_timeout() {
            format!(
                "Превышено время ожидания ответа от GitHub ({url}). Проверьте подключение к интернету."
            )
        } else {
            format!("Не удалось подключиться к GitHub ({url}): {e}")
        }
    })?;

    let status = resp.status();
    if status.is_redirection() {
        let loc = resp
            .headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| {
                "Ответ GitHub не содержит заголовок Location для перенаправления.".to_owned()
            })?;
        return parse_tag_from_location_for_repo(loc, base_url, repo).ok_or_else(|| {
            format!("Не удалось определить версию релиза из ответа GitHub ({loc}).")
        });
    }

    if status.as_u16() == 404 {
        return Err("Релизы в указанном репозитории пока не опубликованы (404).".to_owned());
    }
    Err(format!(
        "Неожиданный ответ GitHub (HTTP {status}) при проверке обновлений."
    ))
}

/// Parses standard `sha256sum` output (`<64-hex>  <filename>` or `<64-hex> *<filename>`) and
/// returns the lowercase 64-char SHA-256 hex digest matching `asset_name`.
///
/// Strips a leading UTF-8 BOM, skips blank/comment/malformed lines, and fails closed (`None`) if
/// conflicting duplicate hashes exist for `asset_name`.
#[must_use]
pub fn parse_sha256sums(text: &str, asset_name: &str) -> Option<String> {
    let wanted = asset_name.trim();
    if wanted.is_empty() {
        return None;
    }
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);

    let mut matched: Option<String> = None;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.splitn(2, char::is_whitespace);
        let Some(hex) = parts.next().map(str::trim) else {
            continue;
        };
        let Some(rest) = parts.next().map(str::trim) else {
            continue;
        };
        if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let file = rest.strip_prefix('*').unwrap_or(rest).trim();
        let file = file.strip_prefix("./").unwrap_or(file);
        let basename = file.rsplit(['/', '\\']).next().unwrap_or(file);
        if basename.eq_ignore_ascii_case(wanted) {
            let normalized = hex.to_ascii_lowercase();
            if let Some(ref prev) = matched {
                if prev != &normalized {
                    return None;
                }
            } else {
                matched = Some(normalized);
            }
        }
    }
    matched
}

/// Always returns the canonical GitHub release asset filename (`"Hinekora.exe"`), regardless of
/// how the user renamed the local executable on disk.
#[must_use]
pub fn resolve_asset_name(_current_exe: &Path) -> String {
    DEFAULT_ASSET_NAME.to_owned()
}

/// Downloads `SHA256SUMS.txt` and the canonical release binary for `tag` from GitHub Releases,
/// verifies the streamed SHA-256 digest (128 MiB cap), and stages it as `.<local_exe>.new.<pid>`.
///
/// # Errors
/// Returns an error if validation, network download, size limit, or SHA-256 verification fails.
pub async fn download_and_verify_with_base(
    client: &Client,
    base_url: &str,
    repo: &str,
    tag: &str,
    current_exe: &Path,
) -> Result<StagedUpdate, String> {
    let repo = validate_repo(repo)?;
    let tag = validate_tag(tag)?;
    let parsed_base = reqwest::Url::parse(base_url)
        .map_err(|_| format!("Некорректный базовый URL загрузки обновлений: {base_url}."))?;
    if !is_github_https_origin(&parsed_base) && !is_local_test_url(&parsed_base) {
        return Err(format!(
            "Недоверенный базовый URL загрузки обновлений: {base_url}."
        ));
    }
    let parent = current_exe
        .parent()
        .ok_or_else(|| "Не удалось определить каталог текущего исполняемого файла.".to_owned())?;
    let exe_name = current_exe
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "Не удалось определить имя текущего исполняемого файла.".to_owned())?;
    let asset_name = resolve_asset_name(current_exe);

    let origin = base_url.trim_end_matches('/');
    let sums_url = format!("{origin}/{repo}/releases/download/{tag}/SHA256SUMS.txt");
    let sums_text = fetch_limited_text(client, &sums_url, MAX_CHECKSUM_BYTES).await?;
    let expected_hex = parse_sha256sums(&sums_text, &asset_name).ok_or_else(|| {
        format!("В SHA256SUMS.txt отсутствует или конфликтует контрольная сумма для {asset_name}.")
    })?;

    let bin_url = format!("{origin}/{repo}/releases/download/{tag}/{asset_name}");
    let mut resp = client.get(&bin_url).send().await.map_err(|e| {
        if e.is_timeout() {
            format!("Превышено время ожидания загрузки обновления ({asset_name}).")
        } else {
            format!("Не удалось загрузить обновление ({asset_name}): {e}")
        }
    })?;
    if !resp.status().is_success() {
        return Err(format!(
            "Не удалось загрузить файл релиза {asset_name} (HTTP {}).",
            resp.status()
        ));
    }
    if let Some(len) = resp.content_length()
        && len > MAX_UPDATE_BYTES
    {
        return Err(format!(
            "Размер файла обновления превышает допустимый лимит ({len} > {MAX_UPDATE_BYTES} байт)."
        ));
    }

    let new_path = parent.join(format!(".{exe_name}.new.{}", std::process::id()));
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
            "Несовпадение контрольной суммы SHA-256 для {asset_name}: ожидалось {expected_hex}, получено {actual_hex}."
        ));
    }

    Ok(StagedUpdate {
        tag: tag.to_owned(),
        asset_name,
        sha256_hex: actual_hex,
        exe_path: current_exe.to_path_buf(),
        new_path,
    })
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
    let _exe_lock = UpdateExeLock::acquire(current_exe).map_err(UpdateLockError::into_message)?;
    let staged = download_and_verify_with_base(client, base_url, repo, tag, current_exe).await?;
    let backup_path = swap_executable_files(&staged.exe_path, &staged.new_path)?;
    Ok(InstalledUpdate {
        tag: staged.tag,
        asset_name: staged.asset_name,
        sha256_hex: staged.sha256_hex,
        exe_path: staged.exe_path,
        backup_path,
    })
}

async fn fetch_limited_text(
    client: &Client,
    url: &str,
    max_bytes: usize,
) -> Result<String, String> {
    let mut resp = client.get(url).send().await.map_err(|e| {
        if e.is_timeout() {
            "Превышено время ожидания загрузки SHA256SUMS.txt.".to_owned()
        } else {
            format!("Не удалось загрузить файл контрольных сумм SHA256SUMS.txt: {e}")
        }
    })?;
    if resp.status().as_u16() == 404 {
        return Err(
            "В релизе отсутствует файл контрольных сумм SHA256SUMS.txt (HTTP 404).".to_owned(),
        );
    }
    if !resp.status().is_success() {
        return Err(format!(
            "Не удалось загрузить SHA256SUMS.txt (HTTP {}).",
            resp.status()
        ));
    }
    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("Ошибка чтения SHA256SUMS.txt: {e}"))?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(format!(
                "Файл SHA256SUMS.txt превышает допустимый размер ({max_bytes} байт)."
            ));
        }
        buf.extend_from_slice(&chunk);
    }
    String::from_utf8(buf)
        .map_err(|e| format!("Файл SHA256SUMS.txt повреждён (некорректный UTF-8): {e}"))
}

async fn stream_verified_file(
    resp: &mut reqwest::Response,
    dest_path: &Path,
) -> Result<String, String> {
    let file = File::create(dest_path).map_err(|e| {
        format!(
            "Не удалось создать временный файл обновления {}: {e}",
            dest_path.display()
        )
    })?;
    let mut writer = BufWriter::new(file);
    let mut hasher = Sha256::new();
    let mut written: u64 = 0;

    while let Some(chunk) = resp.chunk().await.map_err(|e| {
        if e.is_timeout() {
            "Превышено время ожидания при загрузке файла обновления.".to_owned()
        } else {
            format!("Ошибка при загрузке файла обновления: {e}")
        }
    })? {
        written = written.saturating_add(chunk.len() as u64);
        if written > MAX_UPDATE_BYTES {
            return Err(format!(
                "Загруженный файл обновления превышает допустимый лимит ({MAX_UPDATE_BYTES} байт)."
            ));
        }
        hasher.update(&chunk);
        writer
            .write_all(&chunk)
            .map_err(|e| format!("Ошибка записи временного файла обновления: {e}"))?;
    }

    if written == 0 {
        return Err("Загруженный файл обновления пуст.".to_owned());
    }

    writer
        .flush()
        .map_err(|e| format!("Ошибка сохранения временного файла обновления: {e}"))?;
    let file = writer
        .into_inner()
        .map_err(|e| format!("Ошибка финализации временного файла обновления: {e}"))?;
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
        .ok_or_else(|| "Не удалось определить каталог текущего исполняемого файла.".to_owned())?;
    let exe_name = current_exe
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "Не удалось определить имя текущего исполняемого файла.".to_owned())?;

    let backup_path = find_free_backup_path(parent, exe_name).ok_or_else(|| {
        "В каталоге приложения не осталось свободных слотов резервной копии (.old).".to_owned()
    })?;

    if let Err(err) = fs::rename(current_exe, &backup_path) {
        let _ = fs::remove_file(new_path);
        return Err(format!(
            "Не удалось переименовать текущий исполняемый файл в резервную копию {}: {err}",
            backup_path.display()
        ));
    }

    if let Err(err) = fs::rename(new_path, current_exe) {
        // Attempt rollback so the user is never left without a binary.
        let rollback_err = fs::rename(&backup_path, current_exe).err();
        let _ = fs::remove_file(new_path);
        return match rollback_err {
            None => Err(format!(
                "Не удалось заменить исполняемый файл (выполнен откат к предыдущей версии): {err}"
            )),
            Some(rb) => Err(format!(
                "Не удалось заменить исполняемый файл ({err}), и откат завершился ошибкой ({rb})."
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

/// Validates a 64-character ASCII hexadecimal SHA-256 digest.
///
/// # Errors
/// Returns an error if `raw` is not exactly 64 ASCII hexadecimal characters.
pub fn validate_sha256_hex(raw: &str) -> Result<&str, String> {
    let trimmed = raw.trim();
    if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(trimmed)
    } else {
        Err(format!(
            "Некорректная контрольная сумма SHA-256: {trimmed}."
        ))
    }
}

fn sha256_file_hex(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| {
        format!(
            "Не удалось открыть исполняемый файл {} для проверки SHA-256: {e}",
            path.display()
        )
    })?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|e| {
            format!(
                "Не удалось прочитать исполняемый файл {} для проверки SHA-256: {e}",
                path.display()
            )
        })?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    Ok(hex)
}

/// Validates a same-directory backup filename passed via `--after-update-backup=<filename>`.
/// Rejects path separators, traversal components, drive prefixes, and empty names.
///
/// # Errors
/// Returns an error if `name` is not a single normal filename component.
pub fn validate_backup_filename(name: &str) -> Result<&str, String> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.len() > 255
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains(['/', '\\', ':', '\0'])
    {
        return Err(format!(
            "Некорректное имя файла резервной копии: {trimmed}."
        ));
    }
    let mut comps = Path::new(trimmed).components();
    match (comps.next(), comps.next()) {
        (Some(std::path::Component::Normal(_)), None) => Ok(trimmed),
        _ => Err(format!(
            "Некорректное имя файла резервной копии: {trimmed}."
        )),
    }
}

/// Rolls back a swapped executable using the exact `backup_path` by moving `exe_path` aside to
/// `.<exe>.failed[.N]` and renaming `backup_path` back to `exe_path`.
///
/// # Errors
/// Returns an error if `backup_path` is missing or outside `exe_path`'s directory, no `.failed`
/// slot is free, or renaming fails.
pub fn rollback_swap(exe_path: &Path, backup_path: &Path) -> Result<PathBuf, String> {
    let parent = exe_path
        .parent()
        .ok_or_else(|| "Не удалось определить каталог текущего исполняемого файла.".to_owned())?;
    let exe_name = exe_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "Не удалось определить имя текущего исполняемого файла.".to_owned())?;
    if backup_path.parent() != Some(parent) || !backup_path.is_file() {
        return Err(format!(
            "Резервная копия исполняемого файла {} недоступна для отката.",
            backup_path.display()
        ));
    }
    let failed_path = find_free_suffixed_path(parent, exe_name, "failed").ok_or_else(|| {
        "В каталоге приложения не осталось свободных слотов (.failed) для отката.".to_owned()
    })?;

    fs::rename(exe_path, &failed_path).map_err(|e| {
        format!(
            "Не удалось переместить повреждённый исполняемый файл в {}: {e}",
            failed_path.display()
        )
    })?;

    if let Err(err) = fs::rename(backup_path, exe_path) {
        let _ = fs::rename(&failed_path, exe_path);
        return Err(format!(
            "Не удалось восстановить резервную копию {} в {}: {err}",
            backup_path.display(),
            exe_path.display()
        ));
    }

    Ok(backup_path.to_path_buf())
}

/// Attempts to roll back a broken freshly-updated executable using an optional exact
/// same-directory backup filename (from `--after-update-backup=<filename>`) and optional expected
/// SHA-256 hex digest of the installed binary (from `--after-update-sha256=<64-hex>`), falling
/// back to the highest-numbered `.<exe>.old[.N]` backup when `backup_filename` is omitted.
///
/// Holds [`UpdateExeLock`] across the SHA-256 verification and file swap. Returns `Ok(false)`
/// without modifying disk files if another process holds the update lock or if `current_exe` on
/// disk no longer matches `expected_sha256` (e.g., another instance already installed a newer
/// version). Returns `Ok(true)` when rollback succeeded.
///
/// # Errors
/// Returns an error if `backup_filename` or `expected_sha256` is invalid, lock/hash I/O fails,
/// no `.old` backup exists, or renaming fails.
pub fn rollback_after_failed_update_with_backup(
    current_exe: &Path,
    backup_filename: Option<&str>,
    expected_sha256: Option<&str>,
) -> Result<bool, String> {
    let parent = current_exe
        .parent()
        .ok_or_else(|| "Не удалось определить каталог текущего исполняемого файла.".to_owned())?;
    let exe_name = current_exe
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "Не удалось определить имя текущего исполняемого файла.".to_owned())?;
    let validated_backup = match backup_filename {
        Some(name) => {
            let valid = validate_backup_filename(name)?;
            let expected_exact = format!(".{exe_name}.old");
            let expected_prefix = format!(".{exe_name}.old.");
            let matches_pattern = valid == expected_exact
                || valid
                    .strip_prefix(&expected_prefix)
                    .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()));
            if !matches_pattern {
                return Err(format!(
                    "Имя резервной копии {valid} не соответствует формату .{exe_name}.old[.N]."
                ));
            }
            Some(parent.join(valid))
        }
        None => None,
    };
    let expected_lower = expected_sha256
        .map(|raw| validate_sha256_hex(raw).map(str::to_ascii_lowercase))
        .transpose()?;

    // Serialize deferred rollback against concurrent updaters/cleanups on the same EXE path.
    let _exe_lock = match UpdateExeLock::acquire(current_exe) {
        Ok(lock) => lock,
        Err(UpdateLockError::Busy(_)) => return Ok(false),
        Err(UpdateLockError::Io(msg)) => return Err(msg),
    };

    if let Some(expected) = expected_lower {
        let actual = sha256_file_hex(current_exe)?;
        if !constant_time_eq(&actual, &expected) {
            return Ok(false);
        }
    }

    let backup_path = match validated_backup {
        Some(path) => path,
        None => find_latest_backup_path(parent, exe_name).ok_or_else(|| {
            "Не найдена резервная копия исполняемого файла (.old) для отката.".to_owned()
        })?,
    };
    rollback_swap(current_exe, &backup_path)?;
    Ok(true)
}

/// Attempts to roll back a broken freshly-updated executable by moving `current_exe` aside to
/// `.<exe>.failed[.N]` and restoring the most recent `.<exe>.old[.N]` backup back to `current_exe`.
///
/// # Errors
/// Returns an error if no `.old` backup exists, lock I/O fails, or renaming fails.
pub fn rollback_after_failed_update(current_exe: &Path) -> Result<bool, String> {
    rollback_after_failed_update_with_backup(current_exe, None, None)
}

/// Best-effort startup cleanup removing leftover `.<exe>.old[.N]`, `.<exe>.failed[.N]`,
/// and `.<exe>.new[.pid]` artifacts in `current_exe`'s directory while holding
/// `.<exe>.update.lock` for the entire cleanup pass. The lock file itself is kept persistent.
/// Skips cleanup if another process currently holds `.<exe>.update.lock`.
/// Returns the number of files deleted.
#[must_use]
pub fn cleanup_old_binaries(current_exe: &Path) -> usize {
    let Some(parent) = current_exe.parent() else {
        return 0;
    };
    let Some(exe_name) = current_exe.file_name().and_then(|n| n.to_str()) else {
        return 0;
    };
    // Hold the cross-process update lock for the entire cleanup pass so a concurrent updater
    // cannot race with artifact deletion; never remove the persistent lock file itself.
    let Ok(_exe_lock) = UpdateExeLock::acquire(current_exe) else {
        return 0;
    };

    let old_exact = format!(".{exe_name}.old");
    let old_prefix = format!(".{exe_name}.old.");
    let failed_exact = format!(".{exe_name}.failed");
    let failed_prefix = format!(".{exe_name}.failed.");
    let new_exact = format!(".{exe_name}.new");
    let new_prefix = format!(".{exe_name}.new.");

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
            || is_numbered(name, &failed_prefix)
            || is_numbered(name, &new_prefix))
            && fs::remove_file(entry.path()).is_ok()
        {
            removed += 1;
        }
    }
    removed
}

/// Spawns the newly installed executable with the current CLI arguments plus
/// `--after-update=<parent_pid>`, `--after-update-backup=<backup_filename>`, and optional
/// `--after-update-sha256=<64-hex>`.
///
/// # Errors
/// Returns an error if `backup_path` has no valid filename, `expected_sha256` is invalid, or
/// spawning the new process fails.
pub fn spawn_updated_process(
    exe_path: &Path,
    backup_path: &Path,
    expected_sha256: Option<&str>,
) -> Result<(), String> {
    let backup_name = backup_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "Не удалось определить имя файла резервной копии.".to_owned())?;
    let backup_name = validate_backup_filename(backup_name)?;
    let expected_sha256 = expected_sha256
        .map(|raw| validate_sha256_hex(raw).map(str::to_ascii_lowercase))
        .transpose()?;

    let mut cmd = Command::new(exe_path);
    for arg in std::env::args_os().skip(1) {
        let is_after_update = arg == AFTER_UPDATE_ARG
            || arg.to_str().is_some_and(|s| {
                s.starts_with(AFTER_UPDATE_PREFIX)
                    || s.starts_with(AFTER_UPDATE_BACKUP_PREFIX)
                    || s.starts_with(AFTER_UPDATE_SHA256_PREFIX)
            });
        if !is_after_update {
            cmd.arg(arg);
        }
    }
    cmd.arg(format!("{AFTER_UPDATE_PREFIX}{}", std::process::id()));
    cmd.arg(format!("{AFTER_UPDATE_BACKUP_PREFIX}{backup_name}"));
    if let Some(sha) = expected_sha256 {
        cmd.arg(format!("{AFTER_UPDATE_SHA256_PREFIX}{sha}"));
    }
    cmd.spawn().map_err(|e| {
        format!(
            "Не удалось запустить обновлённый исполняемый файл {}: {e}",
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
            "# checksums\n{digest_a}  Hinekora.exe\n{digest_b} *./other-tool.exe\ninvalid short line\n"
        );
        assert_eq!(
            parse_sha256sums(&sums, "Hinekora.exe").as_deref(),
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
        assert!(err.contains("выполнен откат"), "unexpected error: {err}");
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
        assert!(rollback_after_failed_update(&exe).expect("rollback succeeds"));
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
        let sums_good = format!("{good_hex}  Hinekora.exe\n");
        let sums_bad = format!("{}  Hinekora.exe\n", "0".repeat(64));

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
                "/owner/repo/releases/download/v0.2.0/Hinekora.exe",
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
                "/owner/repo/releases/download/v0.2.1/Hinekora.exe",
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
        let exe = dir.join("Hinekora.exe");
        fs::write(&exe, b"original-v0.1.0").unwrap();

        let dl_client = build_download_client().unwrap();
        let mismatch_err =
            download_and_install_with_base(&dl_client, &base_url, "owner/repo", "v0.2.1", &exe)
                .await
                .unwrap_err();
        assert!(
            mismatch_err.contains("Несовпадение контрольной суммы SHA-256"),
            "expected mismatch error, got: {mismatch_err}"
        );
        assert_eq!(fs::read(&exe).unwrap(), b"original-v0.1.0");
        assert!(!dir.join(".Hinekora.exe.new").exists());
        assert!(
            !dir.join(format!(".Hinekora.exe.new.{}", std::process::id()))
                .exists()
        );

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

    #[test]
    fn parse_sha256sums_handles_bom_malformed_lines_and_conflicting_duplicates() {
        let digest_a = "a".repeat(64);
        let digest_a_upper = "A".repeat(64);
        let digest_b = "b".repeat(64);

        // Leading UTF-8 BOM + malformed single-token line before target must still parse.
        let bom_and_malformed = format!(
            "\u{feff}MALFORMED_SINGLE_TOKEN_LINE\n\n# comment\nshort_hex  poe2-app.exe\n{digest_a}  poe2-app.exe\n"
        );
        assert_eq!(
            parse_sha256sums(&bom_and_malformed, "poe2-app.exe").as_deref(),
            Some(digest_a.as_str())
        );

        // BOM directly preceding the target digest on line 1.
        let bom_first_line = format!("\u{feff}{digest_a_upper} *poe2-app.exe\n");
        assert_eq!(
            parse_sha256sums(&bom_first_line, "poe2-app.exe").as_deref(),
            Some(digest_a.as_str())
        );

        // Identical duplicate hashes (case-insensitive hex) are accepted.
        let same_dup = format!("{digest_a}  poe2-app.exe\n{digest_a_upper}  ./poe2-app.exe\n");
        assert_eq!(
            parse_sha256sums(&same_dup, "poe2-app.exe").as_deref(),
            Some(digest_a.as_str())
        );

        // Conflicting duplicate hashes for target asset fail closed (`None`).
        let conflict_exact = format!("{digest_a}  poe2-app.exe\n{digest_b}  poe2-app.exe\n");
        assert_eq!(parse_sha256sums(&conflict_exact, "poe2-app.exe"), None);

        // Case-variant duplicate with conflicting hash also fails closed.
        let conflict_ci = format!("{digest_a}  poe2-app.exe\n{digest_b}  POE2-APP.EXE\n");
        assert_eq!(parse_sha256sums(&conflict_ci, "poe2-app.exe"), None);
    }

    #[test]
    fn redirect_and_location_origin_validation() {
        // Location header validation: origin + repo + exact path shape.
        assert_eq!(
            parse_tag_from_location_for_repo(
                "https://github.com/Owner/Repo/releases/tag/v0.5.0",
                GITHUB_ORIGIN,
                "owner/repo"
            )
            .as_deref(),
            Some("v0.5.0")
        );
        assert_eq!(
            parse_tag_from_location_for_repo(
                "/owner/repo/releases/tag/v0.5.1",
                GITHUB_ORIGIN,
                "owner/repo"
            )
            .as_deref(),
            Some("v0.5.1")
        );
        for bad_loc in [
            "http://github.com/owner/repo/releases/tag/v0.5.0",
            "https://evil.example/owner/repo/releases/tag/v0.5.0",
            "//evil.example/owner/repo/releases/tag/v0.5.0",
            "https://user@github.com/owner/repo/releases/tag/v0.5.0",
            "https://github.com/other/repo/releases/tag/v0.5.0",
            "https://github.com/owner/repo/releases/tag/v0.5.0/extra",
            "https://github.com:8443/owner/repo/releases/tag/v0.5.0",
        ] {
            assert_eq!(
                parse_tag_from_location_for_repo(bad_loc, GITHUB_ORIGIN, "owner/repo"),
                None,
                "expected Location `{bad_loc}` to be rejected"
            );
        }

        // Download redirect URL allowlist.
        for ok_url in [
            "https://github.com/owner/repo/releases/download/v1.0.0/poe2-app.exe",
            "https://objects.githubusercontent.com/github-production-release-asset/123",
            "https://release-assets.githubusercontent.com/github-production-release-asset/123",
            "https://github-releases.githubusercontent.com/123/poe2-app.exe",
        ] {
            let parsed = reqwest::Url::parse(ok_url).unwrap();
            assert!(
                is_trusted_download_url(&parsed, None),
                "expected `{ok_url}` to be allowed"
            );
        }
        for bad_url in [
            "http://github.com/owner/repo/releases/download/v1.0.0/poe2-app.exe",
            "http://objects.githubusercontent.com/asset",
            "https://evil.example/poe2-app.exe",
            "https://objects.githubusercontent.com:8443/asset",
            "https://user@objects.githubusercontent.com/asset",
            "http://127.0.0.1:8080/poe2-app.exe",
        ] {
            let parsed = reqwest::Url::parse(bad_url).unwrap();
            assert!(
                !is_trusted_download_url(&parsed, None),
                "expected `{bad_url}` to be rejected in production mode"
            );
        }

        // Loopback HTTP allowed ONLY when matching explicit local_test_origin.
        let local_base = reqwest::Url::parse("http://127.0.0.1:18080").unwrap();
        let same_local = reqwest::Url::parse("http://127.0.0.1:18080/cdn/poe2-app.exe").unwrap();
        let other_port = reqwest::Url::parse("http://127.0.0.1:18081/cdn/poe2-app.exe").unwrap();
        let http_downgrade =
            reqwest::Url::parse("http://objects.githubusercontent.com/asset").unwrap();
        assert!(is_trusted_download_url(&same_local, Some(&local_base)));
        assert!(!is_trusted_download_url(&other_port, Some(&local_base)));
        assert!(!is_trusted_download_url(&http_downgrade, Some(&local_base)));
    }

    #[tokio::test]
    async fn download_client_blocks_untrusted_redirects_and_allows_local_test_origin() {
        fn redirect_resp(loc: &'static str) -> (StatusCode, HeaderMap) {
            let mut h = HeaderMap::new();
            h.insert(LOCATION, loc.parse().unwrap());
            (StatusCode::FOUND, h)
        }

        let payload = b"MZ-redirected-binary-payload".to_vec();
        let sums = format!("{}  Hinekora.exe\n", sha256_hex(&payload));
        let payload_clone = payload.clone();
        let sums_route = |s: String| get(move || async move { (StatusCode::OK, s) });

        let app = Router::new()
            .route(
                "/owner/repo/releases/download/v1.0.0/SHA256SUMS.txt",
                sums_route(sums.clone()),
            )
            .route(
                "/owner/repo/releases/download/v1.0.0/Hinekora.exe",
                get(|| async { redirect_resp("/cdn/Hinekora.exe") }),
            )
            .route(
                "/cdn/Hinekora.exe",
                get(move || {
                    let b = payload_clone.clone();
                    async move { (StatusCode::OK, b) }
                }),
            )
            .route(
                "/owner/repo/releases/download/v1.0.1/SHA256SUMS.txt",
                sums_route(sums.clone()),
            )
            .route(
                "/owner/repo/releases/download/v1.0.1/Hinekora.exe",
                get(|| async { redirect_resp("https://evil.example/Hinekora.exe") }),
            )
            .route(
                "/owner/repo/releases/download/v1.0.2/SHA256SUMS.txt",
                sums_route(sums),
            )
            .route(
                "/owner/repo/releases/download/v1.0.2/Hinekora.exe",
                get(|| async {
                    redirect_resp("http://objects.githubusercontent.com/Hinekora.exe")
                }),
            );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let dir = temp_test_dir("redir");
        let exe = dir.join("Hinekora.exe");
        fs::write(&exe, b"orig").unwrap();

        let prod_client = build_download_client().unwrap();
        let prod_err =
            download_and_verify_with_base(&prod_client, &base_url, "owner/repo", "v1.0.0", &exe)
                .await
                .unwrap_err();
        assert!(prod_err.contains("Не удалось загрузить"), "got: {prod_err}");

        let local_client = build_download_client_for_base(&base_url).unwrap();
        for tag in ["v1.0.1", "v1.0.2"] {
            let err =
                download_and_verify_with_base(&local_client, &base_url, "owner/repo", tag, &exe)
                    .await
                    .unwrap_err();
            assert!(err.contains("Не удалось загрузить"), "{tag}: {err}");
        }

        let staged =
            download_and_verify_with_base(&local_client, &base_url, "owner/repo", "v1.0.0", &exe)
                .await
                .expect("same-origin local redirect succeeds");
        assert_eq!(fs::read(&staged.new_path).unwrap(), payload);

        server_task.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn renamed_local_exe_downloads_canonical_asset_and_swaps_local_path() {
        assert_eq!(
            resolve_asset_name(Path::new(r"C:\Games\MyCustomTool.exe")),
            DEFAULT_ASSET_NAME
        );
        let payload = b"MZ-canonical-hinekora-binary-v0.3.0".to_vec();
        let hex = sha256_hex(&payload);
        let sums = format!("{hex}  Hinekora.exe\n");
        let payload_clone = payload.clone();

        let app = Router::new()
            .route(
                "/owner/repo/releases/download/v0.3.0/SHA256SUMS.txt",
                get(move || {
                    let s = sums.clone();
                    async move { (StatusCode::OK, s) }
                }),
            )
            .route(
                "/owner/repo/releases/download/v0.3.0/Hinekora.exe",
                get(move || {
                    let b = payload_clone.clone();
                    async move { (StatusCode::OK, b) }
                }),
            );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let base_url = format!("http://{addr}");

        let dir = temp_test_dir("renamed_exe");
        let local_exe = dir.join("MyCustomTool.exe");
        fs::write(&local_exe, b"old-custom-v0.2.0").unwrap();

        let client = build_download_client_for_base(&base_url).unwrap();
        let installed =
            download_and_install_with_base(&client, &base_url, "owner/repo", "v0.3.0", &local_exe)
                .await
                .expect("renamed exe self-update succeeds");
        assert_eq!(installed.asset_name, "Hinekora.exe");
        assert_eq!(installed.exe_path, local_exe);
        assert_eq!(
            installed.backup_path.file_name().and_then(|n| n.to_str()),
            Some(".MyCustomTool.exe.old")
        );
        assert_eq!(fs::read(&local_exe).unwrap(), payload);
        assert_eq!(
            fs::read(&installed.backup_path).unwrap(),
            b"old-custom-v0.2.0"
        );

        server_task.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn exact_backup_rollback_handles_non_monotonic_old_files_and_rejects_traversal() {
        let dir = temp_test_dir("exact_rb");
        let exe = dir.join("poe2-app.exe");
        let exact_backup = dir.join(".poe2-app.exe.old");
        let stale_higher_backup = dir.join(".poe2-app.exe.old.5");

        fs::write(&exe, b"broken-v4").unwrap();
        fs::write(&exact_backup, b"actual-previous-v3").unwrap();
        fs::write(&stale_higher_backup, b"stale-ancient-v1").unwrap();

        // Reject path traversal & non-backup filenames.
        for bad in [
            "",
            ".",
            "..",
            "../.poe2-app.exe.old",
            "..\\.poe2-app.exe.old",
            "C:.poe2-app.exe.old",
            "other.exe",
        ] {
            assert!(
                rollback_after_failed_update_with_backup(&exe, Some(bad), None).is_err(),
                "expected `{bad}` to be rejected"
            );
        }
        assert_eq!(fs::read(&exe).unwrap(), b"broken-v4");

        // Exact backup restores `.poe2-app.exe.old` ("actual-previous-v3") even though `.old.5` exists!
        assert!(
            rollback_after_failed_update_with_backup(&exe, Some(".poe2-app.exe.old"), None)
                .expect("exact backup rollback succeeds")
        );
        assert!(!exact_backup.exists());
        assert_eq!(fs::read(&exe).unwrap(), b"actual-previous-v3");
        assert_eq!(fs::read(&stale_higher_backup).unwrap(), b"stale-ancient-v1");
        assert_eq!(
            fs::read(dir.join(".poe2-app.exe.failed")).unwrap(),
            b"broken-v4"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn update_exe_lock_blocks_concurrent_acquisition_and_cleanup_handles_pid_staging_and_lock() {
        let dir = temp_test_dir("exe_lock");
        let exe = dir.join("Hinekora.exe");
        fs::write(&exe, b"binary-v1").unwrap();

        let lock1 = UpdateExeLock::acquire(&exe).expect("first lock acquisition succeeds");
        assert_eq!(lock1.path(), dir.join(".Hinekora.exe.update.lock"));

        // Second acquisition on the same EXE path must fail with Busy while held.
        let err = UpdateExeLock::acquire(&exe).expect_err("second lock must fail while held");
        assert!(
            matches!(err, UpdateLockError::Busy(_)),
            "expected Busy lock error, got: {err:?}"
        );

        // Staged PID-unique `.new.<pid>`, `.old`, and lock file must NOT be deleted while held.
        let staged_pid = dir.join(".Hinekora.exe.new.4242");
        let staged_legacy = dir.join(".Hinekora.exe.new");
        let old_backup = dir.join(".Hinekora.exe.old");
        fs::write(&staged_pid, b"in-flight-download").unwrap();
        fs::write(&staged_legacy, b"legacy-leftover").unwrap();
        fs::write(&old_backup, b"previous-binary").unwrap();
        assert_eq!(cleanup_old_binaries(&exe), 0);
        assert!(staged_pid.is_file());
        assert!(old_backup.is_file());
        assert!(lock1.path().is_file());

        // Dropping the first lock allows immediate re-acquisition.
        drop(lock1);
        let lock2 = UpdateExeLock::acquire(&exe).expect("re-acquisition succeeds after drop");
        drop(lock2);

        // Once unlocked, cleanup removes `.new.<pid>`, `.new`, and `.old` while keeping exe and
        // the persistent `.update.lock` file intact and re-lockable.
        let removed = cleanup_old_binaries(&exe);
        assert_eq!(removed, 3);
        assert!(exe.is_file());
        assert!(!staged_pid.exists());
        assert!(!staged_legacy.exists());
        assert!(!old_backup.exists());
        let lock_path = dir.join(".Hinekora.exe.update.lock");
        assert!(lock_path.is_file());
        let lock3 = UpdateExeLock::acquire(&exe).expect("persistent lock remains lockable");
        drop(lock3);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn deferred_rollback_respects_exe_lock_and_expected_sha256() {
        let v2_bytes = b"broken-v2-binary";
        let v2_sha = sha256_hex(v2_bytes);
        assert_eq!(validate_sha256_hex(&v2_sha).unwrap(), v2_sha);
        assert_eq!(
            validate_sha256_hex(&v2_sha.to_ascii_uppercase()).unwrap(),
            v2_sha.to_ascii_uppercase()
        );
        for bad in ["", "abc", &"z".repeat(64), &format!("{v2_sha}0")] {
            assert!(
                validate_sha256_hex(bad).is_err(),
                "expected `{bad}` invalid"
            );
        }

        let dir = temp_test_dir("deferred_rb_guard");
        let exe = dir.join("Hinekora.exe");
        let backup = dir.join(".Hinekora.exe.old");
        fs::write(&exe, v2_bytes).unwrap();
        fs::write(&backup, b"good-v1-binary").unwrap();

        // 1. Refuses rollback cleanly while UpdateExeLock is held by another updater.
        let lock = UpdateExeLock::acquire(&exe).expect("acquire lock");
        assert!(
            !rollback_after_failed_update_with_backup(
                &exe,
                Some(".Hinekora.exe.old"),
                Some(&v2_sha),
            )
            .expect("busy lock returns Ok(false)")
        );
        assert_eq!(fs::read(&exe).unwrap(), v2_bytes);
        assert!(backup.is_file());
        drop(lock);

        // 2. Aborts cleanly and preserves newer binary when on-disk SHA-256 no longer matches.
        let v3_bytes = b"newer-v3-binary-installed-by-peer";
        fs::write(&exe, v3_bytes).unwrap();
        assert!(
            !rollback_after_failed_update_with_backup(
                &exe,
                Some(".Hinekora.exe.old"),
                Some(&v2_sha),
            )
            .expect("sha mismatch returns Ok(false)")
        );
        assert_eq!(fs::read(&exe).unwrap(), v3_bytes);
        assert!(backup.is_file());
        assert!(!dir.join(".Hinekora.exe.failed").exists());

        // 3. Succeeds and restores backup when lock is free and SHA-256 matches (case-insensitive).
        fs::write(&exe, v2_bytes).unwrap();
        assert!(
            rollback_after_failed_update_with_backup(
                &exe,
                Some(".Hinekora.exe.old"),
                Some(&v2_sha.to_ascii_uppercase()),
            )
            .expect("matching sha rollback succeeds")
        );
        assert_eq!(fs::read(&exe).unwrap(), b"good-v1-binary");
        assert_eq!(
            fs::read(dir.join(".Hinekora.exe.failed")).unwrap(),
            v2_bytes
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
