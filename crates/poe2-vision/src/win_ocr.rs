//! Native `WinRT` `Windows.Media.Ocr` wrapper (all installed languages) + pure-Rust stack digit OCR.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::fmt;

use poe2_core::{FrameSnapshot, GameLanguage, OcrLine, Rect};

use crate::game_view::crop_rgba;

/// Keeps the Windows `WinRT` multi-threaded apartment (MTA) alive for the lifetime of the process
/// so `windows-rs`'s process-global activation factory cache never dangles when short-lived
/// capture/OCR threads uninitialize COM.
pub fn ensure_winrt_mta_alive() {
    #[cfg(windows)]
    {
        use std::sync::{Once, mpsc};
        use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};

        static MTA_ONCE: Once = Once::new();
        MTA_ONCE.call_once(|| {
            let (tx, rx) = mpsc::sync_channel::<()>(1);
            let _ = std::thread::Builder::new()
                .name("winrt-mta-anchor".to_owned())
                .spawn(move || {
                    #[allow(unsafe_code)]
                    // SAFETY: Initializes a process-lifetime MTA anchor on a dedicated parked thread.
                    let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
                    let _ = tx.send(());
                    loop {
                        std::thread::park();
                    }
                });
            let _ = rx.recv();
        });
    }
}

/// Failure returned by overlay vision, `WinRT` OCR, and icon-decoding routines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverlayVisionError {
    UnsupportedPlatform,
    InvalidFrame,
    InvalidRegion,
    LanguageUnavailable(String),
    OcrFailed(String),
    IconDecode(String),
}

impl fmt::Display for OverlayVisionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedPlatform => write!(f, "unsupported platform for native vision API"),
            Self::InvalidFrame => write!(f, "frame snapshot buffer does not match dimensions"),
            Self::InvalidRegion => write!(f, "requested region is empty or outside frame bounds"),
            Self::LanguageUnavailable(lang) => {
                write!(f, "OCR language pack not available: {lang}")
            }
            Self::OcrFailed(msg) => write!(f, "OCR engine failure: {msg}"),
            Self::IconDecode(msg) => write!(f, "icon decode failure: {msg}"),
        }
    }
}

impl std::error::Error for OverlayVisionError {}

/// Outcome of pure-Rust stack-count OCR on an item slot's top-left corner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StackRead {
    /// No stack-digit strokes detected in the top-left corner (e.g. unstackable / 1-stack item).
    NoDigits,
    /// Confidently recognized positive stack count.
    Known(u32),
    /// Bright digit-like strokes were present in the top-left corner, but could not be
    /// classified or parsed reliably.
    Uncertain,
}

/// Mode controlling the recognized Roman tier numeral range and bottom-right ROI width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TierNumeralMode {
    /// Narrow bottom-right ROI (`x >= 52%`, max 3 glyphs, `I`..`V` only) used for tiered
    /// currency orbs (`None`/`II`/`III`) and Uncut Support Gems (`I`..`V`).
    Short,
    /// Widened bottom-right ROI (`x >= 18%`, max 5 glyphs, `I`/`V`/`X`, canonical `I`..`XX`)
    /// used for Uncut Skill and Spirit Gems (`1..=20`).
    Extended,
}

/// Outcome of pure-Rust Roman tier numeral OCR on a `1x1` item slot's bottom-right corner
/// (e.g. Greater `II` / Perfect `III` tiered currency orbs, Uncut Support Gems `I`..`V`,
/// and Uncut Skill/Spirit Gems `I`..`XX`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TierNumeralRead {
    /// No bright neutral/gold-white Roman numeral strokes in the bottom-right corner (base tier).
    None,
    /// Confidently recognized Roman numeral value (`1..=5` in [`TierNumeralMode::Short`],
    /// `1..=20` in [`TierNumeralMode::Extended`]).
    Roman(u8),
    /// Bright strokes were present in the bottom-right corner but were clipped or ambiguous.
    Uncertain,
}

/// Result of pure-Rust stack-count OCR on the top-left corner of an item slot.
#[derive(Debug, Clone, PartialEq)]
pub struct StackOcrReading {
    /// Classification status distinguishing absent digits (`NoDigits`) from ambiguous strokes
    /// (`Uncertain`) and confident reads (`Known(n)`).
    pub status: StackRead,
    /// Parsed stack count when `status` is [`StackRead::Known`]; `None` for `NoDigits`/`Uncertain`.
    pub count: Option<u32>,
    /// Raw recognized characters (e.g., `"1"`, `"34"`, `"1,250"`, `"1.2k"`, `""`).
    pub raw_text: String,
    /// `true` when abbreviated notation like `1.2k` or `1,2k` was parsed.
    pub is_approximate: bool,
    /// Minimum per-glyph confidence across recognized digits (`0.0` if no digits found).
    pub confidence: f32,
}

/// Lists all Windows OCR language tags currently installed on this machine (e.g. `["en-US", "ru-RU"]`),
/// returning an error if `WinRT` enumeration fails instead of masking it as an empty list.
///
/// # Errors
/// Returns an error description if `WinRT` OCR initialization or language enumeration fails,
/// or on non-Windows platforms.
pub fn available_ocr_languages_checked() -> Result<Vec<String>, String> {
    #[cfg(windows)]
    {
        win_impl::available_ocr_languages_checked()
    }
    #[cfg(not(windows))]
    {
        Err("Windows OCR is only supported on Windows".to_owned())
    }
}

/// Lists all Windows OCR language tags currently installed on this machine (e.g. `["en-US", "ru-RU"]`).
#[must_use]
pub fn available_ocr_languages() -> Vec<String> {
    available_ocr_languages_checked().unwrap_or_default()
}

/// Returns `true` if `tags` contains a recognizer matching `lang` by primary BCP-47 subtag
/// (e.g. `en-GB` satisfies `GameLanguage::En`, `ru-RU` satisfies `GameLanguage::Ru`).
#[must_use]
pub fn ocr_language_available(tags: &[String], lang: GameLanguage) -> bool {
    let Some(bcp47) = lang.bcp47_tag() else {
        return !tags.is_empty();
    };
    let primary = bcp47.split('-').next().unwrap_or(bcp47);
    tags.iter().any(|tag| {
        let sub = tag.split('-').next().unwrap_or(tag);
        sub.eq_ignore_ascii_case(primary)
    })
}

/// Handle to a native `WinRT` `Windows.Media.Ocr.OcrEngine` configured for a [`GameLanguage`].
#[derive(Debug, Clone)]
pub struct OcrEngineHandle {
    language: GameLanguage,
    resolved_tag: String,
}

impl OcrEngineHandle {
    /// Creates an OCR handle for `language`, verifying that the requested Windows OCR pack
    /// (or user profile languages for [`GameLanguage::Auto`]) is available.
    ///
    /// # Errors
    /// Returns [`OverlayVisionError::LanguageUnavailable`] if the requested OCR pack is not
    /// installed, [`OverlayVisionError::OcrFailed`] on `WinRT` initialization failure, or
    /// [`OverlayVisionError::UnsupportedPlatform`] on non-Windows targets.
    pub fn new(language: GameLanguage) -> Result<Self, OverlayVisionError> {
        #[cfg(windows)]
        {
            let resolved_tag = win_impl::resolve_language_tag(language)?;
            Ok(Self {
                language,
                resolved_tag,
            })
        }
        #[cfg(not(windows))]
        {
            let _ = language;
            Err(OverlayVisionError::UnsupportedPlatform)
        }
    }

    /// Returns the configured [`GameLanguage`].
    #[must_use]
    pub const fn language(&self) -> GameLanguage {
        self.language
    }

    /// Returns the resolved Windows OCR BCP-47 language tag (or `"auto"`).
    #[must_use]
    pub fn resolved_tag(&self) -> &str {
        &self.resolved_tag
    }

    /// Recognizes text lines inside `region` of `frame`, returning each line with its exact
    /// bounding [`Rect`] mapped back into `frame` coordinates.
    ///
    /// # Errors
    /// Returns [`OverlayVisionError::InvalidFrame`] if `frame` is malformed,
    /// [`OverlayVisionError::InvalidRegion`] if `region` is empty or out of bounds,
    /// [`OverlayVisionError::OcrFailed`] on `WinRT` OCR failure, or
    /// [`OverlayVisionError::UnsupportedPlatform`] on non-Windows targets.
    pub fn recognize_lines(
        &self,
        frame: &FrameSnapshot,
        region: Rect,
    ) -> Result<Vec<OcrLine>, OverlayVisionError> {
        if !frame.is_valid() {
            return Err(OverlayVisionError::InvalidFrame);
        }
        let cropped = crop_rgba(frame, region).ok_or(OverlayVisionError::InvalidRegion)?;

        #[cfg(windows)]
        {
            win_impl::recognize_cropped(self.language, &self.resolved_tag, &cropped, region)
        }
        #[cfg(not(windows))]
        {
            let _ = cropped;
            Err(OverlayVisionError::UnsupportedPlatform)
        }
    }
}

// ============================================================================
// Pure-Rust Stack Digit OCR (8x12 outlined white/yellow/cyan CC template matcher)
// ============================================================================

const GLYPH_W: usize = 8;
const GLYPH_H: usize = 12;
const MIN_GLYPH_SCORE: f32 = 0.50;
const MIN_GLYPH_MARGIN: f32 = 0.03;
const MIN_STACK_RECOVERY_CONFIDENCE: f32 = 0.72;

const fn pack_template_rows(rows: &[&str; GLYPH_H]) -> u128 {
    let mut mask = 0u128;
    let mut y = 0usize;
    while y < GLYPH_H {
        let bytes = rows[y].as_bytes();
        let mut x = 0usize;
        while x < GLYPH_W && x < bytes.len() {
            if bytes[x] == b'#' {
                mask |= 1u128 << (y * GLYPH_W + x);
            }
            x += 1;
        }
        y += 1;
    }
    mask
}

const DIGIT_TEMPLATES: &[(char, [&str; GLYPH_H])] = &[
    (
        '0',
        [
            "..####..", ".##..##.", "##....##", "##....##", "##....##", "##....##", "##....##",
            "##....##", "##....##", "##....##", ".##..##.", "..####..",
        ],
    ),
    (
        '0',
        [
            "..####..", ".######.", ".#...##.", ".#....#.", "#......#", "#......#", "#......#",
            "#......#", "##....#.", ".#....#.", ".##..##.", "..####..",
        ],
    ),
    (
        '1',
        [
            "...##...", "..###...", ".####...", "...##...", "...##...", "...##...", "...##...",
            "...##...", "...##...", "...##...", ".######.", ".######.",
        ],
    ),
    (
        '1',
        [
            "..######", "########", "..######", "....####", "....####", "....####", "....####",
            "....####", "....####", "....####", "....####", "....####",
        ],
    ),
    (
        '2',
        [
            ".######.", "##....##", "......##", "......##", ".....##.", "....##..", "...##...",
            "..##....", ".##.....", "##......", "########", "########",
        ],
    ),
    (
        '3',
        [
            ".######.", "##....##", "......##", "......##", "..#####.", "..#####.", "......##",
            "......##", "......##", "##....##", ".######.", "..####..",
        ],
    ),
    (
        '4',
        [
            "....###.", "...####.", "..##.##.", ".##..##.", "##...##.", "##...##.", "########",
            "########", ".....##.", ".....##.", ".....##.", ".....##.",
        ],
    ),
    (
        '4',
        [
            "....##..", "....##..", "...###..", "...###..", "..#.##..", ".##.##..", "##..##..",
            "########", "########", "....##..", "....##..", "....##..",
        ],
    ),
    (
        '5',
        [
            "########", "########", "##......", "##......", "#######.", "##....##", "......##",
            "......##", "......##", "##....##", ".######.", "..####..",
        ],
    ),
    (
        '6',
        [
            "..#####.", ".##.....", "##......", "##......", "#######.", "##....##", "##....##",
            "##....##", "##....##", "##....##", ".##..##.", "..####..",
        ],
    ),
    (
        '7',
        [
            "########", "########", "......##", ".....##.", "....##..", "....##..", "...##...",
            "...##...", "..##....", "..##....", "..##....", "..##....",
        ],
    ),
    (
        '8',
        [
            "..####..", ".##..##.", "##....##", "##....##", ".##..##.", "..####..", ".##..##.",
            "##....##", "##....##", "##....##", ".##..##.", "..####..",
        ],
    ),
    (
        '9',
        [
            "..####..", ".##..##.", "##....##", "##....##", "##....##", ".#######", "......##",
            "......##", "......##", ".....##.", ".#####..", "..###...",
        ],
    ),
    (
        'k',
        [
            "##......", "##......", "##......", "##...##.", "##..##..", "##.##...", "####....",
            "##.##...", "##..##..", "##...##.", "##....##", "##....##",
        ],
    ),
];

/// Compact 96-bit (`8x12`, bit `y * 8 + x`) primary Fontin Regular templates:
/// - 4 promoted real-capture 1080p Fontin masks (`'1'`, `'1'`, `'2'`, `'3'`);
/// - Fontin Regular TTF digits `'0'` and `'2'..='9'` rasterized across `14..=22 px`
///   (coverage threshold `>= 140`, tight bbox, center-sampled to `8x12`).
///
/// Extra TTF `'1'` variants are intentionally omitted: they cause `30 -> 10` misreads under
/// 1px horizontal shifts, so `'1'` relies strictly on `DIGIT_TEMPLATES` + the 2 real-capture
/// `'1'` masks below plus `has_one_glyph_geometry`.
const FONTIN_PRIMARY_MASKS: &[(char, u128)] = &[
    // Promoted real-capture 1080p Fontin masks ('1', '1', '2', '3').
    (
        '1',
        pack_template_rows(&[
            "....####", "########", "......##", "......##", "......##", "......##", "......##",
            "......##", "......##", "......##", "......##", "......##",
        ]),
    ),
    (
        '1',
        pack_template_rows(&[
            "..####..", "######..", "...###..", "...###..", "...###..", "...###..", "...###..",
            "...###..", "...###..", "...###..", "...#####", ".....#..",
        ]),
    ),
    (
        '2',
        pack_template_rows(&[
            "#######.", "#.....#.", "......##", "......##", "......#.", ".....##.", "...###..",
            "...##...", "..#.....", ".#......", "###.....", "#.#.....",
        ]),
    ),
    (
        '3',
        pack_template_rows(&[
            ".#####..", "##...##.", "......#.", ".....#..", "....##..", "....###.", ".....##.",
            "......##", "......##", ".....##.", ".....##.", "..###...",
        ]),
    ),
    // Fontin Regular TTF 14..=22 px (digits '0', '2'..='9', fontdue grayscale coverage >= 140).
    ('0', 0x7e7e_e781_8181_8181_81e1_e17e),
    ('0', 0x3e43_4341_c1c1_c1c1_4162_623c),
    ('0', 0x3e43_4383_8181_8181_81c2_c27e),
    ('0', 0x3e62_4343_c3c1_c1c1_4343_623c),
    ('0', 0x3c46_c383_8381_8181_c3c2_7c10),
    ('0', 0x1c66_43c3_c3c3_c3c3_c362_763c),
    ('0', 0x3c66_c6c3_8383_83c3_c2e6_7c10),
    ('0', 0x3c06_4243_c3c3_c3c3_c342_603c),
    ('0', 0x3c46_42c3_c3c3_c3c3_c2c2_6438),
    ('2', 0xffff_0004_0418_2020_2020_203b),
    ('2', 0xff00_0004_1820_2020_e023_231c),
    ('2', 0xff03_0304_1820_20e0_c0e3_e3e7),
    ('2', 0xff07_0e0e_0810_7060_6060_711e),
    ('2', 0xff07_0e18_1060_6060_e0e1_7708),
    ('2', 0xff03_061c_1820_2060_6060_613e),
    ('2', 0xff03_061c_3820_6040_c0e1_633c),
    ('2', 0xff03_061c_3820_60c0_c0c0_e37e),
    ('2', 0xff83_060c_1830_6060_6063_733e),
    ('3', 0x3cf0_f0c0_c0f0_f030_c0c0_c0f3),
    ('3', 0x1c20_e0e0_e0e0_1820_2020_231c),
    ('3', 0x1ce0_e0e0_c0e0_3838_e0e0_e323),
    ('3', 0x1e70_60e0_6070_7018_7060_711f),
    ('3', 0x1870_e0e0_e070_1870_60e1_7708),
    ('3', 0x0118_60e0_e0e0_7810_e0e0_e17f),
    ('3', 0x033c_60c0_c060_7818_6061_631e),
    ('3', 0x033c_60c0_c0c0_6038_20c0_637f),
    ('3', 0x0718_6060_e060_3810_2060_731e),
    ('4', 0x2020_20ff_2323_2324_2438_3820),
    ('4', 0xe0e0_e0e0_e3e3_e4e4_f8f8_e0e0),
    ('4', 0x6060_7070_ff61_6666_6868_7070),
    ('4', 0x2020_60ff_2122_2222_2424_3820),
    ('4', 0x6060_60ff_6162_6262_6464_7860),
    ('4', 0x2030_3030_ff31_3234_3438_3030),
    ('4', 0x2020_20ff_6322_2224_2430_3020),
    ('4', 0x3030_30ff_b332_3234_3438_3030),
    ('4', 0x3030_30ff_ff32_3434_3838_3020),
    ('5', 0x3cf0_f0c0_c0c0_c03f_0303_03ff),
    ('5', 0x1c20_e0e0_e0e0_3803_0303_033c),
    ('5', 0x1c20_e0e0_c0e0_e01f_0303_03ff),
    ('5', 0x38e0_c0c0_c0e0_e03c_0303_03fc),
    ('5', 0x1870_e0e0_e0e0_e078_0701_017f),
    ('5', 0x1860_e0e0_e0e0_701f_0101_06fe),
    ('5', 0x023c_6060_c0c0_603e_0303_027e),
    ('5', 0x0638_60c0_c0c0_e078_0702_02fe),
    ('5', 0x0718_e0e0_e0e0_781f_0101_ffff),
    ('6', 0x7e67_6781_e1e1_e17f_0706_0668),
    ('6', 0x7e86_8787_8781_ff07_0606_0ef8),
    ('6', 0x3c42_c3c3_c363_6323_0202_0438),
    ('6', 0x7cc6_8283_83c3_c37b_0202_06fc),
    ('6', 0x3c46_42c3_c3c3_7f02_0206_0c78),
    ('6', 0x3c46_c682_c3c3_7202_0604_dc30),
    ('6', 0x3c66_46c6_c3c3_7e06_0606_0c78),
    ('6', 0x3c46_c3c3_c3c1_7733_0306_8c78),
    ('6', 0x1c66_43c3_c3e3_3b03_0306_7c10),
    ('7', 0x0303_030c_0c30_3030_c0c0_c0ff),
    ('7', 0x0304_0404_0418_1820_2020_fcff),
    ('7', 0x0304_0404_1818_1820_2020_c0ff),
    ('7', 0x0106_0608_0818_1810_1060_7eff),
    ('7', 0x0706_0e08_0810_1010_7060_e0ff),
    ('7', 0x0706_0e08_1810_1070_60e0_feff),
    ('7', 0x0103_0206_041c_3820_2060_40ff),
    ('7', 0x0102_0604_1c18_3820_6040_feff),
    ('7', 0x0302_041c_1c18_2060_40c0_ffff),
    ('8', 0x3cc3_c3c3_e33c_3c3c_c7c3_c3e4),
    ('8', 0x7ee1_8181_e176_186e_6767_677e),
    ('8', 0x7e87_81e1_f678_787e_0787_e618),
    ('8', 0x3e43_c1c1_623c_3c3c_4643_4266),
    ('8', 0x7ec3_83c3_c27c_3c5e_46c2_c27c),
    ('8', 0x3e42_c3c3_e276_1c26_4242_6618),
    ('8', 0x7cc2_c3c3_c266_3c2e_46c2_467c),
    ('8', 0x3c66_c3e2_763c_181c_2e66_6638),
    ('8', 0x3e63_c1c1_e372_1e27_4343_6618),
    ('9', 0x1f60_6060_6ee7_e7e1_e161_6176),
    ('9', 0x1f60_e0e0_88e7_8181_e1e1_6618),
    ('9', 0x3b60_4040_40c6_c3c1_4141_4326),
    ('9', 0x043b_6040_c0fe_c3c3_c3c3_423c),
    ('9', 0x0c3b_2060_407e_c3c3_4343_6236),
    ('9', 0x0c33_6040_c0dc_c3c3_c3c2_623c),
    ('9', 0x0c12_3060_6c66_c343_6362_3418),
    ('9', 0x0c32_6040_c8fe_c6c3_c362_663c),
    ('9', 0x1c32_c0c0_c0fe_c7c3_c3c2_6c38),
];

const DIGIT_TEMPLATE_MASKS: [(char, u128); DIGIT_TEMPLATES.len()] = {
    let mut out = [(' ', 0u128); DIGIT_TEMPLATES.len()];
    let mut i = 0usize;
    while i < DIGIT_TEMPLATES.len() {
        out[i] = (
            DIGIT_TEMPLATES[i].0,
            pack_template_rows(&DIGIT_TEMPLATES[i].1),
        );
        i += 1;
    }
    out
};

#[inline]
pub(crate) fn pixel_luma(px: [u8; 4]) -> f32 {
    0.299 * f32::from(px[0]) + 0.587 * f32::from(px[1]) + 0.114 * f32::from(px[2])
}

#[inline]
fn cell_pixel(rgba: &[u8], stride_px: usize, x: usize, y: usize) -> [u8; 4] {
    let off = (y * stride_px + x) * 4;
    [rgba[off], rgba[off + 1], rgba[off + 2], rgba[off + 3]]
}

/// Returns the stack-digit ink class (`1 = white`, `2 = yellow`, `3 = cyan`) for a high-brightness
/// core pixel, or `0` if the pixel is not a strong stack-text core.
#[inline]
fn stack_core_ink(rgba: [u8; 4], white_min_thresh: u16) -> u8 {
    let r = u16::from(rgba[0]);
    let g = u16::from(rgba[1]);
    let b = u16::from(rgba[2]);
    let cmin = r.min(g).min(b);
    let cmax = r.max(g).max(b);
    let chroma = cmax.saturating_sub(cmin);
    let luma = pixel_luma(rgba);

    if cmin >= white_min_thresh && chroma < 45 {
        return 1;
    }
    if r >= 215 && g >= 185 && b <= 145 && luma >= 175.0 {
        return 2;
    }
    if g >= 195 && b >= 205 && r <= 145 && luma >= 165.0 {
        return 3;
    }
    0
}

/// Checks if an anti-aliased neighbor pixel matches the given stack-digit `ink` class
/// (`1 = white`, `2 = yellow`, `3 = cyan`).
#[inline]
fn is_stack_aa_pixel_for_ink(rgba: [u8; 4], ink: u8) -> bool {
    let r = u16::from(rgba[0]);
    let g = u16::from(rgba[1]);
    let b = u16::from(rgba[2]);
    let cmin = r.min(g).min(b);
    let cmax = r.max(g).max(b);
    let chroma = cmax.saturating_sub(cmin);
    let luma = pixel_luma(rgba);

    match ink {
        1 => luma >= 180.0 && r >= 165 && g >= 165 && b >= 150 && chroma < 38,
        2 => r >= 190 && g >= 160 && b <= 145 && luma >= 155.0,
        3 => g >= 170 && b >= 180 && r <= 145 && luma >= 145.0,
        _ => false,
    }
}

/// Checks if a softened (dimmed) pixel still belongs to the given stack-digit `ink` class
/// (`1 = white`, `2 = yellow`, `3 = cyan`) for uncounted adjacent-digit detection.
#[inline]
fn stack_soft_ink_matches(rgba: [u8; 4], ink: u8) -> bool {
    let r = u16::from(rgba[0]);
    let g = u16::from(rgba[1]);
    let b = u16::from(rgba[2]);
    let cmin = r.min(g).min(b);
    let cmax = r.max(g).max(b);
    let chroma = cmax.saturating_sub(cmin);
    let luma = pixel_luma(rgba);

    match ink {
        1 => cmin >= 135 && chroma < 45,
        2 => r >= 175 && g >= 150 && b <= 145 && luma >= 145.0,
        3 => g >= 160 && b >= 170 && r <= 145 && luma >= 140.0,
        _ => false,
    }
}

/// Checks if a pixel at `(x, y)` is 8-adjacent to any pixel belonging to `kept_glyphs`
/// (i.e. part of an already-accepted digit's anti-aliased fringe rather than a separate digit).
#[inline]
fn is_adjacent_to_kept_glyph(
    core_labels: &[u16],
    rw: usize,
    rh: usize,
    kept_glyphs: &[ComponentBox],
    x: usize,
    y: usize,
) -> bool {
    let y_lo = y.saturating_sub(1);
    let y_hi = (y + 1).min(rh - 1);
    let x_lo = x.saturating_sub(1);
    let x_hi = (x + 1).min(rw - 1);
    for ny in y_lo..=y_hi {
        for nx in x_lo..=x_hi {
            let cid = core_labels[ny * rw + nx];
            if cid != 0 && kept_glyphs.iter().any(|g| g.id == cid) {
                return true;
            }
        }
    }
    false
}

/// Returns `cy ± 2` candidates that bridge a 1px vertical break inside a vertical stroke
/// (requires >=2 consecutive vertical soft-ink pixels on both sides so stray specks never merge).
#[inline]
fn vertical_stem_bridges(
    soft_mask: &[bool],
    rw: usize,
    rh: usize,
    cx: usize,
    cy: usize,
) -> [Option<usize>; 2] {
    let down = (cy >= 1
        && cy + 3 < rh
        && soft_mask[(cy - 1) * rw + cx]
        && soft_mask[(cy + 2) * rw + cx]
        && soft_mask[(cy + 3) * rw + cx])
        .then(|| cy + 2);
    let up = (cy >= 3
        && cy + 1 < rh
        && soft_mask[(cy + 1) * rw + cx]
        && soft_mask[(cy - 2) * rw + cx]
        && soft_mask[(cy - 3) * rw + cx])
        .then(|| cy - 2);
    [down, up]
}

/// Checks whether tight digit/suffix soft components strictly right of a popped trailing
/// punctuation glyph form a coherent numeric continuation (e.g. dimmed `.1k` / `,100`).
fn has_post_punct_continuation(
    mut candidates: Vec<ComponentBox>,
    soft_fragments: &[ComponentBox],
    punct: ComponentBox,
    max_gap: usize,
    rw: usize,
) -> bool {
    let chain_max_gap = max_gap + 1;
    if soft_fragments
        .iter()
        .any(|c| c.min_x > punct.max_x && c.min_x.saturating_sub(punct.max_x) <= chain_max_gap)
    {
        return true;
    }
    if candidates.is_empty() {
        return false;
    }
    candidates.sort_unstable_by_key(|b| (b.min_x, b.min_y));
    let mut cursor_max_x = punct.max_x;
    let mut chain_len = 0usize;
    let mut last_clipped = false;
    for c in candidates {
        if c.min_x <= cursor_max_x {
            continue;
        }
        let gap = c.min_x.saturating_sub(cursor_max_x);
        if gap > chain_max_gap {
            break;
        }
        cursor_max_x = c.max_x;
        chain_len += 1;
        last_clipped = c.max_x + 1 >= rw;
    }
    chain_len >= 2 || (chain_len == 1 && last_clipped)
}

/// Checks whether any rejected or soft-ink digit-sized component with dark outline contrast sits
/// immediately adjacent to the accepted digit sequence (preventing truncated counts like `20 -> 2`),
/// or forms a dimmed digit/suffix continuation right of a popped trailing separator (`.1k` / `,100`).
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn has_adjacent_uncounted_stack_digit(
    eff_rgba: &[u8],
    cw: usize,
    ch: usize,
    rw: usize,
    rh: usize,
    contrast_radius: usize,
    upscaled: bool,
    anchor_ink: u8,
    core_mask: &[u8],
    core_labels: &[u16],
    kept_glyphs: &[ComponentBox],
    first_popped_punct: Option<ComponentBox>,
    seq_min_x: usize,
    seq_max_x: usize,
    seq_min_y: usize,
    seq_max_y: usize,
    max_adj_dx: usize,
    max_gap: usize,
    y_tol: usize,
    max_glyph_h: usize,
) -> bool {
    let mut soft_mask = vec![false; rw * rh];
    for y in 0..rh {
        for x in 0..rw {
            let idx = y * rw + x;
            let cid = core_labels[idx];
            if cid != 0 && kept_glyphs.iter().any(|g| g.id == cid) {
                continue;
            }
            if core_mask[idx] == anchor_ink {
                soft_mask[idx] = true;
            } else if !upscaled {
                let px = cell_pixel(eff_rgba, cw, x, y);
                if stack_soft_ink_matches(px, anchor_ink)
                    && !is_adjacent_to_kept_glyph(core_labels, rw, rh, kept_glyphs, x, y)
                    && has_dark_contrast_neighbor(eff_rgba, cw, ch, x, y, contrast_radius)
                {
                    soft_mask[idx] = true;
                }
            }
        }
    }

    let mut visited = vec![false; rw * rh];
    let mut queue: VecDeque<(usize, usize)> = VecDeque::new();
    let mut post_punct_candidates: Vec<ComponentBox> = Vec::new();
    let mut post_punct_soft_fragments: Vec<ComponentBox> = Vec::new();
    for y in 0..rh {
        for x in 0..rw {
            let idx = y * rw + x;
            if !soft_mask[idx] || visited[idx] {
                continue;
            }
            visited[idx] = true;
            queue.push_back((x, y));

            let mut min_x = x;
            let mut max_x = x;
            let mut min_y = y;
            let mut max_y = y;
            let mut area = 0usize;
            let mut has_core = false;

            while let Some((cx, cy)) = queue.pop_front() {
                area += 1;
                if core_mask[cy * rw + cx] == anchor_ink {
                    has_core = true;
                }
                min_x = min_x.min(cx);
                max_x = max_x.max(cx);
                min_y = min_y.min(cy);
                max_y = max_y.max(cy);

                let y_lo = cy.saturating_sub(1);
                let y_hi = (cy + 1).min(rh - 1);
                let x_lo = cx.saturating_sub(1);
                let x_hi = (cx + 1).min(rw - 1);
                for ny in y_lo..=y_hi {
                    for nx in x_lo..=x_hi {
                        let nidx = ny * rw + nx;
                        if soft_mask[nidx] && !visited[nidx] {
                            visited[nidx] = true;
                            queue.push_back((nx, ny));
                        }
                    }
                }
                for ny in vertical_stem_bridges(&soft_mask, rw, rh, cx, cy)
                    .into_iter()
                    .flatten()
                {
                    let nidx = ny * rw + cx;
                    if !visited[nidx] {
                        visited[nidx] = true;
                        queue.push_back((cx, ny));
                    }
                }
            }

            let bw = max_x - min_x + 1;
            let bh = max_y - min_y + 1;
            // Capture narrow fully-soft fragments (zero pass-1/pass-2 core pixels) immediately
            // right of a popped separator so scaled dimmed `.2k` / `,250` continuations never
            // truncate to `Known(1)` while bright orb crowns with core pixels stay untouched.
            if let Some(punct) = first_popped_punct
                && !has_core
                && min_x > punct.max_x
                && min_x <= punct.max_x + max_gap + 1
                && bw <= max_glyph_h
                && bh >= 3
                && bh <= max_glyph_h + y_tol + 1
                && area >= 5
                && (min_y.abs_diff(seq_min_y) <= y_tol + 1
                    || max_y.abs_diff(seq_max_y) <= y_tol + 1)
            {
                post_punct_soft_fragments.push(ComponentBox {
                    min_x,
                    min_y,
                    max_x,
                    max_y,
                    area,
                    id: 0,
                    ink: anchor_ink,
                });
            }
            let digit_sized =
                ((bw >= 3 && bh >= 6) || (bw == 2 && bh >= 7) || (bw == 1 && bh >= 7 && area >= 7))
                    && bh <= rh.min(34)
                    && bw <= max_glyph_h * 2
                    && area >= 5;
            if !digit_sized {
                continue;
            }
            let same_band = min_y.abs_diff(seq_min_y) <= 6 && max_y.abs_diff(seq_max_y) <= 6;
            if !same_band {
                continue;
            }
            let adj_right = max_x > seq_max_x && min_x.saturating_sub(seq_max_x) <= max_adj_dx;
            let adj_left = min_x < seq_min_x && seq_min_x.saturating_sub(max_x) <= max_adj_dx;
            let overlaps_kept = kept_glyphs.iter().any(|g| {
                let ox0 = min_x.max(g.min_x);
                let ox1 = max_x.min(g.max_x);
                ox1 >= ox0 && (ox1 - ox0 + 1) * 2 > bw
            });
            let in_interior = !overlaps_kept && max_x >= seq_min_x && min_x <= seq_max_x;
            if adj_right || adj_left || in_interior {
                return true;
            }
            if let Some(punct) = first_popped_punct
                && min_x > punct.max_x
                && bw <= max_glyph_h
                && bh * 2 >= max_glyph_h
                && bh <= max_glyph_h + y_tol + 1
                && min_y.abs_diff(seq_min_y) <= y_tol + 1
                && max_y.abs_diff(seq_max_y) <= y_tol + 1
            {
                post_punct_candidates.push(ComponentBox {
                    min_x,
                    min_y,
                    max_x,
                    max_y,
                    area,
                    id: 0,
                    ink: anchor_ink,
                });
            }
        }
    }
    first_popped_punct.is_some_and(|punct| {
        has_post_punct_continuation(
            post_punct_candidates,
            &post_punct_soft_fragments,
            punct,
            max_gap,
            rw,
        )
    })
}

/// Checks whether a `'k'`-suffixed stack reading without a parsed decimal point has a dim
/// baseline dot between two adjacent digits (preventing 10x overestimates like `5.2k -> 52k`).
#[allow(clippy::too_many_arguments)]
fn has_uncounted_k_decimal_dot(
    eff_rgba: &[u8],
    cw: usize,
    ch: usize,
    rw: usize,
    rh: usize,
    contrast_radius: usize,
    upscaled: bool,
    anchor_ink: u8,
    core_mask: &[u8],
    core_labels: &[u16],
    kept_glyphs: &[ComponentBox],
    tokens: &[StackToken],
    seq_min_y: usize,
    seq_max_y: usize,
    baseline_y: usize,
    punct_max_w: usize,
    punct_max_h: usize,
    baseline_tol: usize,
) -> bool {
    let seq_h = seq_max_y.saturating_sub(seq_min_y) + 1;
    let gy0 = seq_min_y + seq_h / 2;
    let gy1 = (baseline_y + baseline_tol + 1).min(rh.saturating_sub(1));
    if gy0 > gy1 {
        return false;
    }

    for i in 0..tokens.len().saturating_sub(1) {
        if !matches!(tokens[i], StackToken::Digit(_, _))
            || !matches!(tokens[i + 1], StackToken::Digit(_, _))
        {
            continue;
        }
        let left = kept_glyphs[i];
        let right = kept_glyphs[i + 1];
        if right.min_x <= left.max_x + 1 {
            continue;
        }
        let gx0 = left.max_x;
        let gx1 = right.min_x.min(rw.saturating_sub(1));
        let gw = gx1 - gx0 + 1;
        let gh = gy1 - gy0 + 1;

        let mut dot_mask = vec![false; gw * gh];
        let mut any = false;
        for ly in 0..gh {
            let y = gy0 + ly;
            for lx in 0..gw {
                let x = gx0 + lx;
                let idx = y * rw + x;
                let cid = core_labels[idx];
                if cid != 0 && kept_glyphs.iter().any(|g| g.id == cid) {
                    continue;
                }
                let is_dot_px = if core_mask[idx] == anchor_ink {
                    true
                } else if !upscaled {
                    let px = cell_pixel(eff_rgba, cw, x, y);
                    stack_soft_ink_matches(px, anchor_ink)
                        && !is_adjacent_to_kept_glyph(core_labels, rw, rh, kept_glyphs, x, y)
                        && has_dark_contrast_neighbor(eff_rgba, cw, ch, x, y, contrast_radius)
                } else {
                    false
                };
                if is_dot_px {
                    dot_mask[ly * gw + lx] = true;
                    any = true;
                }
            }
        }
        if !any {
            continue;
        }

        let mut visited = vec![false; gw * gh];
        let mut queue: VecDeque<(usize, usize)> = VecDeque::new();
        for ly in 0..gh {
            for lx in 0..gw {
                let lidx = ly * gw + lx;
                if !dot_mask[lidx] || visited[lidx] {
                    continue;
                }
                visited[lidx] = true;
                queue.push_back((lx, ly));

                let mut min_x = lx;
                let mut max_x = lx;
                let mut min_y = ly;
                let mut max_y = ly;
                let mut area = 0usize;
                while let Some((cx, cy)) = queue.pop_front() {
                    area += 1;
                    min_x = min_x.min(cx);
                    max_x = max_x.max(cx);
                    min_y = min_y.min(cy);
                    max_y = max_y.max(cy);

                    let y_lo = cy.saturating_sub(1);
                    let y_hi = (cy + 1).min(gh - 1);
                    let x_lo = cx.saturating_sub(1);
                    let x_hi = (cx + 1).min(gw - 1);
                    for ny in y_lo..=y_hi {
                        for nx in x_lo..=x_hi {
                            let nidx = ny * gw + nx;
                            if dot_mask[nidx] && !visited[nidx] {
                                visited[nidx] = true;
                                queue.push_back((nx, ny));
                            }
                        }
                    }
                }

                let bw = max_x - min_x + 1;
                let bh = max_y - min_y + 1;
                if area >= 2
                    && bw <= punct_max_w
                    && bh <= punct_max_h
                    && (gy0 + max_y) + baseline_tol >= baseline_y
                {
                    return true;
                }
            }
        }
    }
    false
}

/// Relaxed stack-digit color check for upscaled small cells (e.g. 24-40px Quad tabs) where
/// 1px strokes soften slightly from subpixel rendering or downscaling.
#[inline]
fn is_small_cell_digit_pixel(rgba: [u8; 4], min_luma: f32) -> bool {
    let r = u16::from(rgba[0]);
    let g = u16::from(rgba[1]);
    let b = u16::from(rgba[2]);
    let luma = pixel_luma(rgba);
    if luma < min_luma {
        return false;
    }
    let cmax = r.max(g).max(b);
    let cmin = r.min(g).min(b);
    let is_white = cmax.saturating_sub(cmin) <= 55;
    let is_yellow = r >= g.saturating_sub(15) && g >= b + 20;
    let is_cyan = b >= r + 20 && g >= r + 15;
    is_white || is_yellow || is_cyan
}

fn has_dark_contrast_neighbor(
    rgba: &[u8],
    w: usize,
    h: usize,
    x: usize,
    y: usize,
    radius: usize,
) -> bool {
    let x_lo = x.saturating_sub(radius);
    let x_hi = (x + radius).min(w.saturating_sub(1));
    let y_lo = y.saturating_sub(radius);
    let y_hi = (y + radius).min(h.saturating_sub(1));
    for ny in y_lo..=y_hi {
        for nx in x_lo..=x_hi {
            if pixel_luma(cell_pixel(rgba, w, nx, ny)) < 75.0 {
                return true;
            }
        }
    }
    false
}

#[derive(Copy, Clone, Debug)]
struct ComponentBox {
    min_x: usize,
    min_y: usize,
    max_x: usize,
    max_y: usize,
    area: usize,
    id: u16,
    ink: u8,
}

#[derive(Copy, Clone, Debug)]
enum StackToken {
    Digit(char, f32),
    K(f32),
    Punct(char),
    Unreadable,
}

/// Pure-Rust stack-count status reader operating on an RGBA8 cell crop (`w x h`).
///
/// Distinguishes [`StackRead::NoDigits`] (no stack text in the top-left corner),
/// [`StackRead::Known`] (confident positive stack count), and [`StackRead::Uncertain`]
/// (bright strokes present in the top-left corner that failed reliable digit recognition).
#[must_use]
pub fn read_stack_status(cell_rgba: &[u8], w: u32, h: u32) -> StackRead {
    read_stack_count_detailed(cell_rgba, w, h).status
}

/// Pure-Rust stack-count reader operating on an RGBA8 cell crop (`w x h`).
///
/// Convenience wrapper over [`read_stack_status`] returning `Some(count)` only for
/// [`StackRead::Known`].
#[must_use]
pub fn read_stack_count_u32(cell_rgba: &[u8], w: u32, h: u32) -> Option<u32> {
    match read_stack_status(cell_rgba, w, h) {
        StackRead::Known(n) => Some(n),
        StackRead::NoDigits | StackRead::Uncertain => None,
    }
}

/// Detailed variant of [`read_stack_status`] returning status, raw text, approximation flag, and confidence.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn read_stack_count_detailed(cell_rgba: &[u8], w: u32, h: u32) -> StackOcrReading {
    let empty = StackOcrReading {
        status: StackRead::NoDigits,
        count: None,
        raw_text: String::new(),
        is_approximate: false,
        confidence: 0.0,
    };

    if FrameSnapshot::expected_byte_len(w, h) != Some(cell_rgba.len()) || w < 8 || h < 8 {
        return empty;
    }

    // Upscale sub-1440p cells (<56px, e.g. 52-55px 1080p/1125p normal cells and 24-40px Quad
    // stash cells) cleanly to ~70px using Catmull-Rom cubic resampling. Only genuinely tiny Quad
    // cells (<44px) use the relaxed small-cell luma threshold; 1080p/1125p normal cells keep the
    // crisp core-ink + soft_fallback pipeline so bright icon art cannot corrupt digits.
    let min_dim = w.min(h);
    let upscale_to_70 = min_dim < 56;
    let upscaled = min_dim < 44;
    let (eff_rgba, eff_w, eff_h): (Cow<'_, [u8]>, u32, u32) = if upscale_to_70 {
        let scale = 70.0 / f64::from(min_dim);
        let up_w = (f64::from(w) * scale).round().max(1.0) as u32;
        let up_h = (f64::from(h) * scale).round().max(1.0) as u32;
        if let Some(src_img) = image::RgbaImage::from_raw(w, h, cell_rgba.to_vec()) {
            let resized = image::imageops::resize(
                &src_img,
                up_w,
                up_h,
                image::imageops::FilterType::CatmullRom,
            );
            (Cow::Owned(resized.into_raw()), up_w, up_h)
        } else {
            return empty;
        }
    } else {
        (Cow::Borrowed(cell_rgba), w, h)
    };

    let cw = eff_w as usize;
    let ch = eff_h as usize;
    let rw = (((eff_w as f32) * 0.92).round() as usize).clamp(8, cw);
    let rh_frac = if upscaled { 0.50 } else { 0.44 };
    let rh = (((eff_h as f32) * rh_frac).round() as usize).clamp(8, ch);
    let contrast_radius = if upscaled { 4 } else { 3 };

    // `mask` stores ink class (`0 = background`, `1 = white`, `2 = yellow`, `3 = cyan`, `4 = small-cell`).
    let mut mask = vec![0u8; rw * rh];
    let mut bright_count = 0usize;
    if upscaled {
        // Small cells (e.g. 24-40px Quad tabs) have softened stroke peaks after anti-aliasing;
        // adapt threshold relative to local bright peak while keeping dark-outline contrast gate.
        let mut peak_luma = 0.0f32;
        for y in 0..rh {
            for x in 0..rw {
                let px = cell_pixel(&eff_rgba, cw, x, y);
                if has_dark_contrast_neighbor(&eff_rgba, cw, ch, x, y, contrast_radius) {
                    peak_luma = peak_luma.max(pixel_luma(px));
                }
            }
        }
        if peak_luma >= 120.0 {
            let min_luma = (peak_luma * 0.44).clamp(92.0, 118.0);
            for y in 0..rh {
                for x in 0..rw {
                    let px = cell_pixel(&eff_rgba, cw, x, y);
                    if is_small_cell_digit_pixel(px, min_luma)
                        && has_dark_contrast_neighbor(&eff_rgba, cw, ch, x, y, contrast_radius)
                    {
                        mask[y * rw + x] = 4;
                        bright_count += 1;
                    }
                }
            }
        }
    } else {
        // Seed strictly from high-brightness text cores with dark-outline contrast, then grow
        // 1px (8-connected) into immediate anti-aliased fringe pixels of the same ink class.
        // If heavy 1080p/1125p resampling softened 1px stems below 215 in the top-left anchor
        // zone (< 12 core pixels), fall back to a 185 core threshold with softer AA fringe.
        let anchor_col_lim = (cw * 35) / 100;
        let anchor_row_lim = ((ch * 22) / 100).max(8).min(rh);
        let mut grow_queue: VecDeque<(usize, usize, u8)> = VecDeque::new();
        let mut anchor_core_count = 0usize;
        for y in 0..rh {
            for x in 0..rw {
                let px = cell_pixel(&eff_rgba, cw, x, y);
                let ink = stack_core_ink(px, 215);
                if ink != 0 && has_dark_contrast_neighbor(&eff_rgba, cw, ch, x, y, contrast_radius)
                {
                    mask[y * rw + x] = ink;
                    bright_count += 1;
                    grow_queue.push_back((x, y, ink));
                    if x <= anchor_col_lim && y <= anchor_row_lim {
                        anchor_core_count += 1;
                    }
                }
            }
        }
        let soft_fallback = anchor_core_count < 12;
        if soft_fallback {
            for y in 0..rh {
                for x in 0..rw {
                    let idx = y * rw + x;
                    if mask[idx] != 0 {
                        continue;
                    }
                    let px = cell_pixel(&eff_rgba, cw, x, y);
                    let ink = stack_core_ink(px, 185);
                    if ink != 0
                        && has_dark_contrast_neighbor(&eff_rgba, cw, ch, x, y, contrast_radius)
                    {
                        mask[idx] = ink;
                        bright_count += 1;
                        grow_queue.push_back((x, y, ink));
                    }
                }
            }
        }
        // On sharp native frames (`!soft_fallback`), grow strictly 1 hop from core pixels so
        // bright icon speculars cannot chain into digits; on soft 1080p/1125p upscaled frames
        // (`soft_fallback`), continue 8-connected growth down softened 1px dark-outlined stems.
        while let Some((cx, cy, ink)) = grow_queue.pop_front() {
            let y_lo = cy.saturating_sub(1);
            let y_hi = (cy + 1).min(rh - 1);
            let x_lo = cx.saturating_sub(1);
            let x_hi = (cx + 1).min(rw - 1);
            for ny in y_lo..=y_hi {
                for nx in x_lo..=x_hi {
                    let nidx = ny * rw + nx;
                    if mask[nidx] != 0 {
                        continue;
                    }
                    let npx = cell_pixel(&eff_rgba, cw, nx, ny);
                    let aa_ok = if soft_fallback && ink == 1 {
                        let red = u16::from(npx[0]);
                        let green = u16::from(npx[1]);
                        let blue = u16::from(npx[2]);
                        let chroma = red
                            .max(green)
                            .max(blue)
                            .saturating_sub(red.min(green).min(blue));
                        pixel_luma(npx) >= 165.0
                            && red >= 145
                            && green >= 145
                            && blue >= 130
                            && chroma < 50
                    } else {
                        is_stack_aa_pixel_for_ink(npx, ink)
                    };
                    if aa_ok
                        && has_dark_contrast_neighbor(&eff_rgba, cw, ch, nx, ny, contrast_radius)
                    {
                        mask[nidx] = ink;
                        bright_count += 1;
                        if soft_fallback {
                            grow_queue.push_back((nx, ny, ink));
                        }
                    }
                }
            }
        }
    }

    let pass1 = decode_stack_from_mask(
        &eff_rgba,
        cw,
        ch,
        rw,
        rh,
        contrast_radius,
        upscaled,
        &mask,
        bright_count,
    );

    // Second-pass 8-connected stroke recovery for >=44px crops when pass 1 saw strokes but
    // returned Uncertain or low-confidence Known (< 0.72). Never runs on NoDigits.
    let needs_recovery = w >= 44
        && h >= 44
        && match pass1.status {
            StackRead::NoDigits => false,
            StackRead::Uncertain => true,
            StackRead::Known(_) => pass1.confidence < MIN_STACK_RECOVERY_CONFIDENCE,
        };
    if !needs_recovery {
        return pass1;
    }

    let mut mask2 = vec![0u8; rw * rh];
    let mut bright2 = 0usize;
    let mut grow_queue: VecDeque<(usize, usize)> = VecDeque::new();
    for y in 0..rh {
        for x in 0..rw {
            let px = cell_pixel(&eff_rgba, cw, x, y);
            if stack_core_ink(px, 215) == 1
                && has_dark_contrast_neighbor(&eff_rgba, cw, ch, x, y, contrast_radius)
            {
                mask2[y * rw + x] = 1;
                bright2 += 1;
                grow_queue.push_back((x, y));
            }
        }
    }
    while let Some((cx, cy)) = grow_queue.pop_front() {
        let y_lo = cy.saturating_sub(1);
        let y_hi = (cy + 1).min(rh - 1);
        let x_lo = cx.saturating_sub(1);
        let x_hi = (cx + 1).min(rw - 1);
        for ny in y_lo..=y_hi {
            for nx in x_lo..=x_hi {
                let nidx = ny * rw + nx;
                if mask2[nidx] != 0 {
                    continue;
                }
                let npx = cell_pixel(&eff_rgba, cw, nx, ny);
                let red = u16::from(npx[0]);
                let green = u16::from(npx[1]);
                let blue = u16::from(npx[2]);
                let cmin = red.min(green).min(blue);
                let cmax = red.max(green).max(blue);
                let chroma = cmax.saturating_sub(cmin);
                if cmin >= 165
                    && chroma < 45
                    && has_dark_contrast_neighbor(&eff_rgba, cw, ch, nx, ny, contrast_radius)
                {
                    mask2[nidx] = 1;
                    bright2 += 1;
                    grow_queue.push_back((nx, ny));
                }
            }
        }
    }

    let pass2 = decode_stack_from_mask(
        &eff_rgba,
        cw,
        ch,
        rw,
        rh,
        contrast_radius,
        upscaled,
        &mask2,
        bright2,
    );
    if matches!(pass2.status, StackRead::Known(_))
        && pass2.confidence >= MIN_STACK_RECOVERY_CONFIDENCE
    {
        pass2
    } else {
        pass1
    }
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn decode_stack_from_mask(
    eff_rgba: &[u8],
    cw: usize,
    ch: usize,
    rw: usize,
    rh: usize,
    contrast_radius: usize,
    upscaled: bool,
    mask: &[u8],
    bright_count: usize,
) -> StackOcrReading {
    let empty = StackOcrReading {
        status: StackRead::NoDigits,
        count: None,
        raw_text: String::new(),
        is_approximate: false,
        confidence: 0.0,
    };

    if bright_count < 6 {
        return empty;
    }

    // 8-connected components labeling (same ink class per component).
    let mut labels = vec![0u16; rw * rh];
    let mut boxes: Vec<ComponentBox> = Vec::new();
    let mut queue: VecDeque<(usize, usize)> = VecDeque::new();
    let mut next_id = 1u16;

    for y in 0..rh {
        for x in 0..rw {
            let idx = y * rw + x;
            let comp_ink = mask[idx];
            if comp_ink == 0 || labels[idx] != 0 {
                continue;
            }
            let cid = next_id;
            next_id = next_id.saturating_add(1);
            labels[idx] = cid;
            queue.push_back((x, y));

            let mut min_x = x;
            let mut max_x = x;
            let mut min_y = y;
            let mut max_y = y;
            let mut area = 0usize;

            while let Some((cx, cy)) = queue.pop_front() {
                area += 1;
                min_x = min_x.min(cx);
                max_x = max_x.max(cx);
                min_y = min_y.min(cy);
                max_y = max_y.max(cy);

                let y_lo = cy.saturating_sub(1);
                let y_hi = (cy + 1).min(rh - 1);
                let x_lo = cx.saturating_sub(1);
                let x_hi = (cx + 1).min(rw - 1);
                for ny in y_lo..=y_hi {
                    for nx in x_lo..=x_hi {
                        let nidx = ny * rw + nx;
                        if mask[nidx] == comp_ink && labels[nidx] == 0 {
                            labels[nidx] = cid;
                            queue.push_back((nx, ny));
                        }
                    }
                }
            }

            boxes.push(ComponentBox {
                min_x,
                min_y,
                max_x,
                max_y,
                area,
                id: cid,
                ink: comp_ink,
            });
        }
    }

    // Stack digits start near the top-left of the cell (within left 35%, top 22% of the cell).
    let max_start_x = (cw * 35) / 100;
    let max_start_y = ((ch * 22) / 100).max(8);
    let max_glyph_h = boxes
        .iter()
        .filter(|b| b.min_x <= max_start_x && b.min_y <= max_start_y)
        .map(|b| b.max_y - b.min_y + 1)
        .filter(|&bh| bh >= 6 && bh <= rh.min(34))
        .max()
        .unwrap_or(0);
    if max_glyph_h < 6 {
        return empty;
    }

    let punct_max_w = if upscaled { 6 } else { 4 };
    let punct_max_h = if upscaled { 7 } else { 5 };
    let baseline_tol = if upscaled { 4 } else { 2 };
    let mut glyphs: Vec<ComponentBox> = boxes
        .into_iter()
        .filter(|b| {
            let bw = b.max_x - b.min_x + 1;
            let bh = b.max_y - b.min_y + 1;
            let is_clipped_edge = b.max_x + 1 >= rw && b.area >= 2;
            let is_punct = bw <= punct_max_w && bh <= punct_max_h && b.area >= 2;
            let is_digit_sized = bh * 2 >= max_glyph_h && bw <= max_glyph_h * 2 && b.area >= 5;
            is_digit_sized || is_punct || is_clipped_edge
        })
        .collect();

    if glyphs.is_empty() {
        return empty;
    }

    glyphs.sort_unstable_by_key(|b| (b.min_x, b.min_y));
    let Some(anchor_idx) = glyphs.iter().position(|b| {
        let bh = b.max_y - b.min_y + 1;
        b.min_x <= max_start_x && b.min_y <= max_start_y && bh * 2 >= max_glyph_h
    }) else {
        return empty;
    };
    let anchor = glyphs[anchor_idx];
    let anchor_h = anchor.max_y - anchor.min_y + 1;
    let y_tol = if upscaled { 4 } else { 3 };
    let max_gap = ((anchor_h as f32) * 0.48).max(5.0).round() as usize;

    let mut kept_glyphs = Vec::with_capacity(glyphs.len());
    for g in glyphs.into_iter().skip(anchor_idx) {
        if g.ink != anchor.ink {
            continue;
        }
        let bw = g.max_x - g.min_x + 1;
        let bh = g.max_y - g.min_y + 1;
        let is_clipped_edge = g.max_x + 1 >= rw;
        let is_punct =
            !is_clipped_edge && bw <= punct_max_w && bh <= punct_max_h && bh * 2 < max_glyph_h;
        let aligned = if is_clipped_edge {
            g.min_y <= anchor.max_y + y_tol && g.max_y + y_tol >= anchor.min_y
        } else if is_punct {
            g.min_y >= anchor.min_y + anchor_h / 2
                && g.max_y + baseline_tol >= anchor.max_y
                && g.max_y <= anchor.max_y + baseline_tol + 1
        } else {
            g.min_y.abs_diff(anchor.min_y) <= y_tol && g.max_y.abs_diff(anchor.max_y) <= y_tol
        };
        if !aligned {
            continue;
        }
        if let Some(prev) = kept_glyphs.last() {
            let prev: &ComponentBox = prev;
            let gap = g.min_x.saturating_sub(prev.max_x);
            if gap > max_gap {
                break;
            }
        }
        kept_glyphs.push(g);
    }

    let baseline_y = kept_glyphs
        .iter()
        .filter(|b| (b.max_y - b.min_y + 1) * 2 >= max_glyph_h)
        .map(|b| b.max_y)
        .max()
        .unwrap_or(anchor.max_y);

    let mut tokens: Vec<StackToken> = Vec::with_capacity(kept_glyphs.len());
    for &g in &kept_glyphs {
        let bw = g.max_x - g.min_x + 1;
        let bh = g.max_y - g.min_y + 1;
        if g.max_x + 1 >= rw {
            // Digit clipped against the right edge of the ROI -> never fabricate a truncated count.
            tokens.push(StackToken::Unreadable);
            continue;
        }
        if bw <= punct_max_w
            && bh <= punct_max_h
            && bh * 2 < max_glyph_h
            && g.max_y + baseline_tol >= baseline_y
        {
            tokens.push(StackToken::Punct(if bh > bw { ',' } else { '.' }));
            continue;
        }
        match classify_glyph(&labels, rw, g, MIN_GLYPH_SCORE) {
            Some(('k', conf)) => tokens.push(StackToken::K(conf)),
            Some((ch, conf)) => tokens.push(StackToken::Digit(ch, conf)),
            None => tokens.push(StackToken::Unreadable),
        }
    }

    // Discard stray trailing punctuation glints cleanly instead of producing `"1,"` / `"1.."`,
    // and trim `kept_glyphs` in lockstep so trailing glints never inflate `seq_max_x`.
    // Retain the first popped separator so dimmed continuations (`.1k` / `,100`) still fail safely.
    let pre_trim_len = tokens.len();
    while matches!(tokens.last(), Some(StackToken::Punct(_))) {
        tokens.pop();
    }
    let first_popped_punct = (tokens.len() < pre_trim_len
        && matches!(tokens.last(), Some(StackToken::Digit(_, _))))
    .then(|| kept_glyphs[tokens.len()]);
    kept_glyphs.truncate(tokens.len());

    let mut seq_min_x = usize::MAX;
    let mut seq_max_x = 0usize;
    let mut seq_min_y = usize::MAX;
    let mut seq_max_y = 0usize;
    for &g in &kept_glyphs {
        seq_min_x = seq_min_x.min(g.min_x);
        seq_max_x = seq_max_x.max(g.max_x);
        let bh = g.max_y - g.min_y + 1;
        if bh * 2 >= max_glyph_h {
            seq_min_y = seq_min_y.min(g.min_y);
            seq_max_y = seq_max_y.max(g.max_y);
        }
    }
    if seq_min_y == usize::MAX {
        seq_min_y = anchor.min_y;
        seq_max_y = anchor.max_y;
    }
    let max_adj_dx = ((anchor_h as f32) * 0.65).round() as usize;
    let has_uncounted_neighbor = !kept_glyphs.is_empty()
        && has_adjacent_uncounted_stack_digit(
            eff_rgba,
            cw,
            ch,
            rw,
            rh,
            contrast_radius,
            upscaled,
            anchor.ink,
            mask,
            &labels,
            &kept_glyphs,
            first_popped_punct,
            seq_min_x,
            seq_max_x,
            seq_min_y,
            seq_max_y,
            max_adj_dx,
            max_gap,
            y_tol,
            max_glyph_h,
        );

    let mut raw_text = String::with_capacity(tokens.len());
    let mut min_conf = 1.0f32;
    let mut unreadable = false;
    let mut non_punct_count = 0usize;

    for (idx, &tok) in tokens.iter().enumerate() {
        match tok {
            StackToken::Digit(ch, conf) => {
                non_punct_count += 1;
                raw_text.push(ch);
                min_conf = min_conf.min(conf);
            }
            StackToken::K(conf) => {
                non_punct_count += 1;
                raw_text.push('k');
                min_conf = min_conf.min(conf);
            }
            StackToken::Punct(ch) => {
                let tail = &tokens[(idx + 1)..];
                let followed_by_3_digits = tail.len() >= 3
                    && tail[..3]
                        .iter()
                        .all(|t| matches!(t, StackToken::Digit(_, _)))
                    && !matches!(tail.get(3), Some(StackToken::Digit(_, _)));
                let followed_by_short_k = (tail.len() == 2
                    && matches!(tail[0], StackToken::Digit(_, _))
                    && matches!(tail[1], StackToken::K(_)))
                    || (tail.len() == 3
                        && matches!(tail[0], StackToken::Digit(_, _))
                        && matches!(tail[1], StackToken::Digit(_, _))
                        && matches!(tail[2], StackToken::K(_)));

                if followed_by_3_digits {
                    raw_text.push(',');
                } else if followed_by_short_k {
                    raw_text.push(ch);
                } else {
                    // Internal punctuation outside valid `,ddd` / `.dk` context -> fail safely.
                    raw_text.push(ch);
                    unreadable = true;
                }
            }
            StackToken::Unreadable => {
                non_punct_count += 1;
                unreadable = true;
                min_conf = 0.0;
            }
        }
    }

    if non_punct_count == 0 {
        return empty;
    }

    let has_k = tokens.iter().any(|t| matches!(t, StackToken::K(_)));
    let has_punct = tokens.iter().any(|t| matches!(t, StackToken::Punct(_)));
    let has_missing_k_dot = has_k
        && !has_punct
        && !unreadable
        && !has_uncounted_neighbor
        && has_uncounted_k_decimal_dot(
            eff_rgba,
            cw,
            ch,
            rw,
            rh,
            contrast_radius,
            upscaled,
            anchor.ink,
            mask,
            &labels,
            &kept_glyphs,
            &tokens,
            seq_min_y,
            seq_max_y,
            baseline_y,
            punct_max_w,
            punct_max_h,
            baseline_tol,
        );

    if has_uncounted_neighbor || has_missing_k_dot || unreadable || raw_text.is_empty() {
        return StackOcrReading {
            status: StackRead::Uncertain,
            count: None,
            raw_text,
            is_approximate: false,
            confidence: if has_uncounted_neighbor || has_missing_k_dot {
                0.0
            } else {
                min_conf
            },
        };
    }

    match parse_stack_text_u32(&raw_text) {
        Some((count, is_approximate)) => StackOcrReading {
            status: StackRead::Known(count),
            count: Some(count),
            raw_text,
            is_approximate,
            confidence: min_conf,
        },
        None => StackOcrReading {
            status: StackRead::Uncertain,
            count: None,
            raw_text,
            is_approximate: false,
            confidence: min_conf.min(0.4),
        },
    }
}

fn resample_glyph_mask(labels: &[u16], stride: usize, b: ComponentBox) -> u128 {
    let bw = (b.max_x - b.min_x + 1) as f32;
    let bh = (b.max_y - b.min_y + 1) as f32;
    let mut out = 0u128;

    for gy in 0..GLYPH_H {
        let sy = b.min_y + ((((gy as f32) + 0.5) / (GLYPH_H as f32)) * bh).floor() as usize;
        let sy = sy.min(b.max_y);
        for gx in 0..GLYPH_W {
            let sx = b.min_x + ((((gx as f32) + 0.5) / (GLYPH_W as f32)) * bw).floor() as usize;
            let sx = sx.min(b.max_x);
            if labels[sy * stride + sx] == b.id {
                out |= 1u128 << (gy * GLYPH_W + gx);
            }
        }
    }
    out
}

#[inline]
fn score_bitmask(a: u128, b: u128) -> f32 {
    let union = (a | b).count_ones();
    let na = a.count_ones();
    let nb = b.count_ones();
    if union == 0 || na == 0 || nb == 0 {
        return 0.0;
    }
    let inter = (a & b).count_ones() as f32;
    let iou = inter / (union as f32);
    let cos = inter / ((na as f32).sqrt() * (nb as f32).sqrt());
    0.55 * iou + 0.45 * cos
}

#[inline]
const fn glyph_class_index(ch: char) -> Option<usize> {
    match ch {
        '0'..='9' => Some((ch as usize) - ('0' as usize)),
        'k' => Some(10),
        _ => None,
    }
}

#[inline]
const fn glyph_class_char(idx: usize) -> char {
    const CHARS: [char; 11] = ['0', '1', '2', '3', '4', '5', '6', '7', '8', '9', 'k'];
    CHARS[idx]
}

/// Verifies actual `'1'` glyph geometry (continuous narrow stem plus a top-left beak/serif or
/// bottom foot) so arbitrary uniform vertical white bars are never mistaken for `'1'`.
fn has_one_glyph_geometry(labels: &[u16], stride: usize, b: ComponentBox) -> bool {
    let bw = b.max_x - b.min_x + 1;
    let bh = b.max_y - b.min_y + 1;
    // Allow 2px width for bilinear-softened 1080p `'1'` (1px stem + 2px top-left beak).
    if bw < 2 || bh < 8 {
        return false;
    }

    let fill_ratio = (b.area as f32) / ((bw * bh) as f32);
    if fill_ratio >= 0.88 {
        return false;
    }

    let top_end = (bh / 3).max(2);
    let stem_start = top_end;
    let stem_end = ((bh * 5) / 6).max(stem_start + 1).min(bh);
    let bot_start = (bh * 3) / 4;

    let mut top_min_x = usize::MAX;
    let mut stem_w_sum = 0usize;
    let mut stem_left_sum = 0usize;
    let mut stem_rows = 0usize;
    let mut bot_max_w = 0usize;

    for r in 0..bh {
        let y = b.min_y + r;
        let mut r_min = usize::MAX;
        let mut r_max = 0usize;
        let mut r_cnt = 0usize;
        for x in b.min_x..=b.max_x {
            if labels[y * stride + x] == b.id {
                r_min = r_min.min(x);
                r_max = r_max.max(x);
                r_cnt += 1;
            }
        }
        if r_cnt == 0 {
            if (stem_start..stem_end).contains(&r) {
                return false;
            }
            continue;
        }
        let r_span = r_max - r_min + 1;
        if r < top_end {
            top_min_x = top_min_x.min(r_min);
        }
        if (stem_start..stem_end).contains(&r) {
            stem_w_sum += r_span;
            stem_left_sum += r_min;
            stem_rows += 1;
        }
        if r >= bot_start {
            bot_max_w = bot_max_w.max(r_span);
        }
    }

    if stem_rows == 0 || top_min_x == usize::MAX {
        return false;
    }

    let mean_stem_w = (stem_w_sum as f32) / (stem_rows as f32);
    let mean_stem_left = (stem_left_sum as f32) / (stem_rows as f32);

    // Stem must be narrower than total glyph width (proving a serif/beak or foot overhang).
    if mean_stem_w > (bw as f32) * 0.78 {
        return false;
    }

    let has_top_left_beak = (top_min_x as f32) + 0.35 < mean_stem_left;
    let has_bottom_foot = (bot_max_w as f32) > mean_stem_w + 0.5;
    has_top_left_beak || has_bottom_foot
}

fn classify_glyph(
    labels: &[u16],
    stride: usize,
    b: ComponentBox,
    min_score: f32,
) -> Option<(char, f32)> {
    let bw = (b.max_x - b.min_x + 1) as f32;
    let bh = (b.max_y - b.min_y + 1) as f32;
    let aspect = bw / bh.max(1.0);
    let fill_ratio = (b.area as f32) / (bw * bh).max(1.0);

    // Reject 1px hairlines and solid filled rectangles/bars (no real digit has >= 88% bbox fill).
    if bw < 2.0 || bh < 7.0 || fill_ratio >= 0.88 {
        return None;
    }

    let sample = resample_glyph_mask(labels, stride, b);
    let mut class_best = [-1.0f32; 11];

    for &(ch, tmpl_mask) in DIGIT_TEMPLATE_MASKS
        .iter()
        .chain(FONTIN_PRIMARY_MASKS.iter())
    {
        if let Some(cls) = glyph_class_index(ch) {
            let s = score_bitmask(sample, tmpl_mask);
            if s > class_best[cls] {
                class_best[cls] = s;
            }
        }
    }

    let mut best_cls = 0usize;
    let mut best_score = -1.0f32;
    let mut second_score = -1.0f32;
    for (cls, &score) in class_best.iter().enumerate() {
        if score > best_score {
            second_score = best_score;
            best_score = score;
            best_cls = cls;
        } else if score > second_score {
            second_score = score;
        }
    }
    let best_char = glyph_class_char(best_cls);

    if best_char == '1' {
        if aspect > 0.65 || !has_one_glyph_geometry(labels, stride, b) {
            return None;
        }
    } else if bw < 3.0 {
        return None;
    }

    if best_score < min_score || (best_score - second_score) < MIN_GLYPH_MARGIN {
        return None;
    }

    Some((best_char, best_score))
}

/// Parses recognized stack text such as `"1"`, `"34"`, `"1,250"`, `"1.2k"`, `"1,2k"`, `"5k"`.
/// Returns `(count, is_approximate)`.
#[must_use]
pub fn parse_stack_text_u32(raw: &str) -> Option<(u32, bool)> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(prefix) = trimmed.strip_suffix('k') {
        let normalized = prefix.replace(',', ".");
        let val: f64 = normalized.parse().ok()?;
        if !val.is_finite() || val <= 0.0 {
            return None;
        }
        let approx = (val * 1_000.0).round();
        if approx > f64::from(u32::MAX) || approx < 1.0 {
            return None;
        }
        return Some((approx as u32, true));
    }

    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        let val = trimmed.parse::<u32>().ok()?;
        return (val > 0).then_some((val, false));
    }

    let sep = if trimmed.contains(',') && !trimmed.contains('.') {
        ','
    } else if trimmed.contains('.') && !trimmed.contains(',') {
        '.'
    } else {
        return None;
    };
    let parts: Vec<&str> = trimmed.split(sep).collect();
    if parts.len() < 2
        || parts[0].is_empty()
        || parts[0].len() > 3
        || !parts[0].bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    if parts[1..]
        .iter()
        .any(|p| p.len() != 3 || !p.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let digits_only: String = parts.concat();
    let val = digits_only.parse::<u32>().ok()?;
    (val > 0).then_some((val, false))
}

// ============================================================================
// Pure-Rust Bottom-Right Roman Tier Numeral OCR (`I`..`V` Short, `I`..`XX` Extended)
// ============================================================================

const ROMAN_V_TEMPLATES: &[[&str; GLYPH_H]] = &[
    [
        "##....##", "##....##", "##....##", ".##..##.", ".##..##.", ".##..##.", "..####..",
        "..####..", "..####..", "...##...", "...##...", "...##...",
    ],
    [
        "##....##", "##....##", ".##...##", ".##..##.", ".##..##.", "..#..##.", "..##.##.",
        "..##.#..", "...###..", "...###..", "...##...", "...##...",
    ],
];

const ROMAN_X_TEMPLATES: &[[&str; GLYPH_H]] = &[
    [
        "##....##", "##....##", ".##..##.", ".##..##.", "..####..", "...##...", "...##...",
        "..####..", ".##..##.", ".##..##.", "##....##", "##....##",
    ],
    [
        "###..###", ".##..##.", ".##..##.", "..####..", "..####..", "...##...", "..####..",
        "..####..", ".##..##.", ".##..##.", ".##..##.", "###..###",
    ],
    [
        "##....##", ".##..##.", ".##..##.", "..#..#..", "..####..", "...##...", "...##...",
        "..####..", "..#..#..", ".##..##.", ".##..##.", "##....##",
    ],
];

/// Bright neutral white or gold-white core pixel check for bottom-right `PoE` 2 tier Roman numerals.
/// Rejects colored overlays such as red Waystone tier numerals (`XV`).
#[inline]
fn is_roman_core_pixel(rgba: [u8; 4]) -> bool {
    let r = u16::from(rgba[0]);
    let g = u16::from(rgba[1]);
    let b = u16::from(rgba[2]);
    let cmin = r.min(g).min(b);
    let cmax = r.max(g).max(b);
    let chroma = cmax.saturating_sub(cmin);

    let is_neutral_white = cmin >= 210 && chroma < 45;
    let is_gold_white =
        r >= 215 && g >= 195 && b >= 145 && r >= b && r.saturating_sub(g) <= 30 && chroma <= 85;
    is_neutral_white || is_gold_white
}

#[inline]
fn is_roman_soft_pixel(rgba: [u8; 4]) -> bool {
    let r = u16::from(rgba[0]);
    let g = u16::from(rgba[1]);
    let b = u16::from(rgba[2]);
    let cmin = r.min(g).min(b);
    let cmax = r.max(g).max(b);
    let chroma = cmax.saturating_sub(cmin);

    let is_neutral_white = cmin >= 165 && chroma < 45;
    let is_gold_white =
        r >= 170 && g >= 155 && b >= 120 && r >= b && r.saturating_sub(g) <= 30 && chroma <= 85;
    is_neutral_white || is_gold_white
}

#[allow(clippy::too_many_arguments)]
fn collect_soft_roman_boxes(
    eff_rgba: &[u8],
    cw: usize,
    ch: usize,
    rx0: usize,
    ry0: usize,
    rw: usize,
    rh: usize,
    contrast_radius: usize,
    core_mask: &[u8],
    excluded_labels: Option<(&[u16], &[ComponentBox])>,
) -> (Vec<ComponentBox>, Vec<u16>) {
    let mut soft_mask = vec![false; rw * rh];
    for y in 0..rh {
        for x in 0..rw {
            let idx = y * rw + x;
            if let Some((labels, line)) = excluded_labels {
                let cid = labels[idx];
                if cid != 0 && line.iter().any(|g| g.id == cid) {
                    continue;
                }
            }
            if core_mask[idx] != 0 {
                soft_mask[idx] = true;
            } else {
                let px = cell_pixel(eff_rgba, cw, rx0 + x, ry0 + y);
                if is_roman_soft_pixel(px)
                    && has_dark_contrast_neighbor(
                        eff_rgba,
                        cw,
                        ch,
                        rx0 + x,
                        ry0 + y,
                        contrast_radius,
                    )
                {
                    soft_mask[idx] = true;
                }
            }
        }
    }

    let mut soft_labels = vec![0u16; rw * rh];
    let mut queue: VecDeque<(usize, usize)> = VecDeque::new();
    let mut out = Vec::new();
    let mut next_id = 1u16;
    for y in 0..rh {
        for x in 0..rw {
            let idx = y * rw + x;
            if !soft_mask[idx] || soft_labels[idx] != 0 {
                continue;
            }
            let cid = next_id;
            next_id = next_id.saturating_add(1);
            soft_labels[idx] = cid;
            queue.push_back((x, y));

            let mut min_x = x;
            let mut max_x = x;
            let mut min_y = y;
            let mut max_y = y;
            let mut area = 0usize;

            while let Some((cx, cy)) = queue.pop_front() {
                area += 1;
                min_x = min_x.min(cx);
                max_x = max_x.max(cx);
                min_y = min_y.min(cy);
                max_y = max_y.max(cy);

                let y_lo = cy.saturating_sub(1);
                let y_hi = (cy + 1).min(rh - 1);
                let x_lo = cx.saturating_sub(1);
                let x_hi = (cx + 1).min(rw - 1);
                for ny in y_lo..=y_hi {
                    for nx in x_lo..=x_hi {
                        let nidx = ny * rw + nx;
                        if soft_mask[nidx] && soft_labels[nidx] == 0 {
                            soft_labels[nidx] = cid;
                            queue.push_back((nx, ny));
                        }
                    }
                }
            }

            out.push(ComponentBox {
                min_x,
                min_y,
                max_x,
                max_y,
                area,
                id: cid,
                ink: 1,
            });
        }
    }
    (out, soft_labels)
}

#[inline]
fn is_roman_aa_pixel(rgba: [u8; 4]) -> bool {
    let r = u16::from(rgba[0]);
    let g = u16::from(rgba[1]);
    let b = u16::from(rgba[2]);
    let cmin = r.min(g).min(b);
    let cmax = r.max(g).max(b);
    let chroma = cmax.saturating_sub(cmin);
    let luma = pixel_luma(rgba);

    luma >= 150.0 && r >= 135 && g >= 130 && b >= 110 && chroma <= 75 && r.saturating_sub(g) <= 35
}

fn is_roman_i_glyph(labels: &[u16], stride: usize, b: ComponentBox) -> bool {
    let bw = b.max_x - b.min_x + 1;
    let bh = b.max_y - b.min_y + 1;
    if bw < 2 || bh < 8 {
        return false;
    }
    let aspect = (bw as f32) / (bh as f32);
    let fill = (b.area as f32) / ((bw * bh) as f32);
    if aspect > 0.48 || fill < 0.48 {
        return false;
    }

    let mid_start = bh / 5;
    let mid_end = ((bh * 4) / 5).max(mid_start + 1);
    let mut mid_span_sum = 0usize;
    let mut mid_rows = 0usize;
    for r in mid_start..mid_end {
        let y = b.min_y + r;
        let mut r_min = usize::MAX;
        let mut r_max = 0usize;
        for x in b.min_x..=b.max_x {
            if labels[y * stride + x] == b.id {
                r_min = r_min.min(x);
                r_max = r_max.max(x);
            }
        }
        if r_min == usize::MAX {
            return false;
        }
        mid_span_sum += r_max - r_min + 1;
        mid_rows += 1;
    }
    mid_rows > 0 && ((mid_span_sum as f32) / (mid_rows as f32)) <= (bh as f32) * 0.42
}

fn is_roman_v_glyph(labels: &[u16], stride: usize, b: ComponentBox) -> bool {
    let bw = b.max_x - b.min_x + 1;
    let bh = b.max_y - b.min_y + 1;
    if bw < 5 || bh < 8 {
        return false;
    }
    let aspect = (bw as f32) / (bh as f32);
    let fill = (b.area as f32) / ((bw * bh) as f32);
    if !(0.46..=1.20).contains(&aspect) || fill >= 0.80 {
        return false;
    }

    let top_end = (bh / 3).max(2);
    let bot_start = (bh * 2) / 3;
    let mut top_max_span = 0usize;
    let mut top_has_split = false;
    let mut bot_min_span = usize::MAX;

    for r in 0..bh {
        let y = b.min_y + r;
        let mut r_min = usize::MAX;
        let mut r_max = 0usize;
        let mut runs = 0usize;
        let mut in_run = false;
        for x in b.min_x..=b.max_x {
            let on = labels[y * stride + x] == b.id;
            if on {
                r_min = r_min.min(x);
                r_max = r_max.max(x);
                if !in_run {
                    runs += 1;
                    in_run = true;
                }
            } else {
                in_run = false;
            }
        }
        if r_min == usize::MAX {
            continue;
        }
        let span = r_max - r_min + 1;
        if r < top_end {
            top_max_span = top_max_span.max(span);
            if runs >= 2 {
                top_has_split = true;
            }
        }
        if r >= bot_start {
            bot_min_span = bot_min_span.min(span);
        }
    }

    if !top_has_split
        || top_max_span < 5
        || bot_min_span == usize::MAX
        || (bot_min_span as f32) > (top_max_span as f32) * 0.65
    {
        return false;
    }

    let sample = resample_glyph_mask(labels, stride, b);
    let best_v = ROMAN_V_TEMPLATES
        .iter()
        .map(|rows| score_bitmask(sample, pack_template_rows(rows)))
        .fold(0.0f32, f32::max);
    best_v >= 0.56
}

fn is_roman_x_glyph(labels: &[u16], stride: usize, b: ComponentBox) -> bool {
    let bw = b.max_x - b.min_x + 1;
    let bh = b.max_y - b.min_y + 1;
    if bw < 5 || bh < 8 {
        return false;
    }
    let aspect = (bw as f32) / (bh as f32);
    let fill = (b.area as f32) / ((bw * bh) as f32);
    if !(0.46..=1.20).contains(&aspect) || fill >= 0.80 {
        return false;
    }

    let top_end = (bh / 3).max(2);
    let bot_start = (bh * 2) / 3;
    let mid_start = bh / 4;
    let mid_end = ((bh * 3) / 4).max(mid_start + 1);

    let mut top_max_span = 0usize;
    let mut top_has_split = false;
    let mut bot_max_span = 0usize;
    let mut bot_has_split = false;
    let mut mid_min_span = usize::MAX;

    for r in 0..bh {
        let y = b.min_y + r;
        let mut r_min = usize::MAX;
        let mut r_max = 0usize;
        let mut runs = 0usize;
        let mut in_run = false;
        for x in b.min_x..=b.max_x {
            let on = labels[y * stride + x] == b.id;
            if on {
                r_min = r_min.min(x);
                r_max = r_max.max(x);
                if !in_run {
                    runs += 1;
                    in_run = true;
                }
            } else {
                in_run = false;
            }
        }
        if r_min == usize::MAX {
            continue;
        }
        let span = r_max - r_min + 1;
        if r < top_end {
            top_max_span = top_max_span.max(span);
            if runs >= 2 {
                top_has_split = true;
            }
        }
        if r >= bot_start {
            bot_max_span = bot_max_span.max(span);
            if runs >= 2 {
                bot_has_split = true;
            }
        }
        if r >= mid_start && r < mid_end {
            mid_min_span = mid_min_span.min(span);
        }
    }

    let end_min_span = top_max_span.min(bot_max_span);
    if !top_has_split
        || !bot_has_split
        || end_min_span < 5
        || mid_min_span == usize::MAX
        || (mid_min_span as f32) > (end_min_span as f32) * 0.72
    {
        return false;
    }

    let sample = resample_glyph_mask(labels, stride, b);
    let best_x = ROMAN_X_TEMPLATES
        .iter()
        .map(|rows| score_bitmask(sample, pack_template_rows(rows)))
        .fold(0.0f32, f32::max);
    let best_v = ROMAN_V_TEMPLATES
        .iter()
        .map(|rows| score_bitmask(sample, pack_template_rows(rows)))
        .fold(0.0f32, f32::max);
    best_x >= 0.56 && best_x >= best_v + 0.12
}

#[inline]
fn is_roman_faint_remnant_pixel(rgba: [u8; 4]) -> bool {
    if is_roman_aa_pixel(rgba) || is_roman_soft_pixel(rgba) || is_roman_core_pixel(rgba) {
        return true;
    }
    let r = u16::from(rgba[0]);
    let g = u16::from(rgba[1]);
    let b = u16::from(rgba[2]);
    let cmin = r.min(g).min(b);
    let cmax = r.max(g).max(b);
    let chroma = cmax.saturating_sub(cmin);
    let luma = pixel_luma(rgba);

    luma >= 115.0 && r >= 105 && g >= 100 && b >= 85 && chroma <= 75 && r.saturating_sub(g) <= 35
}

/// Strict `V` check for [`TierNumeralMode::Extended`] that stays completely disjoint from `X`:
/// requires [`is_roman_v_glyph`], minimum extended height (`>= max(15% of ch, 9)`), no re-widening
/// after a middle pinch, single bottom run (no bottom split), narrower bottom than top, and a
/// clear template margin over [`ROMAN_X_TEMPLATES`].
fn is_roman_v_glyph_extended(labels: &[u16], stride: usize, ch: usize, b: ComponentBox) -> bool {
    let bh = b.max_y - b.min_y + 1;
    let min_v_h = ((ch * 15) / 100).max(9);
    if bh < min_v_h || !is_roman_v_glyph(labels, stride, b) {
        return false;
    }
    let top_end = (bh / 3).max(2);
    let mid_start = bh / 2;
    let bot_start = (bh * 2) / 3;
    let last_rows_start = bh.saturating_sub(2).max(bot_start);
    let mut top_max_span = 0usize;
    let mut last_max_span = 0usize;
    let mut min_span_so_far = usize::MAX;
    let mut pinch_min_x = 0usize;
    let mut pinch_max_x = usize::MAX;

    for r in 0..bh {
        let y = b.min_y + r;
        let mut r_min = usize::MAX;
        let mut r_max = 0usize;
        let mut runs = 0usize;
        let mut in_run = false;
        for x in b.min_x..=b.max_x {
            let on = labels[y * stride + x] == b.id;
            if on {
                r_min = r_min.min(x);
                r_max = r_max.max(x);
                if !in_run {
                    runs += 1;
                    in_run = true;
                }
            } else {
                in_run = false;
            }
        }
        if r_min == usize::MAX {
            continue;
        }
        let span = r_max - r_min + 1;
        if r < top_end {
            top_max_span = top_max_span.max(span);
        }
        if r >= bot_start && runs >= 2 {
            return false;
        }
        if r >= mid_start && min_span_so_far != usize::MAX {
            let widened_both_sides = r_min < pinch_min_x && r_max > pinch_max_x;
            if span > min_span_so_far + 1 || widened_both_sides {
                return false;
            }
        }
        if r >= top_end && span < min_span_so_far {
            min_span_so_far = span;
            pinch_min_x = r_min;
            pinch_max_x = r_max;
        }
        if r >= last_rows_start {
            last_max_span = last_max_span.max(span);
        }
    }
    if last_max_span == 0 || (last_max_span as f32) > (top_max_span as f32) * 0.65 {
        return false;
    }

    let sample = resample_glyph_mask(labels, stride, b);
    let best_v = ROMAN_V_TEMPLATES
        .iter()
        .map(|rows| score_bitmask(sample, pack_template_rows(rows)))
        .fold(0.0f32, f32::max);
    let best_x = ROMAN_X_TEMPLATES
        .iter()
        .map(|rows| score_bitmask(sample, pack_template_rows(rows)))
        .fold(0.0f32, f32::max);
    best_v >= best_x + 0.12
}

/// Inspects `1..=4px` directly below a `V` candidate's bottom row for faint/soft/AA dark-contrasted
/// Roman-hue pixels widening outward past the apex (remnants of bottom-eroded `X` lower legs).
#[allow(clippy::too_many_arguments)]
fn has_eroded_x_lower_remnants(
    eff_rgba: &[u8],
    cw: usize,
    ch: usize,
    rx0: usize,
    ry0: usize,
    labels: &[u16],
    rw: usize,
    g: ComponentBox,
    contrast_radius: usize,
) -> bool {
    let mut apex_min_x = usize::MAX;
    let mut apex_max_x = 0usize;
    for x in g.min_x..=g.max_x {
        if labels[g.max_y * rw + x] == g.id {
            apex_min_x = apex_min_x.min(x);
            apex_max_x = apex_max_x.max(x);
        }
    }
    if apex_min_x == usize::MAX {
        return false;
    }

    let abs_apex_min_x = rx0 + apex_min_x;
    let abs_apex_max_x = rx0 + apex_max_x;
    let apex_span = apex_max_x - apex_min_x + 1;
    let scan_x0 = (rx0 + g.min_x).saturating_sub(1);
    let scan_x1 = (rx0 + g.max_x + 1).min(cw.saturating_sub(1));

    let mut left_widening_px = 0usize;
    let mut right_widening_px = 0usize;
    let mut rem_min_x = usize::MAX;
    let mut rem_max_x = 0usize;

    for dy in 1..=4usize {
        let abs_y = ry0 + g.max_y + dy;
        if abs_y >= ch {
            break;
        }
        let mut row_min_x = usize::MAX;
        let mut row_max_x = 0usize;
        let mut row_runs = 0usize;
        let mut in_run = false;
        for abs_x in scan_x0..=scan_x1 {
            let px = cell_pixel(eff_rgba, cw, abs_x, abs_y);
            let on = is_roman_faint_remnant_pixel(px)
                && has_dark_contrast_neighbor(eff_rgba, cw, ch, abs_x, abs_y, contrast_radius);
            if on {
                row_min_x = row_min_x.min(abs_x);
                row_max_x = row_max_x.max(abs_x);
                rem_min_x = rem_min_x.min(abs_x);
                rem_max_x = rem_max_x.max(abs_x);
                if abs_x < abs_apex_min_x {
                    left_widening_px += 1;
                } else if abs_x > abs_apex_max_x {
                    right_widening_px += 1;
                }
                if !in_run {
                    row_runs += 1;
                    in_run = true;
                }
            } else {
                in_run = false;
            }
        }
        if row_runs >= 2 && row_max_x.saturating_sub(row_min_x) + 1 > apex_span + 1 {
            return true;
        }
    }

    left_widening_px >= 1
        && right_widening_px >= 1
        && rem_max_x.saturating_sub(rem_min_x) + 1 > apex_span + 1
}

fn parse_roman_numeral(s: &str, mode: TierNumeralMode) -> Option<u8> {
    match mode {
        TierNumeralMode::Short => match s {
            "I" => Some(1),
            "II" => Some(2),
            "III" => Some(3),
            "IV" => Some(4),
            "V" => Some(5),
            _ => None,
        },
        TierNumeralMode::Extended => match s {
            "I" => Some(1),
            "II" => Some(2),
            "III" => Some(3),
            "IV" => Some(4),
            "V" => Some(5),
            "VI" => Some(6),
            "VII" => Some(7),
            "VIII" => Some(8),
            "IX" => Some(9),
            "X" => Some(10),
            "XI" => Some(11),
            "XII" => Some(12),
            "XIII" => Some(13),
            "XIV" => Some(14),
            "XV" => Some(15),
            "XVI" => Some(16),
            "XVII" => Some(17),
            "XVIII" => Some(18),
            "XIX" => Some(19),
            "XX" => Some(20),
            _ => None,
        },
    }
}

/// Returns `true` when `>= 2` vertically stacked narrow fragments in `frags` combine into a
/// stroke spanning `>= 6px` tall with `>= 6` pixels overlapping `[y_lo..=y_hi]`.
fn has_stacked_roman_fragments(frags: &[ComponentBox], y_lo: usize, y_hi: usize) -> bool {
    for (i, &seed) in frags.iter().enumerate() {
        let mut ux0 = seed.min_x;
        let mut ux1 = seed.max_x;
        let mut uy0 = seed.min_y;
        let mut uy1 = seed.max_y;
        let mut sum_area = seed.area;
        let mut count = 1usize;

        for (j, &other) in frags.iter().enumerate() {
            if i == j {
                continue;
            }
            if other.min_x <= seed.max_x + 1 && seed.min_x <= other.max_x + 1 {
                let next_x0 = ux0.min(other.min_x);
                let next_x1 = ux1.max(other.max_x);
                if next_x1 - next_x0 < 5 {
                    ux0 = next_x0;
                    ux1 = next_x1;
                    uy0 = uy0.min(other.min_y);
                    uy1 = uy1.max(other.max_y);
                    sum_area += other.area;
                    count += 1;
                }
            }
        }

        if count >= 2 && (uy1 - uy0 + 1) >= 6 && sum_area >= 6 && uy0 <= y_hi && uy1 >= y_lo {
            return true;
        }
    }
    false
}

/// Detects a vertically split uncounted Roman `I` stroke (e.g. `III` whose third stroke broke into
/// `< 6px`-tall soft fragments sharing a narrow `x` band) so upscaled `II` recovery never
/// downgrades `Perfect` (`III`) to `Greater` (`II`).
fn has_split_adjacent_roman_stroke(
    soft_boxes: &[ComponentBox],
    anchor: ComponentBox,
    cand: ComponentBox,
    rec_min_x: usize,
    rec_max_x: usize,
    rec_min_y: usize,
    rec_max_y: usize,
) -> bool {
    let frags: Vec<ComponentBox> = soft_boxes
        .iter()
        .copied()
        .filter(|b| {
            let bw = b.max_x - b.min_x + 1;
            let bh = b.max_y - b.min_y + 1;
            let disjoint_from_pair = (b.max_x < anchor.min_x || b.min_x > anchor.max_x)
                && (b.max_x < cand.min_x || b.min_x > cand.max_x);
            b.id != cand.id
                && disjoint_from_pair
                && (1..=5).contains(&bw)
                && bh >= 2
                && b.area >= 2
                && b.min_x <= rec_max_x + 10
                && b.max_x + 10 >= rec_min_x
                && b.min_y <= rec_max_y + 1
                && b.max_y + 1 >= rec_min_y
        })
        .collect();

    has_stacked_roman_fragments(&frags, rec_min_y, rec_max_y)
}

/// Checks the pre-upscale crop immediately left/right of the recovered `II` (excluding both
/// strokes with a 1px margin) for any 1-2px vertical strip with `>= 6` dark-outlined soft Roman
/// rows within the stroke `y` band, catching thin 1px third strokes blurred by `CatmullRom`.
#[allow(clippy::too_many_arguments)]
fn has_pre_upscale_adjacent_roman_stroke(
    slot_crop: &FrameSnapshot,
    eff_w: usize,
    eff_h: usize,
    rx0: usize,
    ry0: usize,
    anchor: ComponentBox,
    cand: ComponentBox,
    rec_min_x: usize,
    rec_max_x: usize,
    rec_min_y: usize,
    rec_max_y: usize,
) -> bool {
    let ow = slot_crop.width as usize;
    let oh = slot_crop.height as usize;
    let orig_rgba = slot_crop.rgba.as_slice();
    let map_lo = |u: usize, orig: usize, eff: usize| (u * orig) / eff;
    let map_hi = |u: usize, orig: usize, eff: usize| {
        (((u + 1) * orig).saturating_sub(1) / eff).min(orig.saturating_sub(1))
    };

    let oy0 = map_lo(ry0 + rec_min_y, oh, eff_h);
    let oy1 = map_hi(ry0 + rec_max_y, oh, eff_h);
    let band_x0 = map_lo((rx0 + rec_min_x).saturating_sub(10).max(rx0), ow, eff_w);
    let band_x1 = map_hi((rx0 + rec_max_x + 10).min(eff_w - 1), ow, eff_w);
    let anchor_x0 = map_lo(rx0 + anchor.min_x, ow, eff_w).saturating_sub(1);
    let anchor_x1 = (map_hi(rx0 + anchor.max_x, ow, eff_w) + 1).min(ow - 1);
    let cand_x0 = map_lo(rx0 + cand.min_x, ow, eff_w).saturating_sub(1);
    let cand_x1 = (map_hi(rx0 + cand.max_x, ow, eff_w) + 1).min(ow - 1);

    let is_excluded =
        |x: usize| (anchor_x0..=anchor_x1).contains(&x) || (cand_x0..=cand_x1).contains(&x);
    let is_soft_hit = |x: usize, y: usize| {
        let px = cell_pixel(orig_rgba, ow, x, y);
        is_roman_soft_pixel(px) && has_dark_contrast_neighbor(orig_rgba, ow, oh, x, y, 3)
    };

    for x in band_x0..=band_x1 {
        if is_excluded(x) {
            continue;
        }
        let has_right_pair = x < band_x1 && !is_excluded(x + 1);
        let mut single_rows = 0usize;
        let mut pair_rows = 0usize;
        for y in oy0..=oy1 {
            let left_hit = is_soft_hit(x, y);
            if left_hit {
                single_rows += 1;
            }
            if has_right_pair && (left_hit || is_soft_hit(x + 1, y)) {
                pair_rows += 1;
            }
        }
        if single_rows >= 6 || pair_rows >= 6 {
            return true;
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn leftmost_crosses_rx0_seam(
    eff_rgba: &[u8],
    cw: usize,
    ch: usize,
    rx0: usize,
    ry0: usize,
    rw: usize,
    labels: &[u16],
    leftmost: ComponentBox,
    line_min_y: usize,
    line_max_y: usize,
    abs_y0: usize,
    abs_y1: usize,
    contrast_radius: usize,
) -> bool {
    let seam_x = rx0 - 1;
    for abs_y in abs_y0..=abs_y1 {
        let ly = abs_y - ry0;
        let adj_lo = ly.saturating_sub(1).max(line_min_y);
        let adj_hi = (ly + 1).min(line_max_y);
        let touches_leftmost = (adj_lo..=adj_hi).any(|ny| labels[ny * rw] == leftmost.id);
        if touches_leftmost {
            let px = cell_pixel(eff_rgba, cw, seam_x, abs_y);
            if (is_roman_core_pixel(px) || is_roman_soft_pixel(px) || is_roman_aa_pixel(px))
                && has_dark_contrast_neighbor(eff_rgba, cw, ch, seam_x, abs_y, contrast_radius)
            {
                return true;
            }
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn build_left_continuation_mask(
    eff_rgba: &[u8],
    cw: usize,
    ch: usize,
    rx0: usize,
    ry0: usize,
    rw: usize,
    labels: &[u16],
    line: &[ComponentBox],
    line_min_y: usize,
    line_max_y: usize,
    strip_x0: usize,
    strip_w: usize,
    abs_y0: usize,
    strip_h: usize,
    contrast_radius: usize,
) -> Vec<bool> {
    let leftmost = line[0];
    let mut strip_mask = vec![false; strip_w * strip_h];
    for sy in 0..strip_h {
        let abs_y = abs_y0 + sy;
        let ly = abs_y - ry0;
        for sx in 0..strip_w {
            let abs_x = strip_x0 + sx;
            if abs_x >= rx0 {
                let lx = abs_x - rx0;
                let cid = labels[ly * rw + lx];
                if cid != 0 && line.iter().any(|g| g.id == cid) {
                    continue;
                }
                if leftmost.min_x > 0 && lx + 1 == leftmost.min_x {
                    let adj_lo = ly.saturating_sub(1).max(line_min_y);
                    let adj_hi = (ly + 1).min(line_max_y);
                    if (adj_lo..=adj_hi).any(|ny| labels[ny * rw + leftmost.min_x] == leftmost.id) {
                        continue;
                    }
                }
            }
            let px = cell_pixel(eff_rgba, cw, abs_x, abs_y);
            if (is_roman_core_pixel(px) || is_roman_soft_pixel(px))
                && has_dark_contrast_neighbor(eff_rgba, cw, ch, abs_x, abs_y, contrast_radius)
            {
                strip_mask[sy * strip_w + sx] = true;
            }
        }
    }
    strip_mask
}

/// Inspects full-crop pixels immediately to the left of `line[0]` (including pixels outside `rx0`
/// or dropped by component filters) so a truncated preceding Roman glyph (e.g. the `X` of `XVIII`
/// in `Extended` or `V` of `XVIII` in `Short`) never produces a shorter numeral (`VIII` / `III`).
#[allow(clippy::too_many_arguments)]
fn has_left_roman_continuation(
    eff_rgba: &[u8],
    cw: usize,
    ch: usize,
    rx0: usize,
    ry0: usize,
    rw: usize,
    labels: &[u16],
    line: &[ComponentBox],
    line_min_y: usize,
    line_max_y: usize,
    max_gap: usize,
    contrast_radius: usize,
) -> bool {
    let leftmost = line[0];
    let abs_left_x = rx0 + leftmost.min_x;
    if abs_left_x == 0 {
        return true;
    }

    let abs_y0 = ry0 + line_min_y;
    let abs_y1 = (ry0 + line_max_y).min(ch.saturating_sub(1));
    if abs_y0 > abs_y1 {
        return false;
    }

    if leftmost.min_x == 0
        && leftmost_crosses_rx0_seam(
            eff_rgba,
            cw,
            ch,
            rx0,
            ry0,
            rw,
            labels,
            leftmost,
            line_min_y,
            line_max_y,
            abs_y0,
            abs_y1,
            contrast_radius,
        )
    {
        return true;
    }

    let strip_x0 = abs_left_x.saturating_sub(max_gap + 6);
    let strip_w = abs_left_x.saturating_sub(strip_x0);
    let strip_h = abs_y1 - abs_y0 + 1;
    if strip_w == 0 || strip_h == 0 {
        return false;
    }

    let strip_mask = build_left_continuation_mask(
        eff_rgba,
        cw,
        ch,
        rx0,
        ry0,
        rw,
        labels,
        line,
        line_min_y,
        line_max_y,
        strip_x0,
        strip_w,
        abs_y0,
        strip_h,
        contrast_radius,
    );

    let mut visited = vec![false; strip_w * strip_h];
    let mut queue: VecDeque<(usize, usize)> = VecDeque::new();
    let mut frags: Vec<ComponentBox> = Vec::new();
    for sy in 0..strip_h {
        for sx in 0..strip_w {
            let idx = sy * strip_w + sx;
            if !strip_mask[idx] || visited[idx] {
                continue;
            }
            visited[idx] = true;
            queue.push_back((sx, sy));
            let (mut min_x, mut max_x, mut min_y, mut max_y, mut area) = (sx, sx, sy, sy, 0usize);
            while let Some((cx, cy)) = queue.pop_front() {
                area += 1;
                (min_x, max_x) = (min_x.min(cx), max_x.max(cx));
                (min_y, max_y) = (min_y.min(cy), max_y.max(cy));
                for ny in cy.saturating_sub(1)..=(cy + 1).min(strip_h - 1) {
                    for nx in cx.saturating_sub(1)..=(cx + 1).min(strip_w - 1) {
                        let nidx = ny * strip_w + nx;
                        if strip_mask[nidx] && !visited[nidx] {
                            visited[nidx] = true;
                            queue.push_back((nx, ny));
                        }
                    }
                }
            }
            if abs_left_x.saturating_sub(strip_x0 + max_x) > max_gap {
                continue;
            }
            let (bw, bh) = (max_x - min_x + 1, max_y - min_y + 1);
            if bh >= 6 && area >= 6 {
                return true;
            }
            if (1..=5).contains(&bw) && bh >= 2 && area >= 2 {
                frags.push(ComponentBox {
                    min_x,
                    min_y,
                    max_x,
                    max_y,
                    area,
                    id: 0,
                    ink: 1,
                });
            }
        }
    }

    has_stacked_roman_fragments(&frags, 0, strip_h - 1)
}

/// Detects vertically stacked unaccounted fragments (e.g. a split `I` missing 1–2 middle rows ->
/// two ~5px pieces that miss `bh >= 6`) inside or immediately right of `line`, masking out
/// accepted `line` glyph bounding boxes.
#[allow(clippy::too_many_arguments)]
fn has_unaccounted_stacked_roman_fragments(
    eff_rgba: &[u8],
    cw: usize,
    ch: usize,
    rx0: usize,
    ry0: usize,
    rw: usize,
    line: &[ComponentBox],
    line_min_y: usize,
    line_max_y: usize,
    max_gap: usize,
    contrast_radius: usize,
) -> bool {
    let (Some(first), Some(last)) = (line.first(), line.last()) else {
        return false;
    };
    let band_x0 = first.min_x;
    let band_x1 = (last.max_x + max_gap + 6).min(rw.saturating_sub(1));
    if band_x0 > band_x1 || line_min_y > line_max_y {
        return false;
    }
    let band_w = band_x1 - band_x0 + 1;
    let band_h = line_max_y - line_min_y + 1;

    let mut band_mask = vec![false; band_w * band_h];
    for by in 0..band_h {
        let ly = line_min_y + by;
        let abs_y = ry0 + ly;
        for bx in 0..band_w {
            let lx = band_x0 + bx;
            if line
                .iter()
                .any(|g| lx >= g.min_x && lx <= g.max_x && ly >= g.min_y && ly <= g.max_y)
            {
                continue;
            }
            let abs_x = rx0 + lx;
            let px = cell_pixel(eff_rgba, cw, abs_x, abs_y);
            if (is_roman_core_pixel(px) || is_roman_soft_pixel(px))
                && has_dark_contrast_neighbor(eff_rgba, cw, ch, abs_x, abs_y, contrast_radius)
            {
                band_mask[by * band_w + bx] = true;
            }
        }
    }

    let mut visited = vec![false; band_w * band_h];
    let mut queue: VecDeque<(usize, usize)> = VecDeque::new();
    let mut frags: Vec<ComponentBox> = Vec::new();
    for by in 0..band_h {
        for bx in 0..band_w {
            let idx = by * band_w + bx;
            if !band_mask[idx] || visited[idx] {
                continue;
            }
            visited[idx] = true;
            queue.push_back((bx, by));
            let (mut min_x, mut max_x, mut min_y, mut max_y, mut area) = (bx, bx, by, by, 0usize);
            while let Some((cx, cy)) = queue.pop_front() {
                area += 1;
                (min_x, max_x) = (min_x.min(cx), max_x.max(cx));
                (min_y, max_y) = (min_y.min(cy), max_y.max(cy));
                for ny in cy.saturating_sub(1)..=(cy + 1).min(band_h - 1) {
                    for nx in cx.saturating_sub(1)..=(cx + 1).min(band_w - 1) {
                        let nidx = ny * band_w + nx;
                        if band_mask[nidx] && !visited[nidx] {
                            visited[nidx] = true;
                            queue.push_back((nx, ny));
                        }
                    }
                }
            }
            let (bw, bh) = (max_x - min_x + 1, max_y - min_y + 1);
            if (1..=5).contains(&bw) && bh >= 2 && area >= 2 {
                frags.push(ComponentBox {
                    min_x,
                    min_y,
                    max_x,
                    max_y,
                    area,
                    id: 0,
                    ink: 1,
                });
            }
        }
    }

    has_stacked_roman_fragments(&frags, 0, band_h - 1)
}

/// Inspects the bottom-right corner (`x >= 52%`, `y >= 54%`) of an original-resolution `1x1` slot
/// crop for bright neutral/gold-white `PoE` 2 tier Roman numerals (`I`, `II`, `III`, `IV`, `V`).
///
/// Delegates to [`read_tier_numeral_with_mode`] with [`TierNumeralMode::Short`].
#[must_use]
pub fn read_tier_numeral(slot_crop: &FrameSnapshot) -> TierNumeralRead {
    read_tier_numeral_with_mode(slot_crop, TierNumeralMode::Short)
}

/// Inspects the bottom-right corner of an original-resolution `1x1` slot crop for bright
/// neutral/gold-white `PoE` 2 tier Roman numerals under the requested [`TierNumeralMode`].
///
/// Returns [`TierNumeralRead::None`] when no bright Roman numeral strokes appear in the corner
/// (base-tier currency orb), [`TierNumeralRead::Roman`] for a clean canonical match (`1..=5` in
/// [`TierNumeralMode::Short`], `1..=20` in [`TierNumeralMode::Extended`]), or
/// [`TierNumeralRead::Uncertain`] when bright bottom-right strokes are clipped or ambiguous.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn read_tier_numeral_with_mode(
    slot_crop: &FrameSnapshot,
    mode: TierNumeralMode,
) -> TierNumeralRead {
    if !slot_crop.is_valid() || slot_crop.width < 16 || slot_crop.height < 16 {
        return TierNumeralRead::Uncertain;
    }

    let min_dim = slot_crop.width.min(slot_crop.height);
    let upscaled = min_dim < 56;
    let (eff_rgba, eff_w, eff_h): (Cow<'_, [u8]>, u32, u32) = if upscaled {
        let scale = 70.0 / f64::from(min_dim);
        let up_w = (f64::from(slot_crop.width) * scale).round().max(1.0) as u32;
        let up_h = (f64::from(slot_crop.height) * scale).round().max(1.0) as u32;
        if let Some(src_img) =
            image::RgbaImage::from_raw(slot_crop.width, slot_crop.height, slot_crop.rgba.clone())
        {
            let resized = image::imageops::resize(
                &src_img,
                up_w,
                up_h,
                image::imageops::FilterType::CatmullRom,
            );
            (Cow::Owned(resized.into_raw()), up_w, up_h)
        } else {
            return TierNumeralRead::Uncertain;
        }
    } else {
        (
            Cow::Borrowed(slot_crop.rgba.as_slice()),
            slot_crop.width,
            slot_crop.height,
        )
    };

    let cw = eff_w as usize;
    let ch = eff_h as usize;
    let rx0 = match mode {
        TierNumeralMode::Short => (cw * 52) / 100,
        TierNumeralMode::Extended => (cw * 18) / 100,
    };
    let ry0 = (ch * 54) / 100;
    let rw = cw.saturating_sub(rx0);
    let rh = ch.saturating_sub(ry0);
    if rw < 8 || rh < 8 {
        return TierNumeralRead::Uncertain;
    }
    let contrast_radius = if upscaled { 4 } else { 3 };

    let mut mask = vec![0u8; rw * rh];
    let mut grow_queue: VecDeque<(usize, usize, u8)> = VecDeque::new();
    let mut core_count = 0usize;
    for y in 0..rh {
        for x in 0..rw {
            let px = cell_pixel(&eff_rgba, cw, rx0 + x, ry0 + y);
            if is_roman_core_pixel(px)
                && has_dark_contrast_neighbor(&eff_rgba, cw, ch, rx0 + x, ry0 + y, contrast_radius)
            {
                mask[y * rw + x] = 1;
                core_count += 1;
                grow_queue.push_back((x, y, 0));
            }
        }
    }

    let abs_min_right_x = (cw * 75) / 100;
    let min_right_x = abs_min_right_x.saturating_sub(rx0);
    let min_bottom_y = (rh * 42) / 100;

    if core_count < 8 {
        let (soft_boxes, _) = collect_soft_roman_boxes(
            &eff_rgba,
            cw,
            ch,
            rx0,
            ry0,
            rw,
            rh,
            contrast_radius,
            &mask,
            None,
        );
        let has_soft_corner_stroke = soft_boxes.iter().any(|b| {
            let bw = b.max_x - b.min_x + 1;
            let bh = b.max_y - b.min_y + 1;
            b.max_x >= min_right_x && b.max_y >= min_bottom_y && bw >= 1 && bh >= 6 && b.area >= 6
        });
        return if has_soft_corner_stroke {
            TierNumeralRead::Uncertain
        } else {
            TierNumeralRead::None
        };
    }

    while let Some((cx, cy, depth)) = grow_queue.pop_front() {
        if depth >= 2 {
            continue;
        }
        let y_lo = cy.saturating_sub(1);
        let y_hi = (cy + 1).min(rh - 1);
        let x_lo = cx.saturating_sub(1);
        let x_hi = (cx + 1).min(rw - 1);
        for ny in y_lo..=y_hi {
            for nx in x_lo..=x_hi {
                let nidx = ny * rw + nx;
                if mask[nidx] != 0 {
                    continue;
                }
                let npx = cell_pixel(&eff_rgba, cw, rx0 + nx, ry0 + ny);
                if is_roman_aa_pixel(npx)
                    && has_dark_contrast_neighbor(
                        &eff_rgba,
                        cw,
                        ch,
                        rx0 + nx,
                        ry0 + ny,
                        contrast_radius,
                    )
                {
                    mask[nidx] = 1;
                    grow_queue.push_back((nx, ny, depth + 1));
                }
            }
        }
    }

    let mut labels = vec![0u16; rw * rh];
    let mut boxes: Vec<ComponentBox> = Vec::new();
    let mut queue: VecDeque<(usize, usize)> = VecDeque::new();
    let mut next_id = 1u16;

    for y in 0..rh {
        for x in 0..rw {
            let idx = y * rw + x;
            if mask[idx] == 0 || labels[idx] != 0 {
                continue;
            }
            let cid = next_id;
            next_id = next_id.saturating_add(1);
            labels[idx] = cid;
            queue.push_back((x, y));

            let mut min_x = x;
            let mut max_x = x;
            let mut min_y = y;
            let mut max_y = y;
            let mut area = 0usize;

            while let Some((cx, cy)) = queue.pop_front() {
                area += 1;
                min_x = min_x.min(cx);
                max_x = max_x.max(cx);
                min_y = min_y.min(cy);
                max_y = max_y.max(cy);

                let y_lo = cy.saturating_sub(1);
                let y_hi = (cy + 1).min(rh - 1);
                let x_lo = cx.saturating_sub(1);
                let x_hi = (cx + 1).min(rw - 1);
                for ny in y_lo..=y_hi {
                    for nx in x_lo..=x_hi {
                        let nidx = ny * rw + nx;
                        if mask[nidx] != 0 && labels[nidx] == 0 {
                            labels[nidx] = cid;
                            queue.push_back((nx, ny));
                        }
                    }
                }
            }

            boxes.push(ComponentBox {
                min_x,
                min_y,
                max_x,
                max_y,
                area,
                id: cid,
                ink: 1,
            });
        }
    }

    let min_glyph_h = ((ch * 12) / 100).max(8);
    let max_glyph_h = ((ch * 34) / 100).max(20);

    // Look for right-aligned glyph-sized components in the bottom-right corner.
    let mut candidates: Vec<ComponentBox> = boxes
        .iter()
        .copied()
        .filter(|b| {
            let bw = b.max_x - b.min_x + 1;
            let bh = b.max_y - b.min_y + 1;
            bh >= min_glyph_h && bh <= max_glyph_h && bw >= 2 && bw <= max_glyph_h && b.area >= 10
        })
        .collect();

    candidates.sort_unstable_by_key(|b| (b.max_x, b.min_x));
    let Some(anchor) = candidates
        .iter()
        .rev()
        .copied()
        .find(|b| b.max_x >= min_right_x && b.max_y >= min_bottom_y)
    else {
        // Distinguish genuinely empty bottom-right corner from clipped/dimmed/1px bright strokes.
        let (soft_boxes, _) = collect_soft_roman_boxes(
            &eff_rgba,
            cw,
            ch,
            rx0,
            ry0,
            rw,
            rh,
            contrast_radius,
            &mask,
            None,
        );
        let has_corner_strokes = soft_boxes.iter().any(|b| {
            let bw = b.max_x - b.min_x + 1;
            let bh = b.max_y - b.min_y + 1;
            b.max_x >= min_right_x && b.max_y >= min_bottom_y && bw >= 1 && bh >= 6 && b.area >= 6
        });
        return if has_corner_strokes {
            TierNumeralRead::Uncertain
        } else {
            TierNumeralRead::None
        };
    };

    // Clipped against right or bottom edge of the slot crop -> never guess.
    if anchor.max_x + 1 >= rw || anchor.max_y + 1 >= rh {
        return TierNumeralRead::Uncertain;
    }

    let anchor_h = anchor.max_y - anchor.min_y + 1;
    let y_tol = if upscaled { 4 } else { 3 };
    let max_gap = ((anchor_h as f32) * 0.55).max(5.0).round() as usize;
    let max_glyphs = match mode {
        TierNumeralMode::Short => 3,
        TierNumeralMode::Extended => 5,
    };

    let mut line = vec![anchor];
    for &b in candidates.iter().rev() {
        if b.id == anchor.id {
            continue;
        }
        let prev = line[line.len() - 1];
        if b.max_x >= prev.min_x {
            continue;
        }
        if b.min_y.abs_diff(anchor.min_y) > y_tol || b.max_y.abs_diff(anchor.max_y) > y_tol {
            continue;
        }
        let gap = prev.min_x.saturating_sub(b.max_x);
        if gap > max_gap {
            break;
        }
        line.push(b);
        if line.len() > max_glyphs {
            return TierNumeralRead::Uncertain;
        }
    }
    line.reverse();

    if mode == TierNumeralMode::Extended && line.len() >= 2 {
        let mut min_h = usize::MAX;
        let mut max_h = 0usize;
        let mut min_bot = usize::MAX;
        let mut max_bot = 0usize;
        for &g in &line {
            let gh = g.max_y - g.min_y + 1;
            min_h = min_h.min(gh);
            max_h = max_h.max(gh);
            min_bot = min_bot.min(g.max_y);
            max_bot = max_bot.max(g.max_y);
        }
        let max_bot_diff = if upscaled { 2 } else { 1 };
        if min_h * 100 < max_h * 85 || max_bot.saturating_sub(min_bot) > max_bot_diff {
            return TierNumeralRead::Uncertain;
        }
    }

    let mut numeral_buf = [0u8; 5];
    let mut numeral_len = 0usize;
    for &g in &line {
        let ch = if is_roman_i_glyph(&labels, rw, g) {
            b'I'
        } else if mode == TierNumeralMode::Extended {
            if is_roman_x_glyph(&labels, rw, g) {
                b'X'
            } else if is_roman_v_glyph_extended(&labels, rw, ch, g)
                && !has_eroded_x_lower_remnants(
                    &eff_rgba,
                    cw,
                    ch,
                    rx0,
                    ry0,
                    &labels,
                    rw,
                    g,
                    contrast_radius,
                )
            {
                b'V'
            } else {
                return TierNumeralRead::Uncertain;
            }
        } else if is_roman_v_glyph(&labels, rw, g) {
            b'V'
        } else {
            return TierNumeralRead::Uncertain;
        };
        numeral_buf[numeral_len] = ch;
        numeral_len += 1;
    }

    let Ok(numeral_str) = std::str::from_utf8(&numeral_buf[..numeral_len]) else {
        return TierNumeralRead::Uncertain;
    };
    let Some(tier_val) = parse_roman_numeral(numeral_str, mode) else {
        return TierNumeralRead::Uncertain;
    };
    let read = TierNumeralRead::Roman(tier_val);

    // Guard against misreading `III` as `II` when a 1px-thin or softened (>=165) stroke was
    // dropped by the strict core threshold or `bw >= 2` candidate filter, and against truncated
    // preceding glyphs left of `line[0]` (including pixels outside `rx0`, e.g. `XVIII` -> `VIII`
    // or `Short` `XVIII` -> `III`).
    let line_min_x = line.iter().map(|g| g.min_x).min().unwrap_or(0);
    let line_max_x = line.iter().map(|g| g.max_x).max().unwrap_or(0);
    let line_min_y = line.iter().map(|g| g.min_y).min().unwrap_or(0);
    let line_max_y = line.iter().map(|g| g.max_y).max().unwrap_or(0);
    if has_left_roman_continuation(
        &eff_rgba,
        cw,
        ch,
        rx0,
        ry0,
        rw,
        &labels,
        &line,
        line_min_y,
        line_max_y,
        max_gap,
        contrast_radius,
    ) {
        return TierNumeralRead::Uncertain;
    }
    let (soft_boxes, soft_labels) = collect_soft_roman_boxes(
        &eff_rgba,
        cw,
        ch,
        rx0,
        ry0,
        rw,
        rh,
        contrast_radius,
        &mask,
        Some((&labels, &line)),
    );
    let is_adjacent_uncounted =
        |b: ComponentBox, min_x: usize, max_x: usize, min_y: usize, max_y: usize| {
            let bw = b.max_x - b.min_x + 1;
            let bh = b.max_y - b.min_y + 1;
            bw >= 1
                && bh >= 6
                && b.area >= 6
                && b.min_x <= max_x + 10
                && b.max_x + 10 >= min_x
                && b.min_y <= max_y
                && b.max_y >= min_y
        };
    let mut adjacent_count = 0usize;
    let mut single_adjacent: Option<ComponentBox> = None;
    for &b in &soft_boxes {
        if is_adjacent_uncounted(b, line_min_x, line_max_x, line_min_y, line_max_y) {
            adjacent_count += 1;
            single_adjacent = Some(b);
        }
    }
    if adjacent_count > 0 {
        // Narrow upscaled-only recovery for `II` when CatmullRom resampling splits the right `I`
        // stroke into `< min_glyph_h` Pass-1 fragments while the soft mask preserves the intact `I`.
        if mode == TierNumeralMode::Short
            && upscaled
            && read == TierNumeralRead::Roman(1)
            && line.len() == 1
            && adjacent_count == 1
            && let Some(cand) = single_adjacent
        {
            let cand_w = cand.max_x - cand.min_x + 1;
            let cand_h = cand.max_y - cand.min_y + 1;
            let right_gap_ok =
                cand.min_x > anchor.max_x && cand.min_x.saturating_sub(anchor.max_x) <= max_gap;
            let dims_ok = (2..=3).contains(&cand_w)
                && cand_h >= min_glyph_h
                && cand_h <= max_glyph_h
                && cand.area >= 10
                && cand.min_y.abs_diff(anchor.min_y) <= y_tol
                && cand.max_y.abs_diff(anchor.max_y) <= y_tol
                && cand_h.min(anchor_h) * 4 >= cand_h.max(anchor_h) * 3
                && cand.max_x + 1 < rw
                && cand.max_y + 1 < rh;

            if right_gap_ok && dims_ok && is_roman_i_glyph(&soft_labels, rw, cand) {
                let mut cand_core_pixels = 0usize;
                for y in cand.min_y..=cand.max_y {
                    for x in cand.min_x..=cand.max_x {
                        if soft_labels[y * rw + x] == cand.id {
                            let px = cell_pixel(&eff_rgba, cw, rx0 + x, ry0 + y);
                            if is_roman_core_pixel(px)
                                && has_dark_contrast_neighbor(
                                    &eff_rgba,
                                    cw,
                                    ch,
                                    rx0 + x,
                                    ry0 + y,
                                    contrast_radius,
                                )
                            {
                                cand_core_pixels += 1;
                            }
                        }
                    }
                }
                if cand_core_pixels >= 2 {
                    let rec_min_x = line_min_x.min(cand.min_x);
                    let rec_max_x = line_max_x.max(cand.max_x);
                    let rec_min_y = line_min_y.min(cand.min_y);
                    let rec_max_y = line_max_y.max(cand.max_y);
                    let has_other_adjacent = soft_boxes.iter().any(|&b| {
                        b.id != cand.id
                            && is_adjacent_uncounted(b, rec_min_x, rec_max_x, rec_min_y, rec_max_y)
                    });
                    if !has_other_adjacent
                        && !has_split_adjacent_roman_stroke(
                            &soft_boxes,
                            anchor,
                            cand,
                            rec_min_x,
                            rec_max_x,
                            rec_min_y,
                            rec_max_y,
                        )
                        && !has_pre_upscale_adjacent_roman_stroke(
                            slot_crop, cw, ch, rx0, ry0, anchor, cand, rec_min_x, rec_max_x,
                            rec_min_y, rec_max_y,
                        )
                    {
                        return TierNumeralRead::Roman(2);
                    }
                }
            }
        }
        return TierNumeralRead::Uncertain;
    }

    if has_unaccounted_stacked_roman_fragments(
        &eff_rgba,
        cw,
        ch,
        rx0,
        ry0,
        rw,
        &line,
        line_min_y,
        line_max_y,
        max_gap,
        contrast_radius,
    ) {
        return TierNumeralRead::Uncertain;
    }

    read
}

#[cfg(windows)]
mod win_impl {
    use poe2_core::{FrameSnapshot, GameLanguage, OcrLine, Rect};
    use windows::Globalization::Language;
    use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
    use windows::Media::Ocr::OcrEngine;
    use windows::Storage::Streams::DataWriter;
    use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
    use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
    use windows::core::HSTRING;

    use super::{OverlayVisionError, ensure_winrt_mta_alive};

    struct RoGuard;

    impl Drop for RoGuard {
        #[allow(unsafe_code)]
        fn drop(&mut self) {
            // SAFETY: Paired 1:1 with `RoInitialize(RO_INIT_MULTITHREADED)` on this thread.
            unsafe {
                RoUninitialize();
            }
        }
    }

    #[allow(unsafe_code)]
    fn with_mta<T, F>(f: F) -> Result<T, OverlayVisionError>
    where
        T: Send + 'static,
        F: FnOnce() -> Result<T, OverlayVisionError> + Send + 'static,
    {
        ensure_winrt_mta_alive();
        // SAFETY: Initializes WinRT MTA for this thread; balanced by `RoGuard` on `Ok(())`.
        match unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
            Ok(()) => {
                let _guard = RoGuard;
                f()
            }
            Err(err) if err.code() == RPC_E_CHANGED_MODE => std::thread::spawn(move || {
                // SAFETY: Fresh worker thread has no COM apartment; balanced by `RoGuard`.
                unsafe { RoInitialize(RO_INIT_MULTITHREADED) }
                    .map_err(|e| OverlayVisionError::OcrFailed(format!("RoInitialize: {e}")))?;
                let _guard = RoGuard;
                f()
            })
            .join()
            .map_err(|_| OverlayVisionError::OcrFailed("WinRT OCR thread panicked".to_owned()))?,
            Err(err) => Err(OverlayVisionError::OcrFailed(format!(
                "RoInitialize: {err}"
            ))),
        }
    }

    pub(super) fn available_ocr_languages_checked() -> Result<Vec<String>, String> {
        with_mta(|| {
            let langs = OcrEngine::AvailableRecognizerLanguages().map_err(|e| {
                OverlayVisionError::OcrFailed(format!("AvailableRecognizerLanguages: {e}"))
            })?;
            let count = langs.Size().map_err(|e| {
                OverlayVisionError::OcrFailed(format!("failed to read OCR language count: {e}"))
            })?;
            let mut out = Vec::with_capacity(count as usize);
            for idx in 0..count {
                let lang = langs.GetAt(idx).map_err(|e| {
                    OverlayVisionError::OcrFailed(format!(
                        "failed to read OCR language at index {idx}: {e}"
                    ))
                })?;
                let tag = lang.LanguageTag().map_err(|e| {
                    OverlayVisionError::OcrFailed(format!(
                        "failed to read OCR language tag at index {idx}: {e}"
                    ))
                })?;
                out.push(tag.to_string_lossy());
            }
            Ok(out)
        })
        .map_err(|e| e.to_string())
    }

    pub(super) fn resolve_language_tag(
        language: GameLanguage,
    ) -> Result<String, OverlayVisionError> {
        with_mta(move || {
            let engine = create_engine(language, None)?;
            let tag = engine
                .RecognizerLanguage()
                .and_then(|l| l.LanguageTag())
                .map_or_else(|_| "auto".to_owned(), |t| t.to_string_lossy());
            Ok(tag)
        })
    }

    fn create_engine(
        language: GameLanguage,
        preferred_tag: Option<&str>,
    ) -> Result<OcrEngine, OverlayVisionError> {
        if let Some(tag) = preferred_tag
            && tag != "auto"
            && let Ok(lang) = Language::CreateLanguage(&HSTRING::from(tag))
            && let Ok(engine) = OcrEngine::TryCreateFromLanguage(&lang)
        {
            return Ok(engine);
        }

        let Some(bcp47) = language.bcp47_tag() else {
            return OcrEngine::TryCreateFromUserProfileLanguages().map_err(|e| {
                OverlayVisionError::LanguageUnavailable(format!(
                    "TryCreateFromUserProfileLanguages failed: {e}"
                ))
            });
        };

        if let Ok(lang) = Language::CreateLanguage(&HSTRING::from(bcp47))
            && let Ok(engine) = OcrEngine::TryCreateFromLanguage(&lang)
        {
            return Ok(engine);
        }

        // Fall back to any installed recognizer matching the primary subtag (e.g. `en-GB` for `en-US`).
        let primary = bcp47.split('-').next().unwrap_or(bcp47);
        if let Ok(available) = OcrEngine::AvailableRecognizerLanguages() {
            for lang in available {
                if let Ok(tag) = lang.LanguageTag() {
                    let s = tag.to_string_lossy();
                    let sub = s.split('-').next().unwrap_or(&s);
                    if sub.eq_ignore_ascii_case(primary)
                        && let Ok(engine) = OcrEngine::TryCreateFromLanguage(&lang)
                    {
                        return Ok(engine);
                    }
                }
            }
        }

        Err(OverlayVisionError::LanguageUnavailable(bcp47.to_owned()))
    }

    #[allow(clippy::cast_possible_wrap)]
    pub(super) fn recognize_cropped(
        language: GameLanguage,
        resolved_tag: &str,
        cropped: &FrameSnapshot,
        region: Rect,
    ) -> Result<Vec<OcrLine>, OverlayVisionError> {
        let tag_owned = resolved_tag.to_owned();
        let rgba = cropped.rgba.clone();
        let width = cropped.width;
        let height = cropped.height;

        with_mta(move || {
            let engine = create_engine(language, Some(&tag_owned))?;

            let writer = DataWriter::new()
                .map_err(|e| OverlayVisionError::OcrFailed(format!("DataWriter::new: {e}")))?;
            writer
                .WriteBytes(&rgba)
                .map_err(|e| OverlayVisionError::OcrFailed(format!("WriteBytes: {e}")))?;
            let buffer = writer
                .DetachBuffer()
                .map_err(|e| OverlayVisionError::OcrFailed(format!("DetachBuffer: {e}")))?;

            let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
                &buffer,
                BitmapPixelFormat::Rgba8,
                width as i32,
                height as i32,
                BitmapAlphaMode::Premultiplied,
            )
            .map_err(|e| {
                OverlayVisionError::OcrFailed(format!("CreateCopyWithAlphaFromBuffer: {e}"))
            })?;

            let async_op = engine
                .RecognizeAsync(&bitmap)
                .map_err(|e| OverlayVisionError::OcrFailed(format!("RecognizeAsync: {e}")))?;
            let result = async_op
                .join()
                .map_err(|e| OverlayVisionError::OcrFailed(format!("RecognizeAsync::join: {e}")))?;

            let mut out = Vec::new();
            let lines = result
                .Lines()
                .map_err(|e| OverlayVisionError::OcrFailed(format!("OcrResult::Lines: {e}")))?;
            for line in lines {
                let text = line
                    .Text()
                    .map_err(|e| OverlayVisionError::OcrFailed(format!("OcrLine::Text: {e}")))?
                    .to_string_lossy();

                let mut min_x = f32::INFINITY;
                let mut min_y = f32::INFINITY;
                let mut max_x = 0.0f32;
                let mut max_y = 0.0f32;

                if let Ok(words) = line.Words() {
                    for word in words {
                        if let Ok(br) = word.BoundingRect() {
                            min_x = min_x.min(br.X);
                            min_y = min_y.min(br.Y);
                            max_x = max_x.max(br.X + br.Width);
                            max_y = max_y.max(br.Y + br.Height);
                        }
                    }
                }

                let rect =
                    if min_x.is_finite() && min_y.is_finite() && max_x > min_x && max_y > min_y {
                        let rx = region.x.saturating_add(min_x.floor().max(0.0) as u32);
                        let ry = region.y.saturating_add(min_y.floor().max(0.0) as u32);
                        let rw = (max_x.ceil() - min_x.floor()).max(1.0) as u32;
                        let rh = (max_y.ceil() - min_y.floor()).max(1.0) as u32;
                        Rect {
                            x: rx,
                            y: ry,
                            width: rw,
                            height: rh,
                        }
                    } else {
                        region
                    };

                out.push(OcrLine { text, rect });
            }

            Ok(out)
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn render_test_stack_text(
        rgba: &mut [u8],
        w: u32,
        h: u32,
        x: u32,
        y: u32,
        text: &str,
        fg: [u8; 4],
    ) {
        let mut set_px = |px: u32, py: u32, color: [u8; 4]| {
            if px < w && py < h {
                let off = ((py as usize) * (w as usize) + (px as usize)) * 4;
                rgba[off..off + 4].copy_from_slice(&color);
            }
        };

        let mut cursor_x = x;
        for ch in text.chars() {
            if ch == '.' || ch == ',' {
                let dy_base = y + (GLYPH_H as u32) - 2;
                for oy in -1i32..=2 {
                    for ox in -1i32..=2 {
                        let px = (cursor_x.cast_signed() + ox).max(0).cast_unsigned();
                        let py = (dy_base.cast_signed() + oy).max(0).cast_unsigned();
                        set_px(px, py, [8, 8, 10, 255]);
                    }
                }
                set_px(cursor_x, dy_base, fg);
                set_px(cursor_x + 1, dy_base, fg);
                set_px(cursor_x, dy_base + 1, fg);
                set_px(cursor_x + 1, dy_base + 1, fg);
                if ch == ',' {
                    set_px(cursor_x, dy_base + 2, fg);
                }
                cursor_x += 4;
                continue;
            }
            let Some((_, rows)) = DIGIT_TEMPLATES.iter().find(|(c, _)| *c == ch) else {
                continue;
            };
            for (ry, row) in rows.iter().enumerate() {
                for (rx, b) in row.bytes().enumerate() {
                    if b == b'#' {
                        for oy in -1i32..=1 {
                            for ox in -1i32..=1 {
                                let px = (cursor_x.cast_signed() + (rx as u32).cast_signed() + ox)
                                    .max(0)
                                    .cast_unsigned();
                                let py = (y.cast_signed() + (ry as u32).cast_signed() + oy)
                                    .max(0)
                                    .cast_unsigned();
                                set_px(px, py, [6, 6, 8, 255]);
                            }
                        }
                    }
                }
            }
            for (ry, row) in rows.iter().enumerate() {
                for (rx, b) in row.bytes().enumerate() {
                    if b == b'#' {
                        set_px(cursor_x + rx as u32, y + ry as u32, fg);
                    }
                }
            }
            cursor_x += (GLYPH_W as u32) + 2;
        }
    }

    #[test]
    fn parses_stack_strings() {
        assert_eq!(parse_stack_text_u32("1"), Some((1, false)));
        assert_eq!(parse_stack_text_u32("34"), Some((34, false)));
        assert_eq!(parse_stack_text_u32("1,250"), Some((1250, false)));
        assert_eq!(parse_stack_text_u32("1.2k"), Some((1200, true)));
        assert_eq!(parse_stack_text_u32("1,2k"), Some((1200, true)));
        assert_eq!(parse_stack_text_u32("1.2"), None);
        assert_eq!(parse_stack_text_u32("0"), None);
    }

    #[test]
    fn stack_ocr_recovers_rendered_numbers_and_distinguishes_empty_vs_uncertain() {
        let mut empty = vec![0u8; 70 * 70 * 4];
        for px in empty.as_chunks_mut::<4>().0 {
            *px = [20, 18, 24, 255];
        }
        assert_eq!(read_stack_status(&empty, 70, 70), StackRead::NoDigits);
        assert_eq!(read_stack_count_u32(&empty, 70, 70), None);

        for (text, expected, approx) in [
            ("1", 1u32, false),
            ("34", 34, false),
            ("1000", 1000, false),
            ("1,250", 1250, false),
            ("1.2k", 1200, true),
        ] {
            for color in [
                [245, 240, 225, 255], // white/cream
                [245, 215, 70, 255],  // yellow
                [75, 230, 240, 255],  // cyan
            ] {
                let mut buf = empty.clone();
                render_test_stack_text(&mut buf, 70, 70, 4, 4, text, color);
                let res = read_stack_count_detailed(&buf, 70, 70);
                assert_eq!(
                    res.status,
                    StackRead::Known(expected),
                    "failed for {text} ({color:?}): {res:?}"
                );
                assert_eq!(res.count, Some(expected), "failed for {text}: {res:?}");
                assert_eq!(res.is_approximate, approx);
                assert_eq!(read_stack_status(&buf, 70, 70), StackRead::Known(expected));
                assert_eq!(read_stack_count_u32(&buf, 70, 70), Some(expected));
            }
        }

        // Small 32x32 Quad stash cell upscaling test (PoE 2 Quad stack digits are ~7-9px tall
        // on a 32-35px cell, represented here by rendering 12px glyphs on 52x52 and Triangle-
        // downscaling to 32x32).
        let mut empty_52 = vec![0u8; 52 * 52 * 4];
        for px in empty_52.as_chunks_mut::<4>().0 {
            *px = [20, 18, 24, 255];
        }
        for (text, expected, approx) in [
            ("34", 34u32, false),
            ("1000", 1000, false),
            ("1,250", 1250, false),
            ("1.2k", 1200, true),
        ] {
            let mut hi_res = empty_52.clone();
            render_test_stack_text(&mut hi_res, 52, 52, 2, 3, text, [245, 215, 70, 255]);
            let hi_img = image::RgbaImage::from_raw(52, 52, hi_res).unwrap();
            let scaled =
                image::imageops::resize(&hi_img, 32, 32, image::imageops::FilterType::Triangle);
            let res = read_stack_count_detailed(scaled.as_raw(), 32, 32);
            assert_eq!(
                res.status,
                StackRead::Known(expected),
                "small 32x32 Quad cell failed for {text}: {res:?}"
            );
            assert_eq!(res.is_approximate, approx);
        }

        // Clipped digit against right edge of ROI must return Uncertain (never a truncated number).
        let mut clipped = empty.clone();
        render_test_stack_text(&mut clipped, 70, 70, 2, 4, "1234567", [245, 240, 225, 255]);
        let clipped_res = read_stack_count_detailed(&clipped, 70, 70);
        assert_eq!(
            clipped_res.status,
            StackRead::Uncertain,
            "clipped stack digits must return Uncertain, got {clipped_res:?}"
        );

        // Two arbitrary white vertical bars in the top-left MUST NOT read as Known(11).
        for bar_w in [1usize, 2, 3] {
            let mut bars = empty.clone();
            for y in 6..18 {
                for x in 6..(6 + bar_w) {
                    let off = (y * 70 + x) * 4;
                    bars[off..off + 4].copy_from_slice(&[250, 250, 250, 255]);
                }
                for x in 12..(12 + bar_w) {
                    let off = (y * 70 + x) * 4;
                    bars[off..off + 4].copy_from_slice(&[250, 250, 250, 255]);
                }
            }
            let status = read_stack_status(&bars, 70, 70);
            assert_eq!(
                status,
                StackRead::Uncertain,
                "two plain {bar_w}x12 white bars must be Uncertain (never Known(11)), got {status:?}"
            );
            assert_eq!(read_stack_count_u32(&bars, 70, 70), None);
        }
    }

    #[test]
    fn stack_ocr_real_fixture_reads_known_ones_and_no_digits_on_non_stackable() {
        use std::path::PathBuf;

        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("tests")
            .join("fixtures")
            .join("en/ritual_favours_sample.jpg");
        let img = image::open(&path).expect("open ritual fixture").to_rgba8();
        let raw = FrameSnapshot {
            width: img.width(),
            height: img.height(),
            rgba: img.into_raw(),
        };
        let (_, norm) = crate::game_view::normalize_to_1440(&raw);
        let grid = crate::ritual::locate_ritual_grid(&norm).expect("locate ritual grid");

        // Non-stackable 1x1 amulet/ring at (2,0) has no stack digits in top-left.
        let non_stack = crop_rgba(&norm, grid.cell_rect(2, 0)).expect("crop (2,0)");
        assert_eq!(
            read_stack_status(&non_stack.rgba, non_stack.width, non_stack.height),
            StackRead::NoDigits
        );

        // 3 real stackable 1x1 items at (2,5), (2,6), (2,7) read as Known(1).
        for row in [5u8, 6, 7] {
            let crop = crop_rgba(&norm, grid.cell_rect(2, row)).expect("crop stackable");
            let detailed = read_stack_count_detailed(&crop.rgba, crop.width, crop.height);
            assert_eq!(
                detailed.status,
                StackRead::Known(1),
                "expected Known(1) at (2,{row}), got {detailed:?}"
            );
        }
    }

    fn paint_outlined_bitmap(buf: &mut [u8], x0: usize, y0: usize, rows: &[&str], color: [u8; 4]) {
        for (ry, row) in rows.iter().enumerate() {
            for (rx, b) in row.bytes().enumerate() {
                if b == b'#' {
                    let cx = x0 + rx;
                    let cy = y0 + ry;
                    for py in cy.saturating_sub(1)..=(cy + 1).min(69) {
                        for px in cx.saturating_sub(1)..=(cx + 1).min(69) {
                            let off = (py * 70 + px) * 4;
                            buf[off..off + 4].copy_from_slice(&[6, 6, 8, 255]);
                        }
                    }
                }
            }
        }
        for (ry, row) in rows.iter().enumerate() {
            for (rx, b) in row.bytes().enumerate() {
                if b == b'#' {
                    let off = ((y0 + ry) * 70 + (x0 + rx)) * 4;
                    buf[off..off + 4].copy_from_slice(&color);
                }
            }
        }
    }

    #[test]
    fn stack_ocr_ignores_specular_glints_near_one_and_reads_fontin_40() {
        let mut empty = vec![0u8; 70 * 70 * 4];
        for px in empty.as_chunks_mut::<4>().0 {
            *px = [16, 14, 20, 255];
        }
        let white = [252, 252, 252, 255];

        // 1. Fontin '1' (4x14 real game proportions) with bright specular glint dots right next to
        // its baseline & mid-stem plus an adjacent bright yellow crystal highlight.
        let mut one_with_glints = empty.clone();
        let fontin_one_real = [
            "..##", "####", "..##", "..##", "..##", "..##", "..##", "..##", "..##", "..##", "..##",
            "..##", "..##", "..##",
        ];
        paint_outlined_bitmap(&mut one_with_glints, 8, 6, &fontin_one_real, white);
        // Add a soft specular glint (luma ~185) and a bright trailing 2x3 dot right beside '1'.
        for (gx, gy, col) in [
            (15usize, 15usize, [190u8, 190, 190, 255]),
            (16, 15, [195, 195, 195, 255]),
            (15, 16, [185, 185, 185, 255]),
            (16, 16, [185, 185, 185, 255]),
            (15, 18, [240, 240, 240, 255]),
            (16, 18, [245, 245, 245, 255]),
            (15, 19, [240, 240, 240, 255]),
            // Adjacent yellow crystal highlight 3px away must also not merge into white '1'.
            (15, 8, [250, 225, 90, 255]),
            (16, 8, [250, 225, 90, 255]),
            (15, 9, [250, 225, 90, 255]),
            (16, 9, [250, 225, 90, 255]),
        ] {
            let off = (gy * 70 + gx) * 4;
            one_with_glints[off..off + 4].copy_from_slice(&col);
        }
        let one_res = read_stack_count_detailed(&one_with_glints, 70, 70);
        assert_eq!(
            one_res.status,
            StackRead::Known(1),
            "expected Known(1) ignoring glints, got {one_res:?}"
        );
        assert!(
            one_res.confidence >= 0.75,
            "expected confidence >= 0.75 for Fontin '1', got {one_res:?}"
        );

        // 2. Fontin '40' (open/angled triangular top, tall vertical stem, low crossbar + oval '0').
        let mut forty = empty;
        let (_, fontin_four) = DIGIT_TEMPLATES
            .iter()
            .filter(|(c, _)| *c == '4')
            .nth(1)
            .expect("fontin 4");
        let (_, zero_tmpl) = DIGIT_TEMPLATES
            .iter()
            .find(|(c, _)| *c == '0')
            .expect("0 template");
        paint_outlined_bitmap(&mut forty, 6, 6, fontin_four, white);
        paint_outlined_bitmap(&mut forty, 17, 6, zero_tmpl, white);
        let forty_res = read_stack_count_detailed(&forty, 70, 70);
        assert_eq!(
            forty_res.status,
            StackRead::Known(40),
            "expected Known(40) for Fontin '40', got {forty_res:?}"
        );
        assert!(
            forty_res.confidence >= 0.75,
            "expected confidence >= 0.75 for Fontin '40', got {forty_res:?}"
        );
    }

    #[test]
    fn tier_numeral_ocr_distinguishes_clean_corner_and_roman_numerals() {
        let make_slot = || {
            let mut rgba = vec![0u8; 70 * 70 * 4];
            for px in rgba.as_chunks_mut::<4>().0 {
                *px = [18, 16, 22, 255];
            }
            FrameSnapshot {
                width: 70,
                height: 70,
                rgba,
            }
        };

        let paint_bar = |frame: &mut FrameSnapshot, x0: usize, y0: usize, color: [u8; 4]| {
            let bar = ["##"; 13];
            paint_outlined_bitmap(&mut frame.rgba, x0, y0, &bar, color);
        };

        let paint_v = |frame: &mut FrameSnapshot, x0: usize, y0: usize, color: [u8; 4]| {
            paint_outlined_bitmap(&mut frame.rgba, x0, y0, &ROMAN_V_TEMPLATES[0], color);
        };

        // 1. Clean bottom-right corner -> None (base-tier orb).
        let clean = make_slot();
        assert_eq!(read_tier_numeral(&clean), TierNumeralRead::None);

        let white = [252, 252, 250, 255];

        // 2. `II` -> Roman(2) (Greater).
        let mut two = make_slot();
        paint_bar(&mut two, 55, 48, white);
        paint_bar(&mut two, 61, 48, white);
        assert_eq!(read_tier_numeral(&two), TierNumeralRead::Roman(2));

        // 3. `III` -> Roman(3) (Perfect).
        let mut three = make_slot();
        paint_bar(&mut three, 50, 48, white);
        paint_bar(&mut three, 56, 48, white);
        paint_bar(&mut three, 62, 48, white);
        assert_eq!(read_tier_numeral(&three), TierNumeralRead::Roman(3));

        // 4. `V` -> Roman(5) (Uncut Support Gem V).
        let mut five = make_slot();
        paint_v(&mut five, 56, 48, white);
        assert_eq!(read_tier_numeral(&five), TierNumeralRead::Roman(5));

        // 5. `IV` -> Roman(4).
        let mut four = make_slot();
        paint_bar(&mut four, 51, 48, white);
        paint_v(&mut four, 56, 48, white);
        assert_eq!(read_tier_numeral(&four), TierNumeralRead::Roman(4));

        // 6. Red Waystone tier text must NOT trigger a currency/gem Roman numeral.
        let mut red_waystone = make_slot();
        paint_v(&mut red_waystone, 56, 48, [235, 70, 65, 255]);
        assert_eq!(read_tier_numeral(&red_waystone), TierNumeralRead::None);

        // 7. Regression: `III` with 1st stroke narrowed to 1px must NEVER misread as `Roman(2)`.
        let mut thin_first = make_slot();
        let thin_bar = ["#"; 13];
        paint_outlined_bitmap(&mut thin_first.rgba, 50, 48, &thin_bar, white);
        paint_bar(&mut thin_first, 56, 48, white);
        paint_bar(&mut thin_first, 62, 48, white);
        let thin_res = read_tier_numeral(&thin_first);
        assert!(
            matches!(
                thin_res,
                TierNumeralRead::Roman(3) | TierNumeralRead::Uncertain
            ),
            "1px 1st stroke on `III` must be Roman(3) or Uncertain, never Roman(2); got {thin_res:?}"
        );

        // 8. Regression: `III` with 1st stroke dimmed to brightness 202 must NEVER misread as `Roman(2)`.
        let mut dim_first = make_slot();
        paint_bar(&mut dim_first, 50, 48, [202, 202, 202, 255]);
        paint_bar(&mut dim_first, 56, 48, white);
        paint_bar(&mut dim_first, 62, 48, white);
        let dim_res = read_tier_numeral(&dim_first);
        assert!(
            matches!(
                dim_res,
                TierNumeralRead::Roman(3) | TierNumeralRead::Uncertain
            ),
            "brightness-202 1st stroke on `III` must be Roman(3) or Uncertain, never Roman(2); got {dim_res:?}"
        );
    }

    #[test]
    fn stack_ocr_never_truncates_dimmed_or_shifted_second_digit_on_twenty() {
        let mut empty = vec![0u8; 70 * 70 * 4];
        for px in empty.as_chunks_mut::<4>().0 {
            *px = [16, 14, 20, 255];
        }
        let (_, two_tmpl) = DIGIT_TEMPLATES
            .iter()
            .find(|(c, _)| *c == '2')
            .expect("2 template");
        let (_, zero_tmpl) = DIGIT_TEMPLATES
            .iter()
            .find(|(c, _)| *c == '0')
            .expect("0 template");

        // 1. `20` where '2' is 252 and '0' is 205 (below core threshold 215, above soft 165).
        let mut dim_zero = empty.clone();
        paint_outlined_bitmap(&mut dim_zero, 6, 6, two_tmpl, [252, 252, 252, 255]);
        paint_outlined_bitmap(&mut dim_zero, 16, 6, zero_tmpl, [205, 205, 205, 255]);
        let dim_res = read_stack_count_detailed(&dim_zero, 70, 70);
        assert!(
            matches!(dim_res.status, StackRead::Uncertain | StackRead::Known(20)),
            "`20` with brightness-205 second digit must be Uncertain or Known(20), never Known(2); got {dim_res:?}"
        );

        // 2. `20` where '0' is shifted down by 4px (beyond baseline y_tol = 3).
        let mut shifted_zero = empty.clone();
        paint_outlined_bitmap(&mut shifted_zero, 6, 6, two_tmpl, [252, 252, 252, 255]);
        paint_outlined_bitmap(&mut shifted_zero, 16, 10, zero_tmpl, [252, 252, 252, 255]);
        let shifted_res = read_stack_count_detailed(&shifted_zero, 70, 70);
        assert!(
            matches!(
                shifted_res.status,
                StackRead::Uncertain | StackRead::Known(20)
            ),
            "`20` with 4px-downshifted second digit must be Uncertain or Known(20), never Known(2); got {shifted_res:?}"
        );

        // 3. `21` where the narrow 2px-wide '1' is dimmed (brightness 205) or shifted down 4px.
        let thin_one = ["##"; 12];
        let mut dim_one = empty.clone();
        paint_outlined_bitmap(&mut dim_one, 6, 6, two_tmpl, [252, 252, 252, 255]);
        paint_outlined_bitmap(&mut dim_one, 16, 6, &thin_one, [205, 205, 205, 255]);
        let dim_one_res = read_stack_count_detailed(&dim_one, 70, 70);
        assert!(
            matches!(
                dim_one_res.status,
                StackRead::Uncertain | StackRead::Known(21)
            ),
            "`21` with brightness-205 2px-wide '1' must be Uncertain or Known(21), never Known(2); got {dim_one_res:?}"
        );

        let mut shifted_one = empty.clone();
        paint_outlined_bitmap(&mut shifted_one, 6, 6, two_tmpl, [252, 252, 252, 255]);
        paint_outlined_bitmap(&mut shifted_one, 16, 10, &thin_one, [252, 252, 252, 255]);
        let shifted_one_res = read_stack_count_detailed(&shifted_one, 70, 70);
        assert!(
            matches!(
                shifted_one_res.status,
                StackRead::Uncertain | StackRead::Known(21)
            ),
            "`21` with 4px-downshifted 2px-wide '1' must be Uncertain or Known(21), never Known(2); got {shifted_one_res:?}"
        );

        // 4. `210` where the interior narrow '1' is dimmed (205) or shifted down 4px.
        let narrow_one = [
            "##", "##", "##", ".#", ".#", ".#", ".#", ".#", ".#", ".#", ".#", ".#",
        ];
        let mut dim_mid = empty.clone();
        paint_outlined_bitmap(&mut dim_mid, 3, 3, two_tmpl, [252, 252, 252, 255]);
        paint_outlined_bitmap(&mut dim_mid, 13, 3, &narrow_one, [205, 205, 205, 255]);
        paint_outlined_bitmap(&mut dim_mid, 16, 3, zero_tmpl, [252, 252, 252, 255]);
        let dim_mid_res = read_stack_count_detailed(&dim_mid, 70, 70);
        assert!(
            matches!(
                dim_mid_res.status,
                StackRead::Uncertain | StackRead::Known(210)
            ),
            "`210` with brightness-205 interior '1' must be Uncertain or Known(210), never Known(20); got {dim_mid_res:?}"
        );

        let mut shifted_mid = empty;
        paint_outlined_bitmap(&mut shifted_mid, 3, 3, two_tmpl, [252, 252, 252, 255]);
        paint_outlined_bitmap(&mut shifted_mid, 13, 7, &narrow_one, [252, 252, 252, 255]);
        paint_outlined_bitmap(&mut shifted_mid, 16, 3, zero_tmpl, [252, 252, 252, 255]);
        let shifted_mid_res = read_stack_count_detailed(&shifted_mid, 70, 70);
        assert!(
            matches!(
                shifted_mid_res.status,
                StackRead::Uncertain | StackRead::Known(210)
            ),
            "`210` with 4px-downshifted interior '1' must be Uncertain or Known(210), never Known(20); got {shifted_mid_res:?}"
        );
    }

    #[test]
    fn ocr_language_available_matches_primary_subtag() {
        let tags = vec!["en-GB".to_owned(), "de-DE".to_owned()];
        assert!(ocr_language_available(&tags, GameLanguage::En));
        assert!(!ocr_language_available(&tags, GameLanguage::Ru));
        assert!(ocr_language_available(&tags, GameLanguage::Auto));
        assert!(!ocr_language_available(&[], GameLanguage::Auto));

        let with_ru = vec!["en-US".to_owned(), "ru-RU".to_owned()];
        assert!(ocr_language_available(&with_ru, GameLanguage::En));
        assert!(ocr_language_available(&with_ru, GameLanguage::Ru));
    }

    #[test]
    fn fontin_refinement_masks_raise_123_confidence_without_darkening_false_positives() {
        let mut empty = vec![0u8; 70 * 70 * 4];
        for px in empty.as_chunks_mut::<4>().0 {
            *px = [16, 14, 20, 255];
        }
        let white = [252, 252, 252, 255];

        // 1. Real-capture 1080p Fontin '1' (both 4x12 / 5x12 variants), '2', '3' (and multi-digit
        //    '13'/'12') must all pass >= 0.72 confidence via FONTIN_PRIMARY_MASKS.
        let one_a: [&str; 12] = [
            "..##", "####", "...#", "...#", "...#", "...#", "...#", "...#", "...#", "...#", "...#",
            "...#",
        ];
        let one_b: [&str; 12] = [
            ".###.", "####.", "..##.", "..##.", "..##.", "..##.", "..##.", "..##.", "..##.",
            "..##.", "..###", "...#.",
        ];
        let two_m: [&str; 12] = [
            "#######.", "#.....#.", "......##", "......##", "......#.", ".....##.", "...###..",
            "...##...", "..#.....", ".#......", "###.....", "#.#.....",
        ];
        let three_m: [&str; 12] = [
            ".#####..", "##...##.", "......#.", ".....#..", "....##..", "....###.", ".....##.",
            "......##", "......##", ".....##.", ".....##.", "..###...",
        ];

        for (label, expected, glyphs) in [
            ("fontin-1-a", 1u32, vec![(8usize, &one_a[..])]),
            ("fontin-1-b", 1u32, vec![(8usize, &one_b[..])]),
            ("fontin-2", 2u32, vec![(8usize, &two_m[..])]),
            ("fontin-3", 3u32, vec![(8usize, &three_m[..])]),
            (
                "fontin-13",
                13u32,
                vec![(8usize, &one_a[..]), (15usize, &three_m[..])],
            ),
            (
                "fontin-12",
                12u32,
                vec![(8usize, &one_a[..]), (15usize, &two_m[..])],
            ),
        ] {
            let mut buf = empty.clone();
            for (x0, rows) in glyphs {
                paint_outlined_bitmap(&mut buf, x0, 6, rows, white);
            }
            let res = read_stack_count_detailed(&buf, 70, 70);
            assert_eq!(
                res.status,
                StackRead::Known(expected),
                "{label}: expected Known({expected}), got {res:?}"
            );
            assert!(
                res.confidence >= 0.72,
                "{label}: expected confidence >= 0.72, got {res:?}"
            );
        }

        // 2. Solid vertical bar (no beak/foot) must STILL be rejected — refinement masks never
        //    bypass primary classification or `has_one_glyph_geometry`.
        let mut bar_buf = empty.clone();
        let solid_bar = ["###"; 12];
        paint_outlined_bitmap(&mut bar_buf, 8, 6, &solid_bar, white);
        let bar_res = read_stack_count_detailed(&bar_buf, 70, 70);
        assert_ne!(
            bar_res.status,
            StackRead::Known(1),
            "solid vertical bar must never misread as Known(1), got {bar_res:?}"
        );

        // 3. Darkening variants of "12" (dimming the second digit '2' across 250..=170 and every
        //    integer luma in 135..=170, including exact 164) must NEVER truncate to false `Known(1)`.
        for luma in (135u8..=170).chain([
            172, 178, 184, 190, 196, 202, 208, 215, 222, 229, 236, 243, 250,
        ]) {
            let mut buf = empty.clone();
            paint_outlined_bitmap(&mut buf, 8, 6, &one_a, white);
            paint_outlined_bitmap(&mut buf, 15, 6, &two_m, [luma, luma, luma, 255]);
            let res = read_stack_count_detailed(&buf, 70, 70);
            if (135..=170).contains(&luma) {
                assert_eq!(
                    res.status,
                    StackRead::Uncertain,
                    "darkened '12' (second digit luma={luma}) must return Uncertain, never Known(1); got {res:?}"
                );
            } else {
                assert!(
                    matches!(res.status, StackRead::Known(12) | StackRead::Uncertain),
                    "darkened '12' (second digit luma={luma}) must be Known(12) or Uncertain, never Known(1); got {res:?}"
                );
            }
        }

        // 4. Soft 1px anti-aliased fringe directly touching a clean '1' (luma=150) must NOT be
        //    misclassified as an uncounted adjacent digit.
        let mut aa_buf = empty;
        paint_outlined_bitmap(&mut aa_buf, 8, 6, &one_a, white);
        for y in 6..18usize {
            let off = (y * 70 + 12) * 4;
            aa_buf[off..off + 4].copy_from_slice(&[150, 150, 150, 255]);
        }
        let aa_res = read_stack_count_detailed(&aa_buf, 70, 70);
        assert_eq!(
            aa_res.status,
            StackRead::Known(1),
            "1px soft AA fringe touching clean '1' must stay Known(1), got {aa_res:?}"
        );
        assert!(
            aa_res.confidence >= 0.72,
            "expected conf >= 0.72, got {aa_res:?}"
        );
    }

    fn unpack_mask_rows(mask: u128) -> [String; GLYPH_H] {
        std::array::from_fn(|y| {
            let mut row = String::with_capacity(GLYPH_W);
            for x in 0..GLYPH_W {
                row.push(if (mask >> (y * GLYPH_W + x)) & 1 == 1 {
                    '#'
                } else {
                    '.'
                });
            }
            row
        })
    }

    #[test]
    fn fontin_primary_masks_classify_fontin_and_synthetic_digits_cleanly() {
        // Safety invariant: never add extra TTF '1' variants beyond the 2 promoted real-capture '1's.
        assert_eq!(
            FONTIN_PRIMARY_MASKS
                .iter()
                .filter(|(c, _)| *c == '1')
                .count(),
            2,
            "extra TTF '1' masks cause 30 -> 10 misreads under 1px shift"
        );

        let mut empty = vec![0u8; 70 * 70 * 4];
        for px in empty.as_chunks_mut::<4>().0 {
            *px = [16, 14, 20, 255];
        }
        let white = [252, 252, 252, 255];

        // 1. Fontin primary masks for '0', '3', '5', '6', '7', '8', '9' classify with conf >= 0.72.
        let one_rows = DIGIT_TEMPLATES
            .iter()
            .find(|(c, _)| *c == '1')
            .expect("1 template")
            .1;
        for ch in ['0', '3', '5', '6', '7', '8', '9'] {
            // Pick a mid-size Fontin mask (px ~18) for each digit.
            let (_, mask) = FONTIN_PRIMARY_MASKS
                .iter()
                .filter(|(c, _)| *c == ch)
                .nth(4)
                .unwrap_or_else(|| panic!("missing Fontin mask for '{ch}'"));
            let owned = unpack_mask_rows(*mask);
            let rows: [&str; GLYPH_H] = std::array::from_fn(|i| owned[i].as_str());

            let mut buf = empty.clone();
            let expected: u32 = if ch == '0' {
                paint_outlined_bitmap(&mut buf, 6, 6, &one_rows, white);
                paint_outlined_bitmap(&mut buf, 16, 6, &rows, white);
                10
            } else {
                paint_outlined_bitmap(&mut buf, 8, 6, &rows, white);
                ch.to_digit(10).unwrap()
            };
            let res = read_stack_count_detailed(&buf, 70, 70);
            assert_eq!(
                res.status,
                StackRead::Known(expected),
                "Fontin '{ch}': expected Known({expected}), got {res:?}"
            );
            assert!(
                res.confidence >= 0.72,
                "Fontin '{ch}': expected conf >= 0.72, got {res:?}"
            );
        }

        // 2. Every synthetic DIGIT_TEMPLATES digit '0'..='9' (skipping index 3, which is the
        //    8x12 aspect-stretched resampled representation of a narrow 4x14 Fontin '1')
        //    still classifies with 0 misreads.
        for (idx, &(ch, ref rows)) in DIGIT_TEMPLATES.iter().enumerate() {
            if !ch.is_ascii_digit() || idx == 3 {
                continue;
            }
            let mut buf = empty.clone();
            let expected: u32 = if ch == '0' {
                paint_outlined_bitmap(&mut buf, 6, 6, &one_rows, white);
                paint_outlined_bitmap(&mut buf, 16, 6, rows, white);
                10
            } else {
                paint_outlined_bitmap(&mut buf, 8, 6, rows, white);
                ch.to_digit(10).unwrap()
            };
            let res = read_stack_count_detailed(&buf, 70, 70);
            assert_eq!(
                res.status,
                StackRead::Known(expected),
                "synthetic DIGIT_TEMPLATES[{idx}] ('{ch}'): expected Known({expected}), got {res:?}"
            );
            assert!(
                res.confidence >= 0.72,
                "synthetic DIGIT_TEMPLATES[{idx}] ('{ch}'): expected conf >= 0.72, got {res:?}"
            );
        }
    }

    #[test]
    fn second_pass_stroke_recovery_recovers_fragmented_digit_safely() {
        let mut empty = vec![0u8; 70 * 70 * 4];
        for px in empty.as_chunks_mut::<4>().0 {
            *px = [16, 14, 20, 255];
        }
        let white = [250, 250, 250, 255];
        let soft_170 = [170, 170, 170, 255];

        // 1. Paint a Fontin '5' on a 70x70 (>=44px) crop where top/mid rows are bright (>=215
        //    seeds) and the entire lower curve (rows 6..12) is softened to 170 (below pass-1
        //    180 AA/215 core threshold, above pass-2 165 8-connected growth threshold).
        let (_, five_mask) = FONTIN_PRIMARY_MASKS
            .iter()
            .filter(|(c, _)| *c == '5')
            .nth(4)
            .expect("Fontin 5 mask");
        let five_owned = unpack_mask_rows(*five_mask);
        let five_rows: [&str; GLYPH_H] = std::array::from_fn(|i| five_owned[i].as_str());

        let mut frag = empty.clone();
        paint_outlined_bitmap(&mut frag, 8, 6, &five_rows, white);
        // Dim rows 6..12 of the '5' stroke to 170 so pass 1 truncates the bottom loop (leaving
        // only a 6px-tall fragment -> Uncertain), while pass 2 grows 8-connected 215 -> 165.
        for (ry, row) in five_rows.iter().enumerate().skip(6) {
            for (rx, b) in row.bytes().enumerate() {
                if b == b'#' {
                    let off = ((6 + ry) * 70 + (8 + rx)) * 4;
                    frag[off..off + 4].copy_from_slice(&soft_170);
                }
            }
        }
        // Confirm pass 1 alone fails (< 0.72 or Uncertain), and full pipeline recovers Known(5).
        let res = read_stack_count_detailed(&frag, 70, 70);
        assert_eq!(
            res.status,
            StackRead::Known(5),
            "second-pass 215->165 recovery must recover fragmented '5', got {res:?}"
        );
        assert!(
            res.confidence >= 0.72,
            "recovered '5' must pass >= 0.72 confidence, got {res:?}"
        );

        // 2. Dim-only strokes (all pixels 170, zero >=215 seeds) return NoDigits in pass 1 and
        //    must NEVER trigger second-pass recovery.
        let mut dim_only = empty.clone();
        paint_outlined_bitmap(&mut dim_only, 8, 6, &five_rows, soft_170);
        assert_eq!(
            read_stack_status(&dim_only, 70, 70),
            StackRead::NoDigits,
            "dim-only 170 strokes without >=215 seeds must remain NoDigits"
        );

        // 3. Darkened "12" (second digit 135..=170) stays Uncertain even with second pass enabled.
        let one_a: [&str; 12] = [
            "..##", "####", "...#", "...#", "...#", "...#", "...#", "...#", "...#", "...#", "...#",
            "...#",
        ];
        let two_m: [&str; 12] = [
            "#######.", "#.....#.", "......##", "......##", "......#.", ".....##.", "...###..",
            "...##...", "..#.....", ".#......", "###.....", "#.#.....",
        ];
        for luma in [135u8, 150, 164, 165, 170] {
            let mut buf = empty.clone();
            paint_outlined_bitmap(&mut buf, 8, 6, &one_a, white);
            paint_outlined_bitmap(&mut buf, 15, 6, &two_m, [luma, luma, luma, 255]);
            let r = read_stack_count_detailed(&buf, 70, 70);
            assert_eq!(
                r.status,
                StackRead::Uncertain,
                "darkened '12' (luma={luma}) must stay Uncertain with second pass, got {r:?}"
            );
        }
    }

    #[test]
    fn second_pass_rejects_split_dim_trailing_one_on_fifty_one() {
        let mut empty = vec![0u8; 70 * 70 * 4];
        for px in empty.as_chunks_mut::<4>().0 {
            *px = [16, 14, 20, 255];
        }
        let white = [250, 250, 250, 255];
        let soft_170 = [170, 170, 170, 255];
        let (_, five_mask) = FONTIN_PRIMARY_MASKS
            .iter()
            .filter(|(c, _)| *c == '5')
            .nth(4)
            .expect("Fontin 5 mask");
        let five_owned = unpack_mask_rows(*five_mask);
        let five_rows: [&str; GLYPH_H] = std::array::from_fn(|i| five_owned[i].as_str());
        let one_a: [&str; 12] = [
            "..##", "####", "...#", "...#", "...#", "...#", "...#", "...#", "...#", "...#", "...#",
            "...#",
        ];

        // Exact P1 #1 counterexample: fragmented '5' + dim '1' (170) at (18, 6) with stem pixel
        // (21, 9) lowered to 134 (splitting '1' into 4x3 cap + 1x8 stem), plus mid-stem split
        // (21, 11) lowered to 134 (4x5 + 1x6). Neither may truncate to Known(5).
        for break_y in [9usize, 11usize] {
            let mut buf = empty.clone();
            paint_outlined_bitmap(&mut buf, 8, 6, &five_rows, white);
            for (ry, row) in five_rows.iter().enumerate().skip(6) {
                for (rx, b) in row.bytes().enumerate() {
                    if b == b'#' {
                        let off = ((6 + ry) * 70 + (8 + rx)) * 4;
                        buf[off..off + 4].copy_from_slice(&soft_170);
                    }
                }
            }
            paint_outlined_bitmap(&mut buf, 18, 6, &one_a, soft_170);
            let break_off = (break_y * 70 + 21) * 4;
            buf[break_off..break_off + 4].copy_from_slice(&[134, 134, 134, 255]);

            let res = read_stack_count_detailed(&buf, 70, 70);
            assert_eq!(
                res.status,
                StackRead::Uncertain,
                "split dim trailing '1' (break_y={break_y}) must return Uncertain, never Known(5); got {res:?}"
            );
        }
    }

    #[test]
    fn second_pass_rejects_dim_decimal_dot_on_k_stack() {
        let mut empty = vec![0u8; 70 * 70 * 4];
        for px in empty.as_chunks_mut::<4>().0 {
            *px = [16, 14, 20, 255];
        }
        let white = [250, 250, 250, 255];
        let soft_170 = [170, 170, 170, 255];
        let (_, five_mask) = FONTIN_PRIMARY_MASKS
            .iter()
            .filter(|(c, _)| *c == '5')
            .nth(4)
            .expect("Fontin 5 mask");
        let five_owned = unpack_mask_rows(*five_mask);
        let five_rows: [&str; GLYPH_H] = std::array::from_fn(|i| five_owned[i].as_str());
        let (_, two_tmpl) = DIGIT_TEMPLATES
            .iter()
            .find(|(c, _)| *c == '2')
            .expect("2 template");
        let (_, k_tmpl) = DIGIT_TEMPLATES
            .iter()
            .find(|(c, _)| *c == 'k')
            .expect("k template");
        let dot_2x2 = ["##", "##"];

        // Exact P1 #2 counterexample: fragmented '5' + dim 2x2 dot (170) at (17, 16) + synthetic
        // '2' at (20, 6) + synthetic 'k' at (30, 6) at 250. Must NOT 10x overestimate as 52_000.
        let mut dim_dot = empty.clone();
        paint_outlined_bitmap(&mut dim_dot, 8, 6, &five_rows, white);
        for (ry, row) in five_rows.iter().enumerate().skip(6) {
            for (rx, b) in row.bytes().enumerate() {
                if b == b'#' {
                    let off = ((6 + ry) * 70 + (8 + rx)) * 4;
                    dim_dot[off..off + 4].copy_from_slice(&soft_170);
                }
            }
        }
        paint_outlined_bitmap(&mut dim_dot, 17, 16, &dot_2x2, soft_170);
        paint_outlined_bitmap(&mut dim_dot, 20, 6, two_tmpl, white);
        paint_outlined_bitmap(&mut dim_dot, 30, 6, k_tmpl, white);

        let res = read_stack_count_detailed(&dim_dot, 70, 70);
        assert_eq!(
            res.status,
            StackRead::Uncertain,
            "dim 2x2 decimal dot on fragmented '5.2k' must return Uncertain, never Known(52_000); got {res:?}"
        );

        // Same dim 2x2 dot on an unfragmented pass-1 '5.2k' must also return Uncertain.
        let mut solid_dim_dot = empty.clone();
        paint_outlined_bitmap(&mut solid_dim_dot, 8, 6, &five_rows, white);
        paint_outlined_bitmap(&mut solid_dim_dot, 17, 16, &dot_2x2, soft_170);
        paint_outlined_bitmap(&mut solid_dim_dot, 20, 6, two_tmpl, white);
        paint_outlined_bitmap(&mut solid_dim_dot, 30, 6, k_tmpl, white);
        let solid_res = read_stack_count_detailed(&solid_dim_dot, 70, 70);
        assert_eq!(
            solid_res.status,
            StackRead::Uncertain,
            "dim 2x2 decimal dot on solid '5.2k' must return Uncertain, never Known(52_000); got {solid_res:?}"
        );

        // Sanity: clean integer "10k" and bright decimal "5.2k" must continue to parse cleanly.
        let mut ten_k = empty.clone();
        render_test_stack_text(&mut ten_k, 70, 70, 4, 4, "10k", [245, 240, 225, 255]);
        let ten_k_res = read_stack_count_detailed(&ten_k, 70, 70);
        assert_eq!(
            ten_k_res.status,
            StackRead::Known(10_000),
            "clean '10k' must remain Known(10_000), got {ten_k_res:?}"
        );
        assert!(ten_k_res.is_approximate);

        let mut bright_dot = empty;
        render_test_stack_text(&mut bright_dot, 70, 70, 4, 4, "5.2k", [245, 240, 225, 255]);
        let bright_res = read_stack_count_detailed(&bright_dot, 70, 70);
        assert_eq!(
            bright_res.status,
            StackRead::Known(5_200),
            "bright '5.2k' must remain Known(5_200), got {bright_res:?}"
        );
        assert!(bright_res.is_approximate);
    }

    fn paint_outlined_bitmap_sized(
        buf: &mut [u8],
        w: usize,
        h: usize,
        x0: usize,
        y0: usize,
        rows: &[&str],
        color: [u8; 4],
    ) {
        for (ry, row) in rows.iter().enumerate() {
            for (rx, b) in row.bytes().enumerate() {
                if b == b'#' {
                    let cx = x0 + rx;
                    let cy = y0 + ry;
                    for py in cy.saturating_sub(1)..=(cy + 1).min(h - 1) {
                        for px in cx.saturating_sub(1)..=(cx + 1).min(w - 1) {
                            let off = (py * w + px) * 4;
                            buf[off..off + 4].copy_from_slice(&[6, 6, 8, 255]);
                        }
                    }
                }
            }
        }
        for (ry, row) in rows.iter().enumerate() {
            for (rx, b) in row.bytes().enumerate() {
                if b == b'#' {
                    let cx = x0 + rx;
                    let cy = y0 + ry;
                    if cx < w && cy < h {
                        let off = (cy * w + cx) * 4;
                        buf[off..off + 4].copy_from_slice(&color);
                    }
                }
            }
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn tier_numeral_upscaled_narrow_soft_recovery_and_safety_guards() {
        let make_slot_53 = || {
            let mut rgba = vec![0u8; 53 * 53 * 4];
            for px in rgba.as_chunks_mut::<4>().0 {
                *px = [18, 16, 22, 255];
            }
            FrameSnapshot {
                width: 53,
                height: 53,
                rgba,
            }
        };
        let white = [252, 252, 250, 255];
        let core = [248, 248, 246, 255];
        let soft = [180, 180, 178, 255];
        let bar10 = ["##"; 10];
        let paint_split_right_i = |frame: &mut FrameSnapshot, x0: usize, y0: usize| {
            paint_outlined_bitmap_sized(&mut frame.rgba, 53, 53, x0, y0, &bar10, soft);
            for y in [y0, y0 + 1, y0 + 8, y0 + 9] {
                for x in x0..=(x0 + 1) {
                    let off = (y * 53 + x) * 4;
                    frame.rgba[off..off + 4].copy_from_slice(&core);
                }
            }
        };

        // (a) Upscaled 53x53 `II` with right `I` split into two `< min_glyph_h` Pass-1 fragments
        // recovers cleanly to `Roman(2)`.
        let mut split_ii = make_slot_53();
        paint_outlined_bitmap_sized(&mut split_ii.rgba, 53, 53, 40, 36, &bar10, white);
        paint_split_right_i(&mut split_ii, 45, 36);
        assert_eq!(read_tier_numeral(&split_ii), TierNumeralRead::Roman(2));

        // Same split right `I` on native 70x70 (`upscaled == false`) must stay `Uncertain`.
        let mut native_split = FrameSnapshot {
            width: 70,
            height: 70,
            rgba: vec![0u8; 70 * 70 * 4],
        };
        for px in native_split.rgba.as_chunks_mut::<4>().0 {
            *px = [18, 16, 22, 255];
        }
        let bar13 = ["##"; 13];
        paint_outlined_bitmap(&mut native_split.rgba, 55, 48, &bar13, white);
        paint_outlined_bitmap(&mut native_split.rgba, 61, 48, &bar13, soft);
        for y in [48usize, 49, 59, 60] {
            for x in 61..=62usize {
                let off = (y * 70 + x) * 4;
                native_split.rgba[off..off + 4].copy_from_slice(&core);
            }
        }
        assert_eq!(read_tier_numeral(&native_split), TierNumeralRead::Uncertain);

        // (b1) Empty base orb and bright base-orb art (no leading confident `I`) stay `None`/`Uncertain`.
        let clean_base = make_slot_53();
        assert_eq!(read_tier_numeral(&clean_base), TierNumeralRead::None);

        let mut orb_art = make_slot_53();
        let art_blob = ["#####"; 5];
        paint_outlined_bitmap_sized(&mut orb_art.rgba, 53, 53, 42, 39, &art_blob, white);
        assert!(matches!(
            read_tier_numeral(&orb_art),
            TierNumeralRead::None | TierNumeralRead::Uncertain
        ));

        // (b2) Confident `I` + purely soft right bar (`0 < 2` core pixels) stays `Uncertain`.
        let mut no_core_right = make_slot_53();
        paint_outlined_bitmap_sized(&mut no_core_right.rgba, 53, 53, 40, 36, &bar10, white);
        paint_outlined_bitmap_sized(&mut no_core_right.rgba, 53, 53, 45, 36, &bar10, soft);
        assert_eq!(
            read_tier_numeral(&no_core_right),
            TierNumeralRead::Uncertain
        );

        // (b3) Confident `I` + overly wide soft blob (`4x10`, upscaled width > 3) stays `Uncertain`.
        let mut wide_right = make_slot_53();
        let wide_blob = ["####"; 10];
        paint_outlined_bitmap_sized(&mut wide_right.rgba, 53, 53, 40, 36, &bar10, white);
        paint_outlined_bitmap_sized(&mut wide_right.rgba, 53, 53, 45, 36, &wide_blob, soft);
        for y in [36usize, 37, 44, 45] {
            for x in 45..=48usize {
                let off = (y * 53 + x) * 4;
                wide_right.rgba[off..off + 4].copy_from_slice(&core);
            }
        }
        assert_eq!(read_tier_numeral(&wide_right), TierNumeralRead::Uncertain);

        // (c) `III`, `IV`, and `V` remain intact on upscaled 53x53; a double-split `III`
        // must fail safely to `Uncertain` (never misread as `Roman(2)`).
        let mut three = make_slot_53();
        for x0 in [37usize, 42, 47] {
            paint_outlined_bitmap_sized(&mut three.rgba, 53, 53, x0, 36, &bar10, white);
        }
        assert_eq!(read_tier_numeral(&three), TierNumeralRead::Roman(3));

        let mut split_three = make_slot_53();
        paint_outlined_bitmap_sized(&mut split_three.rgba, 53, 53, 39, 36, &bar10, white);
        paint_split_right_i(&mut split_three, 43, 36);
        paint_split_right_i(&mut split_three, 47, 36);
        assert_eq!(read_tier_numeral(&split_three), TierNumeralRead::Uncertain);

        // Regression: `53x53` `III` where the right `I` splits into Pass-1 fragments (recoverable
        // in soft mask) AND the left `I` (`x=35..=36, y=36..=45`) has mid-rows `40..=42` dimmed
        // to `135` (splitting into two `5px` soft fragments) MUST return `Uncertain`, not `Roman(2)`.
        let mut split_left_and_right_three = split_ii.clone();
        paint_outlined_bitmap_sized(
            &mut split_left_and_right_three.rgba,
            53,
            53,
            35,
            36,
            &bar10,
            white,
        );
        for y in 40..=42usize {
            for x in 35..=36usize {
                let off = (y * 53 + x) * 4;
                split_left_and_right_three.rgba[off..off + 4]
                    .copy_from_slice(&[135, 135, 135, 255]);
            }
        }
        assert_eq!(
            read_tier_numeral(&split_left_and_right_three),
            TierNumeralRead::Uncertain
        );

        // Regression: `53x53` `split_ii` with a thin 1px third vertical at `x=35, y=36`
        // (`[190,190,190,255]`) that CatmullRom `53->70` dims below soft thresholds MUST fail
        // closed to `Uncertain` via the pre-upscale neighbor check, never `Roman(2)`.
        let mut thin_left_three = split_ii;
        let thin_bar10 = ["#"; 10];
        paint_outlined_bitmap_sized(
            &mut thin_left_three.rgba,
            53,
            53,
            35,
            36,
            &thin_bar10,
            [190, 190, 190, 255],
        );
        assert_eq!(
            read_tier_numeral(&thin_left_three),
            TierNumeralRead::Uncertain
        );

        let mut five = make_slot_53();
        paint_outlined_bitmap_sized(&mut five.rgba, 53, 53, 41, 35, &ROMAN_V_TEMPLATES[0], white);
        assert_eq!(read_tier_numeral(&five), TierNumeralRead::Roman(5));

        let mut four = make_slot_53();
        let bar12 = ["##"; 12];
        paint_outlined_bitmap_sized(&mut four.rgba, 53, 53, 37, 35, &bar12, white);
        paint_outlined_bitmap_sized(&mut four.rgba, 53, 53, 41, 35, &ROMAN_V_TEMPLATES[0], white);
        assert_eq!(read_tier_numeral(&four), TierNumeralRead::Roman(4));
    }

    #[test]
    fn stack_ocr_trailing_punct_does_not_inflate_adjacent_neighbor_window() {
        let mut empty = vec![0u8; 70 * 70 * 4];
        for px in empty.as_chunks_mut::<4>().0 {
            *px = [16, 14, 20, 255];
        }
        let white = [252, 252, 252, 255];
        let soft_165 = [165, 165, 165, 255];
        let one_a: [&str; 12] = [
            "..##", "####", "...#", "...#", "...#", "...#", "...#", "...#", "...#", "...#", "...#",
            "...#",
        ];
        let two_m: [&str; 12] = [
            "#######.", "#.....#.", "......##", "......##", "......#.", ".....##.", "...###..",
            "...##...", "..#.....", ".#......", "###.....", "#.#.....",
        ];
        let punct_glint = ["##", "##", "##"];
        let orb_crown = ["#####"; 10];

        // '1' at x=8..=11 (max_gap=6, max_adj_dx=8) + trailing bright 2x3 punct specular at
        // x=16..=17 (gap=5 <= 6, popped) + distant bright orb crown at x=24..=28 (gap from
        // glint=7 <= 8, but distance from '1' is 13 > 8) -> must return Known(1).
        let mut with_distant_crown = empty.clone();
        paint_outlined_bitmap(&mut with_distant_crown, 8, 6, &one_a, white);
        paint_outlined_bitmap(&mut with_distant_crown, 16, 15, &punct_glint, white);
        paint_outlined_bitmap(&mut with_distant_crown, 24, 7, &orb_crown, white);
        let crown_res = read_stack_count_detailed(&with_distant_crown, 70, 70);
        assert_eq!(
            crown_res.status,
            StackRead::Known(1),
            "trailing punct specular must not inflate seq_max_x into distant orb crown; got {crown_res:?}"
        );

        // An actually adjacent soft digit within `<= max_adj_dx` (8px) of `'1'` (x=19, dx=8)
        // must STILL return `Uncertain` even when a trailing punct glint sits at x=16..=17.
        let mut with_adj_soft_digit = empty.clone();
        paint_outlined_bitmap(&mut with_adj_soft_digit, 8, 6, &one_a, white);
        paint_outlined_bitmap(&mut with_adj_soft_digit, 16, 15, &punct_glint, white);
        paint_outlined_bitmap(&mut with_adj_soft_digit, 19, 6, &two_m, soft_165);
        let adj_res = read_stack_count_detailed(&with_adj_soft_digit, 70, 70);
        assert_eq!(
            adj_res.status,
            StackRead::Uncertain,
            "adjacent soft digit within max_adj_dx of '1' must still return Uncertain; got {adj_res:?}"
        );

        // Regression: popping a real separator (`.` / `,`) must NOT hide dimmed digits/suffixes
        // right of it (`"1.1k"` and `"1,100"` dimmed at `x >= 18` to `205` -> `Uncertain`).
        for text in ["1.1k", "1,100"] {
            let mut dimmed = empty.clone();
            render_test_stack_text(&mut dimmed, 70, 70, 4, 4, text, white);
            for y in 0..70usize {
                for x in 18..70usize {
                    let off = (y * 70 + x) * 4;
                    if dimmed[off] == 252 && dimmed[off + 1] == 252 && dimmed[off + 2] == 252 {
                        dimmed[off..off + 4].copy_from_slice(&[205, 205, 205, 255]);
                    }
                }
            }
            let res = read_stack_count_detailed(&dimmed, 70, 70);
            assert_eq!(
                res.status,
                StackRead::Uncertain,
                "dimmed continuation on '{text}' (x >= 18 -> 205) must return Uncertain, never Known(1); got {res:?}"
            );
        }

        // Regression: scaled `70->53` CatmullRom `"1.2k"` and `"1,250"` with `x >= 20` dimmed to
        // `165` must return `Uncertain` via the fully-soft post-punct guard, never `Known(1)`.
        for text in ["1.2k", "1,250"] {
            let mut dimmed = empty.clone();
            render_test_stack_text(&mut dimmed, 70, 70, 6, 4, text, white);
            for y in 0..70usize {
                for x in 20..70usize {
                    let off = (y * 70 + x) * 4;
                    if dimmed[off] == 252 && dimmed[off + 1] == 252 && dimmed[off + 2] == 252 {
                        dimmed[off..off + 4].copy_from_slice(&soft_165);
                    }
                }
            }
            let img = image::RgbaImage::from_raw(70, 70, dimmed).expect("70x70 rgba");
            let scaled =
                image::imageops::resize(&img, 53, 53, image::imageops::FilterType::CatmullRom);
            let res = read_stack_count_detailed(scaled.as_raw(), 53, 53);
            assert_eq!(
                res.status,
                StackRead::Uncertain,
                "scaled 53x53 dimmed continuation on '{text}' (x >= 20 -> 165) must return Uncertain, never Known(1); got {res:?}"
            );
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn tier_numeral_extended_reads_all_canonical_i_through_xx_and_rejects_malformed() {
        let make_slot = |w: u32, h: u32| {
            let mut rgba = vec![0u8; (w as usize) * (h as usize) * 4];
            for px in rgba.as_chunks_mut::<4>().0 {
                *px = [18, 16, 22, 255];
            }
            FrameSnapshot {
                width: w,
                height: h,
                rgba,
            }
        };

        let white = [252, 252, 250, 255];
        let bar12 = ["##"; 12];
        let glyph_rows = |ch: char| -> &[&str] {
            match ch {
                'I' => &bar12,
                'V' => &ROMAN_V_TEMPLATES[0],
                'X' => &ROMAN_X_TEMPLATES[0],
                _ => unreachable!("unexpected roman glyph {ch}"),
            }
        };
        let glyph_w = |ch: char| -> usize {
            match ch {
                'I' => 2,
                'V' | 'X' => GLYPH_W,
                _ => unreachable!("unexpected roman glyph {ch}"),
            }
        };

        // Paints a right-aligned Roman string ending at `right_edge` (exclusive) on a 70x70 crop.
        let render_roman_70 = |text: &str, right_edge: usize, color: [u8; 4]| -> FrameSnapshot {
            let mut frame = make_slot(70, 70);
            let gap = 2usize;
            let total_w: usize = text.chars().map(glyph_w).sum::<usize>()
                + gap * text.chars().count().saturating_sub(1);
            let mut cursor_x = right_edge.saturating_sub(total_w);
            for ch in text.chars() {
                paint_outlined_bitmap(&mut frame.rgba, cursor_x, 48, glyph_rows(ch), color);
                cursor_x += glyph_w(ch) + gap;
            }
            frame
        };

        // 1. All 20 canonical Roman numerals I..=XX read cleanly in Extended mode.
        let canonical: [(&str, u8); 20] = [
            ("I", 1),
            ("II", 2),
            ("III", 3),
            ("IV", 4),
            ("V", 5),
            ("VI", 6),
            ("VII", 7),
            ("VIII", 8),
            ("IX", 9),
            ("X", 10),
            ("XI", 11),
            ("XII", 12),
            ("XIII", 13),
            ("XIV", 14),
            ("XV", 15),
            ("XVI", 16),
            ("XVII", 17),
            ("XVIII", 18),
            ("XIX", 19),
            ("XX", 20),
        ];
        for (text, expected) in canonical {
            let slot = render_roman_70(text, 66, white);
            assert_eq!(
                read_tier_numeral_with_mode(&slot, TierNumeralMode::Extended),
                TierNumeralRead::Roman(expected),
                "Extended mode failed for canonical '{text}' ({expected})"
            );
            // Short mode must remain strictly I..=V and never accept X or > 5.
            let short = read_tier_numeral(&slot);
            assert_eq!(
                short,
                read_tier_numeral_with_mode(&slot, TierNumeralMode::Short),
                "read_tier_numeral must match Short mode for '{text}'"
            );
            if expected <= 5 {
                assert_eq!(
                    short,
                    TierNumeralRead::Roman(expected),
                    "Short mode regressed on '{text}'"
                );
            } else {
                assert_eq!(
                    short,
                    TierNumeralRead::Uncertain,
                    "Short mode must reject '{text}' as Uncertain, got {short:?}"
                );
            }
        }

        // 2. Upscaled 54x55 crops (crisp 1080p-scale glyphs rendered directly on 54x55)
        //    for representative Extended numerals including 5-glyph `XVIII` and `XX`.
        for (text, expected) in [
            ("I", 1u8),
            ("IV", 4),
            ("IX", 9),
            ("X", 10),
            ("XI", 11),
            ("XIV", 14),
            ("XV", 15),
            ("XVIII", 18),
            ("XIX", 19),
            ("XX", 20),
        ] {
            let mut slot_54 = make_slot(54, 55);
            let gap = 2usize;
            let total_w: usize = text.chars().map(glyph_w).sum::<usize>()
                + gap * text.chars().count().saturating_sub(1);
            let mut cursor_x = 51usize.saturating_sub(total_w);
            for ch in text.chars() {
                paint_outlined_bitmap_sized(
                    &mut slot_54.rgba,
                    54,
                    55,
                    cursor_x,
                    36,
                    glyph_rows(ch),
                    white,
                );
                cursor_x += glyph_w(ch) + gap;
            }
            assert_eq!(
                read_tier_numeral_with_mode(&slot_54, TierNumeralMode::Extended),
                TierNumeralRead::Roman(expected),
                "upscaled 54x55 Extended mode failed for '{text}'"
            );
        }

        // Regression: bottom-eroded `X` in `XI` must NEVER misclassify as `V` (`Roman(6)`).
        let eroded_x = [
            "##....##", "##....##", ".##..##.", ".##..##.", "..####..", "...##...", "...##...",
            "..####..", ".##..##.",
        ];
        let mut eroded_xi = make_slot(70, 70);
        paint_outlined_bitmap(&mut eroded_xi.rgba, 53, 48, &eroded_x, white);
        paint_outlined_bitmap(&mut eroded_xi.rgba, 63, 48, &bar12, white);
        assert_eq!(
            read_tier_numeral_with_mode(&eroded_xi, TierNumeralMode::Extended),
            TierNumeralRead::Uncertain,
            "bottom-eroded X in XI must fail closed to Uncertain, never Roman(6)"
        );

        // 3. Clean corner and red Waystone numeral still return None in Extended mode.
        assert_eq!(
            read_tier_numeral_with_mode(&make_slot(70, 70), TierNumeralMode::Extended),
            TierNumeralRead::None
        );
        let red_xv = render_roman_70("XV", 66, [235, 70, 65, 255]);
        assert_eq!(
            read_tier_numeral_with_mode(&red_xv, TierNumeralMode::Extended),
            TierNumeralRead::None
        );

        // 4. Malformed Roman sequences and >5-glyph strings must return Uncertain.
        for bad in [
            "IIX", "VX", "IIII", "XXI", "VIV", "IVX", "IIV", "VV", "XXV", "XVIIII",
        ] {
            let slot = render_roman_70(bad, 66, white);
            assert_eq!(
                read_tier_numeral_with_mode(&slot, TierNumeralMode::Extended),
                TierNumeralRead::Uncertain,
                "malformed '{bad}' must return Uncertain"
            );
        }

        // 5. Left-clipped XVIII across `rx0 = (70 * 18) / 100 = 12` must return Uncertain
        //    (NEVER Roman(8)), whereas unclipped XVIII starting at `x = 12` or `x = 13` reads
        //    cleanly as Roman(18).
        let mut seam_clipped = make_slot(70, 70);
        let mut flush_rx0 = make_slot(70, 70);
        let mut inside_rx0 = make_slot(70, 70);
        for (ch, x0) in [('X', 12usize), ('V', 26), ('I', 40), ('I', 47), ('I', 54)] {
            paint_outlined_bitmap(&mut seam_clipped.rgba, x0 - 1, 48, glyph_rows(ch), white);
            paint_outlined_bitmap(&mut flush_rx0.rgba, x0, 48, glyph_rows(ch), white);
            paint_outlined_bitmap(&mut inside_rx0.rgba, x0 + 1, 48, glyph_rows(ch), white);
        }
        assert_eq!(
            read_tier_numeral_with_mode(&seam_clipped, TierNumeralMode::Extended),
            TierNumeralRead::Uncertain,
            "1px left-clipped XVIII crossing rx0=12 must return Uncertain, never Roman(8)"
        );
        assert_eq!(
            read_tier_numeral_with_mode(&flush_rx0, TierNumeralMode::Extended),
            TierNumeralRead::Roman(18),
            "unclipped XVIII flush with rx0=12 (dark outline at x=11) must read Roman(18)"
        );
        assert_eq!(
            read_tier_numeral_with_mode(&inside_rx0, TierNumeralMode::Extended),
            TierNumeralRead::Roman(18),
            "XVIII starting 1px inside rx0=12 must read Roman(18)"
        );
        // Half-clipped X straddling rx0=12 (`X` at 8..=15, `I3` at 52..=53 >= abs_min_right_x=52)
        // AND fully-outside X on 56x56 (`X` at 2..=9 < rx0=10, `VIII` fully inside ROI ending at
        // 47 >= abs_min_right_x=42): both must return Uncertain, NEVER Roman(8).
        let mut half_clipped_xviii = make_slot(70, 70);
        for (ch, x0) in [('X', 8usize), ('V', 22), ('I', 36), ('I', 44), ('I', 52)] {
            paint_outlined_bitmap(&mut half_clipped_xviii.rgba, x0, 48, glyph_rows(ch), white);
        }
        assert_eq!(
            read_tier_numeral_with_mode(&half_clipped_xviii, TierNumeralMode::Extended),
            TierNumeralRead::Uncertain,
            "partially clipped X before VIII must return Uncertain, never Roman(8)"
        );
        let mut outside_x_xviii = make_slot(56, 56);
        for (ch, x0) in [('X', 2usize), ('V', 16), ('I', 30), ('I', 38), ('I', 46)] {
            paint_outlined_bitmap_sized(
                &mut outside_x_xviii.rgba,
                56,
                56,
                x0,
                40,
                glyph_rows(ch),
                white,
            );
        }
        assert_eq!(
            read_tier_numeral_with_mode(&outside_x_xviii, TierNumeralMode::Extended),
            TierNumeralRead::Uncertain,
            "X fully left of rx0=10 before VIII must trigger left continuation guard, never Roman(8)"
        );

        // 6. Non-X wide glyphs (e.g. 'H' with full-width crossbar) must NOT classify as X.
        let h_glyph: [&str; GLYPH_H] = [
            "##....##", "##....##", "##....##", "##....##", "##....##", "########", "########",
            "##....##", "##....##", "##....##", "##....##", "##....##",
        ];
        let mut h_slot = make_slot(70, 70);
        paint_outlined_bitmap(&mut h_slot.rgba, 56, 48, &h_glyph, white);
        assert_eq!(
            read_tier_numeral_with_mode(&h_slot, TierNumeralMode::Extended),
            TierNumeralRead::Uncertain,
            "'H' glyph must never classify as Roman X"
        );

        // 7. Upscaled narrow soft `I -> II` recovery is strictly Short-only, disabled in Extended.
        let mut split_ii = make_slot(53, 53);
        let core = [248, 248, 246, 255];
        let soft = [180, 180, 178, 255];
        let bar10 = ["##"; 10];
        paint_outlined_bitmap_sized(&mut split_ii.rgba, 53, 53, 40, 36, &bar10, white);
        paint_outlined_bitmap_sized(&mut split_ii.rgba, 53, 53, 45, 36, &bar10, soft);
        for y in [36usize, 37, 44, 45] {
            for x in 45..=46usize {
                let off = (y * 53 + x) * 4;
                split_ii.rgba[off..off + 4].copy_from_slice(&core);
            }
        }
        assert_eq!(
            read_tier_numeral_with_mode(&split_ii, TierNumeralMode::Short),
            TierNumeralRead::Roman(2)
        );
        assert_eq!(
            read_tier_numeral_with_mode(&split_ii, TierNumeralMode::Extended),
            TierNumeralRead::Uncertain,
            "Extended mode must NOT run Short's upscaled soft I->II recovery"
        );

        // 8. Bright artwork solely in the widened left band (x in 18%..52%, < abs_min_right_x)
        //    must NOT produce a false Roman read or Uncertain on a clean bottom-right corner.
        let mut left_art = make_slot(70, 70);
        paint_outlined_bitmap(&mut left_art.rgba, 15, 48, &ROMAN_X_TEMPLATES[0], white);
        assert_eq!(
            read_tier_numeral_with_mode(&left_art, TierNumeralMode::Extended),
            TierNumeralRead::None,
            "bright artwork left of abs_min_right_x must stay None"
        );
    }

    #[test]
    fn tier_numeral_xviii_boundary_cells_never_truncate_to_viii_or_iii() {
        let white = [252, 252, 250, 255];
        let bar12 = ["##"; 12];
        let glyph_rows = |ch: char| -> &[&str] {
            match ch {
                'I' => &bar12,
                'V' => &ROMAN_V_TEMPLATES[0],
                'X' => &ROMAN_X_TEMPLATES[0],
                _ => unreachable!("unexpected roman glyph {ch}"),
            }
        };
        let glyph_w = |ch: char| -> usize {
            match ch {
                'I' => 2,
                'V' | 'X' => GLYPH_W,
                _ => unreachable!("unexpected roman glyph {ch}"),
            }
        };

        let render_xviii = |dim: usize, empty_gap: usize| -> (FrameSnapshot, usize) {
            let mut rgba = vec![0u8; dim * dim * 4];
            for px in rgba.as_chunks_mut::<4>().0 {
                *px = [18, 16, 22, 255];
            }
            let total_w: usize = "XVIII".chars().map(glyph_w).sum::<usize>() + 4 * empty_gap;
            let right_edge = dim - 4;
            let start_x = right_edge.saturating_sub(total_w);
            let y0 = dim - 16;
            let mut cursor_x = start_x;
            for ch in "XVIII".chars() {
                paint_outlined_bitmap_sized(
                    &mut rgba,
                    dim,
                    dim,
                    cursor_x,
                    y0,
                    glyph_rows(ch),
                    white,
                );
                cursor_x += glyph_w(ch) + empty_gap;
            }
            (
                FrameSnapshot {
                    width: dim as u32,
                    height: dim as u32,
                    rgba,
                },
                start_x,
            )
        };

        // Exact boundary matrix at 56x56 (gap=5,6), 60x60 (gap=6), and 70x70 (gap=5), checking
        // both empty-column spacing (`empty_gap`) and bbox-delta spacing (`empty_gap = delta - 1`).
        for (dim, empty_gap) in [
            (56usize, 4usize), // bbox delta 5
            (56, 5),           // empty gap 5 / bbox delta 6
            (56, 6), // empty gap 6 (X starts at x=6 < rx0=10 -> must be Uncertain, never 8)
            (60, 5), // bbox delta 6
            (60, 6), // empty gap 6 (X starts at x=10 == rx0=10 -> fits cleanly -> Roman(18))
            (70, 4), // bbox delta 5
            (70, 5), // empty gap 5
        ] {
            let (slot, start_x) = render_xviii(dim, empty_gap);
            let ext_rx0 = (dim * 18) / 100;
            let ext = read_tier_numeral_with_mode(&slot, TierNumeralMode::Extended);
            let short = read_tier_numeral_with_mode(&slot, TierNumeralMode::Short);

            if start_x >= ext_rx0 {
                assert_eq!(
                    ext,
                    TierNumeralRead::Roman(18),
                    "Extended must read Roman(18) when full XVIII fits (dim={dim}, gap={empty_gap}, start_x={start_x}, rx0={ext_rx0}); got {ext:?}"
                );
            } else {
                assert_eq!(
                    ext,
                    TierNumeralRead::Uncertain,
                    "Extended must return Uncertain (NEVER Roman(8)) when XVIII is truncated left of rx0 (dim={dim}, gap={empty_gap}, start_x={start_x}, rx0={ext_rx0}); got {ext:?}"
                );
            }
            assert_eq!(
                short,
                TierNumeralRead::Uncertain,
                "Short mode must NEVER return Roman(3) on XVIII (dim={dim}, gap={empty_gap}); got {short:?}"
            );
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn tier_numeral_extended_bottom_eroded_x_never_reads_as_v_or_vi() {
        let white = [252, 252, 250, 255];
        let faint = [135, 135, 135, 255];
        let make_slot = |dim: usize| {
            let mut rgba = vec![0u8; dim * dim * 4];
            for px in rgba.as_chunks_mut::<4>().0 {
                *px = [18, 16, 22, 255];
            }
            FrameSnapshot {
                width: dim as u32,
                height: dim as u32,
                rgba,
            }
        };

        // 1. Exhaustive bottom-erosion sweep: erase bottom 1..=5 rows from ALL ROMAN_X_TEMPLATES
        //    (standalone `X` AND `XI` with both 10px and 12px `I`, across 54/56/60/70px cells).
        for (tmpl_idx, tmpl) in ROMAN_X_TEMPLATES.iter().enumerate() {
            for erase_rows in 1..=5usize {
                let kept_h = GLYPH_H - erase_rows;
                let eroded = &tmpl[..kept_h];

                for dim in [54usize, 56, 60, 70] {
                    let y0 = dim - 18;

                    // Standalone eroded X -> NEVER Roman(5).
                    let mut solo = make_slot(dim);
                    paint_outlined_bitmap_sized(
                        &mut solo.rgba,
                        dim,
                        dim,
                        dim - 14,
                        y0,
                        eroded,
                        white,
                    );
                    let solo_res = read_tier_numeral_with_mode(&solo, TierNumeralMode::Extended);
                    assert_ne!(
                        solo_res,
                        TierNumeralRead::Roman(5),
                        "eroded X tmpl[{tmpl_idx}] (-{erase_rows} rows, bh={kept_h}, dim={dim}) must NEVER read as Roman(5); got {solo_res:?}"
                    );

                    // Eroded X + I (`XI` with 10px and 12px I, both top-aligned and bottom-aligned)
                    // -> NEVER Roman(6) and NEVER Roman(1).
                    for i_h in [10usize, 12] {
                        let i_rows = vec!["##"; i_h];
                        for bottom_aligned in [false, true] {
                            let x_y = if bottom_aligned {
                                (y0 + i_h).saturating_sub(kept_h)
                            } else {
                                y0
                            };
                            let mut xi = make_slot(dim);
                            paint_outlined_bitmap_sized(
                                &mut xi.rgba,
                                dim,
                                dim,
                                dim - 17,
                                x_y,
                                eroded,
                                white,
                            );
                            paint_outlined_bitmap_sized(
                                &mut xi.rgba,
                                dim,
                                dim,
                                dim - 7,
                                y0,
                                &i_rows,
                                white,
                            );
                            let xi_res =
                                read_tier_numeral_with_mode(&xi, TierNumeralMode::Extended);
                            assert_ne!(
                                xi_res,
                                TierNumeralRead::Roman(6),
                                "eroded XI tmpl[{tmpl_idx}] (-{erase_rows} rows, i_h={i_h}, bottom_aligned={bottom_aligned}, dim={dim}) must NEVER read as Roman(6); got {xi_res:?}"
                            );
                            assert_ne!(
                                xi_res,
                                TierNumeralRead::Roman(1),
                                "eroded XI tmpl[{tmpl_idx}] (-{erase_rows} rows, i_h={i_h}, bottom_aligned={bottom_aligned}, dim={dim}) must NEVER read as Roman(1); got {xi_res:?}"
                            );
                        }
                    }
                }
            }
        }

        // 2. Dimmed-lower-leg X (top rows bright like a V, lower 3-4 rows dimmed to faint 135
        //    widening outward 1..4px below max_y) -> must be rejected by lower-remnant guard.
        let mut faint_legs_v = make_slot(70);
        paint_outlined_bitmap(&mut faint_legs_v.rgba, 56, 46, &ROMAN_V_TEMPLATES[0], white);
        paint_outlined_bitmap(
            &mut faint_legs_v.rgba,
            56,
            58,
            &[".##..##.", "##....##"],
            faint,
        );
        assert_eq!(
            read_tier_numeral_with_mode(&faint_legs_v, TierNumeralMode::Extended),
            TierNumeralRead::Uncertain,
            "V candidate with faint outward-widening X leg remnants 1..4px below max_y must return Uncertain"
        );

        // Sanity: clean 12px V and VI still read cleanly in Extended mode.
        let mut clean_v = make_slot(70);
        paint_outlined_bitmap(&mut clean_v.rgba, 56, 48, &ROMAN_V_TEMPLATES[0], white);
        assert_eq!(
            read_tier_numeral_with_mode(&clean_v, TierNumeralMode::Extended),
            TierNumeralRead::Roman(5)
        );
        let mut clean_vi = make_slot(70);
        let bar12 = ["##"; 12];
        paint_outlined_bitmap(&mut clean_vi.rgba, 53, 48, &ROMAN_V_TEMPLATES[0], white);
        paint_outlined_bitmap(&mut clean_vi.rgba, 63, 48, &bar12, white);
        assert_eq!(
            read_tier_numeral_with_mode(&clean_vi, TierNumeralMode::Extended),
            TierNumeralRead::Roman(6)
        );
    }

    #[test]
    fn tier_numeral_split_i_returns_uncertain_never_drops_numeral() {
        let white = [252, 252, 250, 255];
        let dark = [6, 6, 8, 255];
        let glyph_w = |ch: char| -> usize {
            match ch {
                'I' => 2,
                'V' | 'X' => GLYPH_W,
                _ => unreachable!("unexpected roman glyph {ch}"),
            }
        };

        // Cover trailing and interior split `I` on XI, XII, XIII, VI with both 1-row and 2-row
        // middle gaps across 56x56, 60x60, and 70x70 crops (including 11px `I` with 1-row gap ->
        // two 5px fragments that previously bypassed the `bh >= 6` adjacency filter).
        let cases: [(&str, usize); 6] = [
            ("XI", 1),
            ("XII", 2),
            ("XII", 1),
            ("XIII", 3),
            ("XIII", 2),
            ("VI", 1),
        ];

        for dim in [56usize, 60, 70] {
            for i_height in [11usize, 12] {
                let i_rows = vec!["##"; i_height];
                for gap_rows in [1usize, 2] {
                    let mid_y = i_height / 2;
                    for &(text, split_idx) in &cases {
                        let mut rgba = vec![0u8; dim * dim * 4];
                        for px in rgba.as_chunks_mut::<4>().0 {
                            *px = [18, 16, 22, 255];
                        }
                        let gap = 2usize;
                        let total_w: usize = text.chars().map(glyph_w).sum::<usize>()
                            + gap * text.chars().count().saturating_sub(1);
                        let mut cursor_x = (dim - 4).saturating_sub(total_w);
                        let y0 = dim - 16;
                        let mut split_x = 0usize;

                        for (idx, ch) in text.chars().enumerate() {
                            if idx == split_idx {
                                split_x = cursor_x;
                            }
                            let rows: &[&str] = match ch {
                                'I' => &i_rows,
                                'V' => &ROMAN_V_TEMPLATES[0],
                                'X' => &ROMAN_X_TEMPLATES[0],
                                _ => unreachable!("unexpected roman glyph {ch}"),
                            };
                            paint_outlined_bitmap_sized(
                                &mut rgba, dim, dim, cursor_x, y0, rows, white,
                            );
                            cursor_x += glyph_w(ch) + gap;
                        }

                        // Erase 1 or 2 middle rows of the target `I` to split it into ~5px halves.
                        for dy in 0..gap_rows {
                            let y = y0 + mid_y + dy;
                            for x in split_x..(split_x + 2) {
                                let off = (y * dim + x) * 4;
                                rgba[off..off + 4].copy_from_slice(&dark);
                            }
                        }

                        let frame = FrameSnapshot {
                            width: dim as u32,
                            height: dim as u32,
                            rgba,
                        };
                        let res = read_tier_numeral_with_mode(&frame, TierNumeralMode::Extended);
                        assert_eq!(
                            res,
                            TierNumeralRead::Uncertain,
                            "Extended split I (text={text}, split_idx={split_idx}, dim={dim}, i_h={i_height}, gap_rows={gap_rows}) must return Uncertain; got {res:?}"
                        );
                        if text == "VI" {
                            let short_res =
                                read_tier_numeral_with_mode(&frame, TierNumeralMode::Short);
                            assert_eq!(
                                short_res,
                                TierNumeralRead::Uncertain,
                                "Short split I on VI (dim={dim}, i_h={i_height}, gap_rows={gap_rows}) must return Uncertain, never Roman(5); got {short_res:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn winrt_ocr_lists_languages_and_initializes_auto_engine() {
        let langs = available_ocr_languages_checked().expect("WinRT OCR language enumeration");
        assert!(
            !langs.is_empty(),
            "expected at least one installed Windows OCR language pack"
        );
        assert_eq!(available_ocr_languages(), langs);
        let engine = OcrEngineHandle::new(GameLanguage::Auto).expect("auto OCR engine");
        assert_ne!(engine.resolved_tag(), "");
    }
}
