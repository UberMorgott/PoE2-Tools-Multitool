pub mod capture;
#[forbid(unsafe_code)]
pub mod error;
#[forbid(unsafe_code)]
pub mod essence;
#[forbid(unsafe_code)]
pub mod expedition;
#[forbid(unsafe_code)]
pub mod game_view;
#[forbid(unsafe_code)]
pub mod image_buf;
#[forbid(unsafe_code)]
pub mod ocr;
pub mod overlay_capture;
#[forbid(unsafe_code)]
pub mod ritual;
#[forbid(unsafe_code)]
pub mod scanner;
#[forbid(unsafe_code)]
pub mod stash;
pub mod win_ocr;

pub use capture::{
    CaptureMethod, CapturedWindow, capture_poe2_window_png, capture_window_by_title_png,
};
pub use error::{Result, VisionError};
pub use essence::{
    CORRUPTED_ESSENCES, EssenceMonolithDetection, EssenceTier, ParsedEssenceLine, SPECIAL_ESSENCES,
    detect_essence_monolith, is_monolith_anchor_line, next_tier_name, parse_essence_line,
};
pub use expedition::{
    RuneshapeGemKind, RuneshapeGemLine, RuneshapePanel, default_runeshape_list_rect,
    locate_runeshape_panel, parse_runeshape_gem, parse_runeshape_line, runeshape_list_rect,
};
pub use game_view::{
    MAX_UI_ASPECT, NormalizedView, REF_HEIGHT, compute_masked_ncc, crop_rgba, normalize_to_1440,
};
pub use image_buf::RgbaImage;
pub use ocr::{OcrReading, parse_stack_text, read_stack_count};
pub use overlay_capture::{
    CaptureError, MAX_CAPTURE_DIM, OverlayCaptureMethod, SingleShotCapture, WindowInfo,
    WindowsSingleShotCapture, capture_hwnd_once, foreground_poe2_window, select_capture_method,
};
pub use ritual::{
    ALL_SLOT_SIZES, DetectedSlot, IconMatch, IconMatchConfig, IconTemplate, NOMINAL_CELL_PX_1440,
    PreparedIcon, PreparedIconBank, RITUAL_GRID_COLS, RITUAL_GRID_ROWS, RitualGrid,
    RitualGridAnalysis, SlotMatchThresholds, SlotTint, TiledRitualSlot, VisualConfidence,
    analyze_ritual_grid, detect_occupied_slots, locate_ritual_grid, match_slot_icon,
    match_slot_icon_in_frame, normalized_template_dims, segment_and_match_ritual_slots,
    segment_and_match_ritual_slots_with_analysis, segment_and_match_ritual_slots_with_bank,
};
pub use scanner::{
    DetectedCurrency, IconLibrary, ScanConfig, ScanResult, scan_stash_png,
    scan_stash_png_with_config,
};
pub use stash::{
    DetectedPanel, StashItemPolicy, StashMatchKind, StashPanelKind, StashScanConfig,
    StashScanResult, StashSlotMatch, default_stash_item_policy, detect_stash_panels,
    resolve_tiered_1x1_match, scan_stash_frame,
};
pub use win_ocr::{
    OcrEngineHandle, OverlayVisionError, StackOcrReading, StackRead, TierNumeralMode,
    TierNumeralRead, available_ocr_languages, available_ocr_languages_checked,
    ensure_winrt_mta_alive, ocr_language_available, parse_stack_text_u32,
    read_stack_count_detailed, read_stack_count_u32, read_stack_status, read_tier_numeral,
    read_tier_numeral_with_mode,
};
