use std::collections::BTreeMap;
use std::env;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::error::AppError;

pub const DATA_DIR_ENV: &str = "POE2_CRAFT_DATA_DIR";
pub const LOCK_FILENAME: &str = "poe2-craft.lock";

/// Resolves the portable data directory strictly relative to the binary directory
/// (never `%APPDATA%`, `%LOCALAPPDATA%`, `Documents`, or the Registry), honoring
/// explicit CLI `--data-dir` or `POE2_CRAFT_DATA_DIR` overrides for dev/tests.
///
/// # Errors
/// Returns an error if `current_exe()` cannot be resolved or the directory cannot be created.
pub fn resolve_data_dir(cli_override: Option<&Path>) -> Result<PathBuf, AppError> {
    let dir = if let Some(p) = cli_override {
        p.to_path_buf()
    } else if let Ok(raw) = env::var(DATA_DIR_ENV)
        && !raw.trim().is_empty()
    {
        PathBuf::from(raw.trim())
    } else {
        let exe = env::current_exe()?;
        let parent = exe.parent().ok_or_else(|| {
            AppError::Internal("unable to determine parent directory of executable".to_owned())
        })?;
        parent.join("data")
    };

    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// OS-kernel-enforced single-instance lock scoped to `<data_dir>/poe2-craft.lock`.
///
/// The underlying file handle stays open for the lifetime of this guard and is NOT deleted on drop
/// to avoid Windows delete/recreate races between consecutive launches.
pub struct InstanceLock {
    _file: File,
    path: PathBuf,
}

impl InstanceLock {
    /// Acquires an exclusive non-blocking lock on `<data_dir>/poe2-craft.lock`.
    ///
    /// # Errors
    /// Returns [`AppError::AlreadyRunning`] if another instance currently holds the lock.
    pub fn acquire(data_dir: &Path) -> Result<Self, AppError> {
        fs::create_dir_all(data_dir)?;
        let path = data_dir.join(LOCK_FILENAME);
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;

        match file.try_lock() {
            Ok(()) => {
                // Rewrite PID through the same locked handle for diagnostics.
                let _ = file.set_len(0);
                let _ = file.seek(SeekFrom::Start(0));
                let _ = writeln!(file, "pid={}", std::process::id());
                let _ = file.flush();
                Ok(Self { _file: file, path })
            }
            Err(TryLockError::WouldBlock) => {
                Err(AppError::AlreadyRunning(path.display().to_string()))
            }
            Err(TryLockError::Error(err)) => Err(AppError::Io(err)),
        }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Generates a cryptographically random 256-bit session token encoded as 64 lowercase hex chars.
///
/// # Errors
/// Returns [`AppError::Internal`] if the OS CSPRNG fails.
pub fn generate_session_token() -> Result<String, AppError> {
    use std::fmt::Write as _;
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|e| AppError::Internal(format!("OS CSPRNG failure: {e}")))?;
    let mut hex = String::with_capacity(64);
    for b in bytes {
        let _ = write!(hex, "{b:02x}");
    }
    Ok(hex)
}

/// Constant-time equality comparison for ASCII/UTF-8 secret tokens.
#[must_use]
pub fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0
}

/// Validates a flat game asset filename against a strict allowlist (blocks path traversal,
/// subdirectories, null bytes, leading dots, and disallowed extensions).
#[must_use]
pub fn validate_asset_filename(name: &str, allowed_exts: &[&str]) -> bool {
    if name.is_empty()
        || name.len() > 200
        || name.starts_with('.')
        || name.contains("..")
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
    {
        return false;
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return false;
    }
    let Some(ext) = Path::new(name).extension().and_then(|e| e.to_str()) else {
        return false;
    };
    allowed_exts
        .iter()
        .any(|allowed| ext.eq_ignore_ascii_case(allowed))
}

/// Read-only probe for standard Steam `Path of Exile 2` install locations (zero Registry access).
#[must_use]
pub fn detect_steam_poe2_dir() -> Option<PathBuf> {
    let candidates = [
        r"D:\Steam\steamapps\common\Path of Exile 2",
        r"C:\Program Files (x86)\Steam\steamapps\common\Path of Exile 2",
        r"C:\Program Files\Steam\steamapps\common\Path of Exile 2",
        r"E:\Steam\steamapps\common\Path of Exile 2",
        r"E:\SteamLibrary\steamapps\common\Path of Exile 2",
        r"D:\SteamLibrary\steamapps\common\Path of Exile 2",
    ];
    for c in candidates {
        let p = PathBuf::from(c);
        if p.join("Bundles2").join("_.index.bin").is_file() {
            return Some(p);
        }
    }
    None
}

/// Lists sorted allowed asset filenames inside `<data_dir>/assets/<subdir>/`.
#[must_use]
pub fn list_extracted_assets(data_dir: &Path, subdir: &str, allowed_exts: &[&str]) -> Vec<String> {
    let dir = data_dir.join("assets").join(subdir);
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for entry in entries.flatten() {
        if let Some(name) = entry.file_name().to_str()
            && validate_asset_filename(name, allowed_exts)
            && entry.path().is_file()
        {
            names.push(name.to_owned());
        }
    }
    names.sort();
    names
}

/// Lists curated `PoE` 2 UI frame/separator assets present in `<data_dir>/assets/ui/`,
/// returning a deterministic `role -> filename` map strictly filtered against known roles.
#[must_use]
pub fn list_extracted_ui_assets(data_dir: &Path) -> BTreeMap<String, String> {
    let dir = data_dir.join("assets").join("ui");
    let mut out = BTreeMap::new();
    for spec in poe2_data::UI_ASSET_SPECS {
        if validate_asset_filename(spec.filename, &["png"]) && dir.join(spec.filename).is_file() {
            out.insert(spec.role.to_owned(), spec.filename.to_owned());
        }
    }
    out
}
