//! Zero-I/O vision, OCR, and overlay annotation contracts shared across `poe2-vision` and overlay
//! modules.

use serde::{Deserialize, Serialize};

use crate::market::PriceConfidence;

/// Axis-aligned rectangle in non-negative frame pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Axis-aligned rectangle in virtual-desktop screen coordinates (supports negative multi-monitor origins).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ScreenRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// Immutable single-shot RGBA8 screenshot captured from one manual user key press.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameSnapshot {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl FrameSnapshot {
    /// Expected byte length for an RGBA8 buffer of `width x height`, guarding against overflow.
    #[must_use]
    pub fn expected_byte_len(width: u32, height: u32) -> Option<usize> {
        usize::try_from(width)
            .ok()?
            .checked_mul(usize::try_from(height).ok()?)?
            .checked_mul(4)
    }

    /// Returns `true` when `rgba` matches `width * height * 4` bytes.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        Self::expected_byte_len(self.width, self.height) == Some(self.rgba.len())
    }
}

/// Supported game client locales (all Path of Exile 2 client languages).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum GameLanguage {
    #[default]
    Auto,
    En,
    Ru,
    De,
    Fr,
    Es,
    Pt,
    Ko,
    Ja,
    Th,
    ZhTw,
}

impl GameLanguage {
    /// BCP-47 language tag used by `Windows.Media.Ocr` and locale matching.
    #[must_use]
    pub const fn bcp47_tag(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::En => Some("en-US"),
            Self::Ru => Some("ru-RU"),
            Self::De => Some("de-DE"),
            Self::Fr => Some("fr-FR"),
            Self::Es => Some("es-ES"),
            Self::Pt => Some("pt-BR"),
            Self::Ko => Some("ko-KR"),
            Self::Ja => Some("ja-JP"),
            Self::Th => Some("th-TH"),
            Self::ZhTw => Some("zh-Hant-TW"),
        }
    }

    /// Parses a language code from config (`en`, `ru`, `de`, `zh-TW`, `auto`, etc.).
    #[must_use]
    pub fn from_code(code: &str) -> Self {
        match code.trim().to_ascii_lowercase().as_str() {
            "en" | "en-us" | "en-gb" => Self::En,
            "ru" | "ru-ru" => Self::Ru,
            "de" | "de-de" => Self::De,
            "fr" | "fr-fr" => Self::Fr,
            "es" | "es-es" => Self::Es,
            "pt" | "pt-br" => Self::Pt,
            "ko" | "ko-kr" => Self::Ko,
            "ja" | "ja-jp" => Self::Ja,
            "th" | "th-th" => Self::Th,
            "zh" | "zh-tw" | "zh-hant" | "zh-hant-tw" => Self::ZhTw,
            _ => Self::Auto,
        }
    }
}

/// Single recognized text line from OCR with its bounding rectangle in frame coordinates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OcrLine {
    pub text: String,
    pub rect: Rect,
}

/// Read-only visual annotation rendered by the click-through overlay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayAnnotation {
    pub rect: Rect,
    pub badge_text: String,
    pub highlight_rank: Option<u8>,
    pub confidence: PriceConfidence,
    pub tooltip_lines: Vec<String>,
    #[serde(default)]
    pub is_slot: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_snapshot_validates_byte_length_and_overflow() {
        let ok = FrameSnapshot {
            width: 3,
            height: 2,
            rgba: vec![0; 24],
        };
        assert!(ok.is_valid());
        assert_eq!(FrameSnapshot::expected_byte_len(3, 2), Some(24));
        assert_eq!(FrameSnapshot::expected_byte_len(u32::MAX, u32::MAX), None);

        let bad = FrameSnapshot {
            width: 3,
            height: 2,
            rgba: vec![0; 20],
        };
        assert!(!bad.is_valid());
    }

    #[test]
    fn game_language_parses_codes_and_maps_bcp47() {
        assert_eq!(GameLanguage::from_code("en-US"), GameLanguage::En);
        assert_eq!(GameLanguage::from_code("ru"), GameLanguage::Ru);
        assert_eq!(GameLanguage::from_code("zh-TW"), GameLanguage::ZhTw);
        assert_eq!(GameLanguage::from_code("unknown"), GameLanguage::Auto);
        assert_eq!(GameLanguage::Auto.bcp47_tag(), None);
        assert_eq!(GameLanguage::Ru.bcp47_tag(), Some("ru-RU"));
        assert_eq!(GameLanguage::ZhTw.bcp47_tag(), Some("zh-Hant-TW"));
    }
}
