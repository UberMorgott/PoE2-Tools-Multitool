use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{BufWriter, Cursor, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use image_dds::{
    ImageFormat, Surface,
    ddsfile::{AlphaMode, Dds},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::bundles::BundleIndex;
use crate::dat64::CatalogData;
use crate::error::{DataError, Result};

const MAX_ICON_DIMENSION: u32 = 4096;
static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// All 19 supported craftable `PoE` 2 item class IDs verified against live `ItemClasses.datc64`.
pub const CRAFTABLE_ITEM_CLASSES: &[&str] = &[
    "Wand",
    "Staff",
    "Sceptre",
    "Focus",
    "Ring",
    "Amulet",
    "Belt",
    "Bow",
    "Crossbow",
    "Warstaff",
    "Helmet",
    "Body Armour",
    "Gloves",
    "Boots",
    "Quiver",
    // PoE 2 1.0.0.1 split the former `Shield` class into these four.
    "TowerShield",
    "CrestShield",
    "Targe",
    "Buckler",
];

/// Returns `true` iff `item_class_id` is one of the 19 supported craftable `PoE` 2 item classes
/// (or the pre-1.0.0.1 legacy `"Shield"` synonym retained for existing SQLite snapshots).
#[must_use]
pub fn is_craftable_item_class(item_class_id: &str) -> bool {
    CRAFTABLE_ITEM_CLASSES
        .iter()
        .any(|&c| c.eq_ignore_ascii_case(item_class_id))
        || item_class_id.eq_ignore_ascii_case("Shield")
}

/// Returns `true` iff `base` is a real craftable (non-unique, non-quest) `PoE` 2 base item
/// belonging to one of [`CRAFTABLE_ITEM_CLASSES`].
#[must_use]
pub fn is_craftable_base_item(base: &crate::dat64::BaseItemRecord) -> bool {
    if !is_craftable_item_class(&base.item_class_id) {
        return false;
    }
    if base.name_en.trim().is_empty() {
        return false;
    }
    let lower_id = base.id.to_ascii_lowercase();
    if lower_id.contains("unique")
        || lower_id.contains("quest")
        || lower_id.contains("royale")
        || lower_id.contains("demo")
        || lower_id.contains("test")
    {
        return false;
    }
    !base
        .tags
        .iter()
        .any(|t| t == "unmodifiable" || t == "quest_item")
}

/// Specification of a curated `PoE` 2 UI frame / separator texture extracted from `Bundles2`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct UiAssetSpec {
    pub role: &'static str,
    pub filename: &'static str,
    pub candidate_paths: &'static [&'static str],
}

/// Curated set of 12 crisp `PoE` 2 item tooltip header & separator textures (4K preferred, SD fallback).
pub const UI_ASSET_SPECS: &[UiAssetSpec] = &[
    UiAssetSpec {
        role: "rare_header_left",
        filename: "rare_header_left.png",
        candidate_paths: &[
            "art/textures/interface/2d/2dart/uiimages/ingame/4k/itemsheaderrareleft.dds",
            "art/textures/interface/2d/2dart/uiimages/ingame/itemsheaderrareleft.dds",
        ],
    },
    UiAssetSpec {
        role: "rare_header_mid",
        filename: "rare_header_mid.png",
        candidate_paths: &[
            "art/textures/interface/2d/2dart/uiimages/ingame/4k/itemsheaderraremiddle.dds",
            "art/textures/interface/2d/2dart/uiimages/ingame/itemsheaderraremiddle.dds",
        ],
    },
    UiAssetSpec {
        role: "rare_header_right",
        filename: "rare_header_right.png",
        candidate_paths: &[
            "art/textures/interface/2d/2dart/uiimages/ingame/4k/itemsheaderrareright.dds",
            "art/textures/interface/2d/2dart/uiimages/ingame/itemsheaderrareright.dds",
        ],
    },
    UiAssetSpec {
        role: "rare_separator",
        filename: "rare_separator.png",
        candidate_paths: &[
            "art/textures/interface/2d/2dart/uiimages/ingame/4k/itemsseparatorrare.dds",
            "art/textures/interface/2d/2dart/uiimages/ingame/itemsseparatorrare.dds",
        ],
    },
    UiAssetSpec {
        role: "normal_header_left",
        filename: "normal_header_left.png",
        candidate_paths: &[
            "art/textures/interface/2d/2dart/uiimages/ingame/4k/itemsheaderdoublenormalleft.dds",
            "art/textures/interface/2d/2dart/uiimages/ingame/itemsheaderdoublenormalleft.dds",
        ],
    },
    UiAssetSpec {
        role: "normal_header_mid",
        filename: "normal_header_mid.png",
        candidate_paths: &[
            "art/textures/interface/2d/2dart/uiimages/ingame/4k/itemsheaderdoublenormalmiddle.dds",
            "art/textures/interface/2d/2dart/uiimages/ingame/itemsheaderdoublenormalmiddle.dds",
        ],
    },
    UiAssetSpec {
        role: "normal_header_right",
        filename: "normal_header_right.png",
        candidate_paths: &[
            "art/textures/interface/2d/2dart/uiimages/ingame/4k/itemsheaderdoublenormalright.dds",
            "art/textures/interface/2d/2dart/uiimages/ingame/itemsheaderdoublenormalright.dds",
        ],
    },
    UiAssetSpec {
        role: "normal_separator",
        filename: "normal_separator.png",
        candidate_paths: &[
            "art/textures/interface/2d/2dart/uiimages/ingame/4k/itemsseparatorwhite.dds",
            "art/textures/interface/2d/2dart/uiimages/ingame/itemsseparatorwhite.dds",
        ],
    },
    UiAssetSpec {
        role: "magic_header_left",
        filename: "magic_header_left.png",
        candidate_paths: &[
            "art/textures/interface/2d/2dart/uiimages/ingame/4k/itemsheadermagicleft.dds",
            "art/textures/interface/2d/2dart/uiimages/ingame/itemsheadermagicleft.dds",
        ],
    },
    UiAssetSpec {
        role: "magic_header_mid",
        filename: "magic_header_mid.png",
        candidate_paths: &[
            "art/textures/interface/2d/2dart/uiimages/ingame/4k/itemsheadermagicmiddle.dds",
            "art/textures/interface/2d/2dart/uiimages/ingame/itemsheadermagicmiddle.dds",
        ],
    },
    UiAssetSpec {
        role: "magic_header_right",
        filename: "magic_header_right.png",
        candidate_paths: &[
            "art/textures/interface/2d/2dart/uiimages/ingame/4k/itemsheadermagicright.dds",
            "art/textures/interface/2d/2dart/uiimages/ingame/itemsheadermagicright.dds",
        ],
    },
    UiAssetSpec {
        role: "magic_separator",
        filename: "magic_separator.png",
        candidate_paths: &[
            "art/textures/interface/2d/2dart/uiimages/ingame/4k/itemsseparatormagic.dds",
            "art/textures/interface/2d/2dart/uiimages/ingame/itemsseparatormagic.dds",
        ],
    },
];

/// Summary of extracted local font, PNG icon, and UI frame assets under `<data_dir>/assets/`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct AssetExtractReport {
    pub fonts_extracted: usize,
    pub font_files: Vec<String>,
    pub icons_extracted: usize,
    pub icons_skipped: usize,
    pub icon_files: Vec<String>,
    #[serde(default)]
    pub ui_extracted: usize,
    #[serde(default)]
    pub ui_assets: BTreeMap<String, String>,
}

fn short_path_hash(normalized_path: &str) -> String {
    use std::fmt::Write as _;
    let digest = Sha256::digest(normalized_path.as_bytes());
    let mut hex = String::with_capacity(12);
    for &b in &digest[..6] {
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

/// Converts a game virtual `.dds` path into a collision-free, deterministic, flat `.png`
/// filename with zero path-traversal characters.
#[must_use]
pub fn dds_path_to_png_filename(dds_virtual_path: &str) -> String {
    let norm = BundleIndex::normalize_path(dds_virtual_path);
    let canonical = norm
        .strip_suffix(".dds.header")
        .or_else(|| norm.strip_suffix(".dds"))
        .unwrap_or(&norm);
    let base = canonical.rsplit('/').next().unwrap_or("icon");
    let mut stem = String::with_capacity(base.len());
    for ch in base.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            stem.push(ch);
        } else {
            stem.push('_');
        }
    }
    if stem.is_empty() {
        stem.push_str("icon");
    }
    let hash = short_path_hash(canonical);
    format!("{stem}_{hash}.png")
}

/// Sanitizes a font filename from a virtual path with a deterministic hash suffix so fonts
/// sharing a basename across folders never collide.
fn safe_font_filename(virtual_path: &str) -> Option<String> {
    let norm = BundleIndex::normalize_path(virtual_path);
    let base = norm.rsplit('/').next()?;
    if base.is_empty() || base.contains("..") || base.starts_with('.') {
        return None;
    }
    let ext = Path::new(base).extension()?.to_str()?;
    if !ext.eq_ignore_ascii_case("ttf") && !ext.eq_ignore_ascii_case("otf") {
        return None;
    }
    let raw_stem = Path::new(base).file_stem()?.to_str()?;
    let clean_stem: String = raw_stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if clean_stem.is_empty() {
        return None;
    }
    let hash = short_path_hash(&norm);
    Some(format!("{clean_stem}_{hash}.{}", ext.to_ascii_lowercase()))
}

/// Normalizes a `DDSFile` entry into a full `.dds` virtual path (never `.dds.header`).
#[must_use]
fn normalize_full_dds_path(raw: &str) -> Option<String> {
    let norm = BundleIndex::normalize_path(raw);
    if norm.is_empty() {
        return None;
    }
    if let Some(stripped) = norm.strip_suffix(".dds.header") {
        Some(format!("{stripped}.dds"))
    } else if Path::new(&norm)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("dds"))
    {
        Some(norm)
    } else {
        Some(format!("{norm}.dds"))
    }
}

/// Converts premultiplied RGBA8 pixels in-place to straight alpha required by PNG.
pub(crate) fn unpremultiply_rgba8(rgba: &mut [u8]) {
    for px in rgba.as_chunks_mut::<4>().0 {
        let a = u16::from(px[3]);
        if a == 0 {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
        } else if a < 255 {
            for ch in &mut px[..3] {
                let unpremul = (u16::from(*ch) * 255 + a / 2) / a;
                *ch = unpremul.min(255) as u8;
            }
        }
    }
}

/// Decodes mipmap 0, layer 0 of a 2D DDS texture into `(width, height, is_srgb, rgba8_bytes)`,
/// converting DX10 `PreMultiplied` alpha to straight alpha for PNG compatibility.
///
/// # Errors
/// Returns [`DataError::DdsDecode`] if the DDS header, surface, or dimensions are invalid.
pub fn decode_dds_to_rgba8(
    dds_bytes: &[u8],
    virtual_path: &str,
) -> Result<(u32, u32, bool, Vec<u8>)> {
    let mut cursor = Cursor::new(dds_bytes);
    let dds = Dds::read(&mut cursor).map_err(|e| DataError::DdsDecode {
        path: virtual_path.to_owned(),
        message: format!("invalid DDS header: {e}"),
    })?;
    let is_premultiplied = dds
        .header10
        .as_ref()
        .is_some_and(|h| h.alpha_mode == AlphaMode::PreMultiplied);

    let surface = Surface::from_dds(&dds).map_err(|e| DataError::DdsDecode {
        path: virtual_path.to_owned(),
        message: format!("unsupported DDS surface: {e}"),
    })?;

    if surface.width == 0
        || surface.height == 0
        || surface.width > MAX_ICON_DIMENSION
        || surface.height > MAX_ICON_DIMENSION
    {
        return Err(DataError::DdsDecode {
            path: virtual_path.to_owned(),
            message: format!(
                "icon dimensions {}x{} outside allowed 1..={MAX_ICON_DIMENSION}",
                surface.width, surface.height
            ),
        });
    }
    if surface.depth != 1 {
        return Err(DataError::DdsDecode {
            path: virtual_path.to_owned(),
            message: format!("expected 2D texture (depth=1), got depth={}", surface.depth),
        });
    }

    let is_srgb = matches!(
        surface.image_format,
        ImageFormat::Rgba8UnormSrgb
            | ImageFormat::Bgra8UnormSrgb
            | ImageFormat::BC1RgbaUnormSrgb
            | ImageFormat::BC2RgbaUnormSrgb
            | ImageFormat::BC3RgbaUnormSrgb
            | ImageFormat::BC7RgbaUnormSrgb
    );

    let mut decoded = surface
        .decode_layers_mipmaps_rgba8(0..1, 0..1)
        .map_err(|e| DataError::DdsDecode {
            path: virtual_path.to_owned(),
            message: format!("decode_layers_mipmaps_rgba8 failed: {e}"),
        })?;

    if is_premultiplied {
        unpremultiply_rgba8(&mut decoded.data);
    }

    Ok((decoded.width, decoded.height, is_srgb, decoded.data))
}

/// Encodes straight-alpha RGBA8 pixels into PNG bytes (preserving sRGB intent when flagged).
///
/// # Errors
/// Returns [`DataError::PngEncode`] if dimensions overflow or PNG encoding fails.
pub fn encode_rgba8_to_png(
    width: u32,
    height: u32,
    is_srgb: bool,
    rgba8: &[u8],
    virtual_path: &str,
) -> Result<Vec<u8>> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| DataError::PngEncode {
            path: virtual_path.to_owned(),
            message: "pixel buffer size overflow".to_owned(),
        })?;
    if rgba8.len() != expected {
        return Err(DataError::PngEncode {
            path: virtual_path.to_owned(),
            message: format!(
                "RGBA8 length mismatch: got {} B, expected {expected} B",
                rgba8.len()
            ),
        });
    }

    let mut png_bytes = Vec::with_capacity(rgba8.len() / 2);
    {
        let mut encoder = png::Encoder::new(&mut png_bytes, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        if is_srgb {
            encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
        }
        let mut writer = encoder.write_header().map_err(|e| DataError::PngEncode {
            path: virtual_path.to_owned(),
            message: e.to_string(),
        })?;
        writer
            .write_image_data(rgba8)
            .map_err(|e| DataError::PngEncode {
                path: virtual_path.to_owned(),
                message: e.to_string(),
            })?;
    }
    Ok(png_bytes)
}

/// Guard that deletes a temporary sibling file if atomic publish fails or unwinds.
struct TempCleanupGuard {
    path: PathBuf,
    armed: bool,
}

impl TempCleanupGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempCleanupGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Atomically writes `bytes` to `dest` via a process- and thread-unique sibling temporary file
/// created with `create_new(true)` and automatic cleanup on any failure.
fn write_file_atomic(dest: &Path, bytes: &[u8]) -> Result<()> {
    let base = dest.file_name().and_then(|n| n.to_str()).unwrap_or("asset");
    let pid = std::process::id();
    let mut attempt = 0u32;
    let (file, tmp_path) = loop {
        let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(".{base}.{pid}.{seq}.tmp");
        let candidate = dest.with_file_name(tmp_name);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(f) => break (f, candidate),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt < 16 => {
                attempt += 1;
            }
            Err(e) => return Err(DataError::io(&candidate, e)),
        }
    };

    let mut guard = TempCleanupGuard::new(tmp_path.clone());
    {
        let mut writer = BufWriter::new(file);
        writer
            .write_all(bytes)
            .map_err(|e| DataError::io(&tmp_path, e))?;
        writer.flush().map_err(|e| DataError::io(&tmp_path, e))?;
    }
    fs::rename(&tmp_path, dest).map_err(|e| DataError::io(dest, e))?;
    guard.disarm();
    Ok(())
}

/// Collects crafting-relevant icon `.dds` paths from `catalog` (currencies, tiered currencies,
/// omens, essences, abyssal/desecration bones, and wands).
#[must_use]
pub fn collect_crafting_icon_dds_paths(catalog: &CatalogData) -> Vec<String> {
    let mut set = BTreeSet::new();

    for c in &catalog.currencies {
        let lower_id = c.base_item_id.to_ascii_lowercase();
        let lower_name = c.name_en.to_ascii_lowercase();
        if (lower_id.contains("/currency/")
            || lower_name.contains("orb")
            || lower_name.contains("essence")
            || lower_name.contains("omen")
            || lower_name.contains("bone")
            || lower_name.contains("jawbone")
            || lower_name.contains("rib")
            || lower_name.contains("collarbone")
            || lower_name.contains("fractur")
            || lower_name.contains("annul")
            || lower_name.contains("exalt")
            || lower_name.contains("chaos")
            || lower_name.contains("divine")
            || lower_name.contains("regal")
            || lower_name.contains("alchem")
            || lower_name.contains("transmut")
            || lower_name.contains("augment")
            || lower_name.contains("hinekora")
            || lower_name.contains("blessed")
            || lower_name.contains("catalyst"))
            && let Some(ref dds) = c.dds_icon
            && let Some(norm) = normalize_full_dds_path(dds)
        {
            set.insert(norm);
        }
    }

    for o in &catalog.omens {
        if let Some(ref dds) = o.dds_icon
            && let Some(norm) = normalize_full_dds_path(dds)
        {
            set.insert(norm);
        }
    }

    for e in &catalog.essences {
        if let Some(ref dds) = e.dds_icon
            && let Some(norm) = normalize_full_dds_path(dds)
        {
            set.insert(norm);
        }
    }

    for b in &catalog.base_items {
        if (is_craftable_base_item(b) || b.tags.iter().any(|t| t == "wand"))
            && !b.id.to_ascii_lowercase().contains("unique")
            && let Some(ref dds) = b.dds_icon
            && let Some(norm) = normalize_full_dds_path(dds)
        {
            set.insert(norm);
        }
    }

    set.into_iter().collect()
}

/// Extracts game UI fonts (`.ttf`/`.otf`) present in `index` into `<data_dir>/assets/fonts/`.
/// Dangling `path_rep` entries absent from the file table are safely skipped.
///
/// # Errors
/// Returns an error if directory creation, bundle extraction, or atomic file writing fails.
pub fn extract_game_fonts(
    index: &BundleIndex,
    data_dir: &Path,
    preferred_only: bool,
) -> Result<Vec<String>> {
    let fonts_dir = data_dir.join("assets").join("fonts");
    fs::create_dir_all(&fonts_dir).map_err(|e| DataError::io(&fonts_dir, e))?;

    let font_paths: Vec<String> = index
        .list_paths(|p| {
            let is_font = Path::new(p).extension().is_some_and(|ext| {
                ext.eq_ignore_ascii_case("ttf") || ext.eq_ignore_ascii_case("otf")
            });
            if !is_font {
                return false;
            }
            let lower = p.to_ascii_lowercase();
            if preferred_only {
                lower.contains("fontin")
                    || lower.contains("optimusprinceps")
                    || lower.contains("frizquadrata")
                    || lower.contains("kanit")
            } else {
                true
            }
        })?
        .into_iter()
        .filter(|p| index.find_file(p).is_some())
        .collect();

    if font_paths.is_empty() {
        return Ok(Vec::new());
    }

    let path_refs: Vec<&str> = font_paths.iter().map(String::as_str).collect();
    let extracted = index.extract_files(&path_refs)?;
    let mut written = Vec::with_capacity(extracted.len());
    for (vpath, bytes) in extracted {
        let Some(filename) = safe_font_filename(&vpath) else {
            continue;
        };
        let dest = fonts_dir.join(&filename);
        write_file_atomic(&dest, &bytes)?;
        written.push(filename);
    }
    Ok(written)
}

/// Selectively extracts `.dds` icons from `index`, decodes mip 0 to RGBA8, and writes
/// PNG files into `<data_dir>/assets/icons/`.
///
/// # Errors
/// Returns an error if directory creation, bundle extraction, or file writing fails.
pub fn extract_icons_to_png(
    index: &BundleIndex,
    dds_paths: &[String],
    data_dir: &Path,
) -> Result<(Vec<String>, usize)> {
    let icons_dir = data_dir.join("assets").join("icons");
    fs::create_dir_all(&icons_dir).map_err(|e| DataError::io(&icons_dir, e))?;

    let mut present: Vec<String> = Vec::new();
    let mut skipped = 0usize;
    for p in dds_paths {
        let Some(norm) = normalize_full_dds_path(p) else {
            skipped += 1;
            continue;
        };
        if index.find_file(&norm).is_some() {
            present.push(norm);
        } else {
            skipped += 1;
        }
    }

    if present.is_empty() {
        return Ok((Vec::new(), skipped));
    }

    let path_refs: Vec<&str> = present.iter().map(String::as_str).collect();
    let extracted = index.extract_files(&path_refs)?;
    let mut written = Vec::with_capacity(extracted.len());

    for (vpath, dds_bytes) in extracted {
        match decode_dds_to_rgba8(&dds_bytes, &vpath)
            .and_then(|(w, h, srgb, rgba)| encode_rgba8_to_png(w, h, srgb, &rgba, &vpath))
        {
            Ok(png_bytes) => {
                let filename = dds_path_to_png_filename(&vpath);
                let dest: PathBuf = icons_dir.join(&filename);
                write_file_atomic(&dest, &png_bytes)?;
                written.push(filename);
            }
            Err(_) => {
                skipped += 1;
            }
        }
    }

    Ok((written, skipped))
}

/// Trims outer transparent atlas padding (alpha `<= 8`) from `PoE` 2 UI header slices so
/// `repeat-x` middle strips and left/right caps align seamlessly with zero vertical or bottom gaps.
/// When `trim_dark_edge_cols` is `true` (used for `*_header_mid` strips), outer columns whose
/// pixels are all transparent or near-black (`r,g,b <= 8`) are also trimmed so repeating tiles
/// never produce vertical black seam lines.
#[must_use]
pub fn trim_ui_header_padding(
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    trim_dark_edge_cols: bool,
) -> (u32, u32, Vec<u8>) {
    let w = width as usize;
    let h = height as usize;
    let Some(expected) = w.checked_mul(h).and_then(|px| px.checked_mul(4)) else {
        return (width, height, rgba);
    };
    if w == 0 || h == 0 || rgba.len() != expected {
        return (width, height, rgba);
    }

    let is_row_empty = |y: usize| -> bool {
        let row_start = y * w * 4;
        (0..w).all(|x| rgba[row_start + x * 4 + 3] <= 8)
    };

    let mut top = 0usize;
    while top < h && is_row_empty(top) {
        top += 1;
    }
    let mut bottom = h;
    while bottom > top && is_row_empty(bottom - 1) {
        bottom -= 1;
    }
    if top >= bottom {
        return (width, height, rgba);
    }

    let is_col_padding = |x: usize| -> bool {
        (top..bottom).all(|y| {
            let idx = (y * w + x) * 4;
            let a = rgba[idx + 3];
            if a <= 8 {
                return true;
            }
            trim_dark_edge_cols && rgba[idx] <= 8 && rgba[idx + 1] <= 8 && rgba[idx + 2] <= 8
        })
    };

    let mut left = 0usize;
    while left < w && is_col_padding(left) {
        left += 1;
    }
    let mut right = w;
    while right > left && is_col_padding(right - 1) {
        right -= 1;
    }
    if left >= right {
        return (width, height, rgba);
    }

    if left == 0 && right == w && top == 0 && bottom == h {
        return (width, height, rgba);
    }

    let new_w = right - left;
    let new_h = bottom - top;
    let mut cropped = Vec::with_capacity(new_w * new_h * 4);
    for y in top..bottom {
        let row_start = (y * w + left) * 4;
        let row_end = (y * w + right) * 4;
        cropped.extend_from_slice(&rgba[row_start..row_end]);
    }
    (new_w as u32, new_h as u32, cropped)
}

/// Extracts curated `PoE` 2 UI tooltip header and separator `.dds` textures into
/// `<data_dir>/assets/ui/<role>.png`, returning a map of `role -> filename`.
///
/// # Errors
/// Returns an error if directory creation, bundle extraction, or atomic file writing fails.
pub fn extract_ui_textures(
    index: &BundleIndex,
    data_dir: &Path,
) -> Result<BTreeMap<String, String>> {
    let ui_dir = data_dir.join("assets").join("ui");
    fs::create_dir_all(&ui_dir).map_err(|e| DataError::io(&ui_dir, e))?;

    let mut chosen: Vec<(&UiAssetSpec, String)> = Vec::with_capacity(UI_ASSET_SPECS.len());
    let mut path_to_spec: BTreeMap<String, &UiAssetSpec> = BTreeMap::new();
    for spec in UI_ASSET_SPECS {
        if let Some(&cand) = spec
            .candidate_paths
            .iter()
            .find(|p| index.find_file(p).is_some())
        {
            let norm = BundleIndex::normalize_path(cand);
            path_to_spec.insert(norm.clone(), spec);
            chosen.push((spec, norm));
        }
    }

    let mut written = BTreeMap::new();
    if !chosen.is_empty() {
        let path_refs: Vec<&str> = chosen.iter().map(|(_, p)| p.as_str()).collect();
        let extracted = index.extract_files(&path_refs)?;

        for (vpath, dds_bytes) in extracted {
            let norm = BundleIndex::normalize_path(&vpath);
            let Some(&spec) = path_to_spec.get(&norm) else {
                continue;
            };
            let is_header = spec.role.ends_with("_header_left")
                || spec.role.ends_with("_header_mid")
                || spec.role.ends_with("_header_right");
            let is_header_mid = spec.role.ends_with("_header_mid");
            if let Ok(png_bytes) =
                decode_dds_to_rgba8(&dds_bytes, &vpath).and_then(|(w, h, srgb, rgba)| {
                    let (w, h, rgba) = if is_header {
                        trim_ui_header_padding(w, h, rgba, is_header_mid)
                    } else {
                        (w, h, rgba)
                    };
                    encode_rgba8_to_png(w, h, srgb, &rgba, &vpath)
                })
            {
                let dest = ui_dir.join(spec.filename);
                write_file_atomic(&dest, &png_bytes)?;
                written.insert(spec.role.to_owned(), spec.filename.to_owned());
            }
        }
    }

    // Remove stale PNG files for roles that did not extract in this snapshot so status stays accurate.
    for spec in UI_ASSET_SPECS {
        if !written.contains_key(spec.role) {
            let stale = ui_dir.join(spec.filename);
            if stale.is_file() {
                let _ = fs::remove_file(stale);
            }
        }
    }

    Ok(written)
}

/// Extracts game UI fonts, crafting/wand PNG icons, and curated UI frame textures into `<data_dir>/assets/`.
///
/// # Errors
/// Returns an error if font, icon, or UI texture extraction fails.
pub fn extract_local_assets(
    index: &BundleIndex,
    catalog: &CatalogData,
    data_dir: &Path,
) -> Result<AssetExtractReport> {
    let font_files = extract_game_fonts(index, data_dir, true)?;
    let dds_paths = collect_crafting_icon_dds_paths(catalog);
    let (icon_files, icons_skipped) = extract_icons_to_png(index, &dds_paths, data_dir)?;
    let ui_assets = extract_ui_textures(index, data_dir)?;
    Ok(AssetExtractReport {
        fonts_extracted: font_files.len(),
        font_files,
        icons_extracted: icon_files.len(),
        icons_skipped,
        icon_files,
        ui_extracted: ui_assets.len(),
        ui_assets,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn png_and_font_filenames_are_collision_free_and_safe() {
        let a = dds_path_to_png_filename("art/ui__a.dds");
        let b = dds_path_to_png_filename("art/ui/a.dds");
        assert_ne!(a, b);
        assert!(
            Path::new(&a)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
        );
        assert!(!a.contains('/') && !a.contains('\\') && !a.contains(".."));

        let trav = dds_path_to_png_filename("../../etc/passwd.dds.header");
        assert!(!trav.contains('/') && !trav.contains('\\') && !trav.contains(".."));

        let f1 = safe_font_filename("art/2dart/fonts/fontin-regular.ttf").unwrap();
        let f2 = safe_font_filename("art/other/fontin-regular.ttf").unwrap();
        assert_ne!(f1, f2);
        assert!(
            Path::new(&f1)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("ttf"))
        );
    }

    #[test]
    fn unpremultiply_converts_premultiplied_rgba_to_straight_alpha() {
        let mut rgba = [128u8, 64, 0, 128, 10, 20, 30, 0, 200, 100, 50, 255];
        unpremultiply_rgba8(&mut rgba);
        assert_eq!(&rgba[0..4], &[255, 128, 0, 128]);
        assert_eq!(&rgba[4..8], &[0, 0, 0, 0]);
        assert_eq!(&rgba[8..12], &[200, 100, 50, 255]);
    }

    #[test]
    fn encodes_synthetic_rgba8_to_valid_png_header() {
        let rgba = [
            255u8, 0, 128, 255, 0, 255, 64, 255, 10, 20, 30, 255, 40, 50, 60, 255,
        ];
        let png_bytes = encode_rgba8_to_png(2, 2, true, &rgba, "synthetic.dds").unwrap();
        assert_eq!(&png_bytes[..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
    }

    #[test]
    fn trim_ui_header_padding_strips_transparent_and_black_edge_seams_on_header_mid() {
        // 6x4 synthetic header_mid:
        // - col 0: pure black opaque seam (0,0,0,255)
        // - cols 1..=3: gold ornate bar (220,180,80,255) across rows 0..=2
        // - cols 4..=5: transparent BC7 atlas padding (0,0,0,0)
        // - row 3: transparent bottom atlas padding (0,0,0,0)
        let w = 6u32;
        let h = 4u32;
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for y in 0..3usize {
            let black_idx = (y * w as usize) * 4;
            rgba[black_idx..black_idx + 4].copy_from_slice(&[0, 0, 0, 255]);
            for x in 1..=3usize {
                let idx = (y * w as usize + x) * 4;
                rgba[idx..idx + 4].copy_from_slice(&[220, 180, 80, 255]);
            }
        }

        // For `*_header_mid` (`trim_dark_edge_cols = true`), BOTH the black left seam and the
        // transparent right/bottom atlas padding are removed, leaving 3x3 with no edge seams.
        let (tw, th, trimmed) = trim_ui_header_padding(w, h, rgba.clone(), true);
        assert_eq!((tw, th), (3, 3));
        for y in 0..3usize {
            let left_px = &trimmed[(y * 3) * 4..(y * 3) * 4 + 4];
            let right_px = &trimmed[(y * 3 + 2) * 4..(y * 3 + 2) * 4 + 4];
            assert_eq!(left_px, &[220, 180, 80, 255]);
            assert_eq!(right_px, &[220, 180, 80, 255]);
        }

        // For `*_header_left`/`*_header_right` (`trim_dark_edge_cols = false`), the 1px black
        // outer frame outline at col 0 is preserved while transparent padding is trimmed -> 4x3.
        let (cw, ch, cap_trimmed) = trim_ui_header_padding(w, h, rgba, false);
        assert_eq!((cw, ch), (4, 3));
        assert_eq!(&cap_trimmed[0..4], &[0, 0, 0, 255]);
        assert_eq!(&cap_trimmed[12..16], &[220, 180, 80, 255]);
    }
}
