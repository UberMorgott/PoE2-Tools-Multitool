use poe2_core::DisplayCurrency;
use poe2_data::CatalogStore;
use serde::{Deserialize, Serialize};

use crate::error::AppError;
use crate::hotkey::{
    DEFAULT_HOTKEY, DEFAULT_OVERLAY_HIDE_HOTKEY, DEFAULT_OVERLAY_SCAN_HOTKEY, HOTKEY_SETTING_KEY,
    HotkeyRuntime, HotkeySlot, HotkeySpec,
};

/// SQLite `app_settings` key storing the unified `MultitoolSettings` JSON payload.
pub const MULTITOOL_SETTINGS_KEY: &str = "multitool_settings";

/// Default GitHub repository for update checks.
pub const DEFAULT_UPDATE_REPO: &str = "UberMorgott/PoE2-Tools-Multitool";

const fn default_version() -> u64 {
    1
}

const fn default_true() -> bool {
    true
}

fn default_language() -> String {
    "ru".to_owned()
}

fn default_wallet_scan_hotkey() -> String {
    DEFAULT_HOTKEY.to_owned()
}

fn default_overlay_scan_hotkey() -> String {
    DEFAULT_OVERLAY_SCAN_HOTKEY.to_owned()
}

fn default_overlay_hide_hotkey() -> String {
    DEFAULT_OVERLAY_HIDE_HOTKEY.to_owned()
}

fn default_update_repo() -> String {
    DEFAULT_UPDATE_REPO.to_owned()
}

/// Global hotkey bindings for the 3 Win32 slots.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct HotkeyBindings {
    #[serde(default = "default_wallet_scan_hotkey")]
    pub wallet_scan: String,
    #[serde(default = "default_overlay_scan_hotkey")]
    pub overlay_scan: String,
    #[serde(default = "default_overlay_hide_hotkey")]
    pub overlay_hide: String,
}

impl Default for HotkeyBindings {
    fn default() -> Self {
        Self {
            wallet_scan: default_wallet_scan_hotkey(),
            overlay_scan: default_overlay_scan_hotkey(),
            overlay_hide: default_overlay_hide_hotkey(),
        }
    }
}

/// Hold-modifier key toggling Stash/Inventory overlay badges from per-unit prices to stack totals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StackModifier {
    #[default]
    Shift,
    Ctrl,
    Alt,
}

/// Overlay display & visibility preferences.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct OverlaySettings {
    #[serde(default = "default_true")]
    pub show_unknown_badges: bool,
    #[serde(default)]
    pub show_legend: bool,
    #[serde(default = "default_true")]
    pub hide_on_focus_loss: bool,
    #[serde(default)]
    pub copy_overlay_screenshot: bool,
    #[serde(default)]
    pub min_display_ex: f64,
    #[serde(default)]
    pub stack_modifier: StackModifier,
    #[serde(default = "default_true")]
    pub runeshape_gem_trade2_pricing: bool,
}

impl Default for OverlaySettings {
    fn default() -> Self {
        Self {
            show_unknown_badges: true,
            show_legend: false,
            hide_on_focus_loss: true,
            copy_overlay_screenshot: false,
            min_display_ex: 0.0,
            stack_modifier: StackModifier::default(),
            runeshape_gem_trade2_pricing: true,
        }
    }
}

/// Feature module enable flags.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct ModuleSettings {
    #[serde(default = "default_true")]
    pub expedition: bool,
    #[serde(default = "default_true")]
    pub ritual: bool,
    #[serde(default = "default_true")]
    pub essence_vaal: bool,
    #[serde(default = "default_true")]
    pub stash_pricer: bool,
}

impl Default for ModuleSettings {
    fn default() -> Self {
        Self {
            expedition: true,
            ritual: true,
            essence_vaal: true,
            stash_pricer: true,
        }
    }
}

/// Self-update preferences (GitHub Releases).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct UpdateSettings {
    #[serde(default = "default_true")]
    pub auto_check: bool,
    #[serde(default)]
    pub auto_install: bool,
    #[serde(default = "default_update_repo")]
    pub repo: String,
}

impl Default for UpdateSettings {
    fn default() -> Self {
        Self {
            auto_check: true,
            auto_install: false,
            repo: default_update_repo(),
        }
    }
}

/// Unified portable settings persisted under SQLite `app_settings["multitool_settings"]`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MultitoolSettings {
    #[serde(default = "default_version")]
    pub version: u64,
    #[serde(default)]
    pub league: String,
    #[serde(default)]
    pub display_currency: DisplayCurrency,
    #[serde(default = "default_language")]
    pub language: String,
    #[serde(default)]
    pub hotkeys: HotkeyBindings,
    #[serde(default)]
    pub overlay: OverlaySettings,
    #[serde(default)]
    pub modules: ModuleSettings,
    #[serde(default)]
    pub updates: UpdateSettings,
}

impl Default for MultitoolSettings {
    fn default() -> Self {
        Self {
            version: default_version(),
            league: String::new(),
            display_currency: DisplayCurrency::default(),
            language: default_language(),
            hotkeys: HotkeyBindings::default(),
            overlay: OverlaySettings::default(),
            modules: ModuleSettings::default(),
            updates: UpdateSettings::default(),
        }
    }
}

/// Partial patch for `hotkeys`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct HotkeyBindingsPatch {
    pub wallet_scan: Option<String>,
    pub overlay_scan: Option<String>,
    pub overlay_hide: Option<String>,
}

/// Partial patch for `overlay`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OverlaySettingsPatch {
    pub show_unknown_badges: Option<bool>,
    pub show_legend: Option<bool>,
    pub hide_on_focus_loss: Option<bool>,
    pub copy_overlay_screenshot: Option<bool>,
    pub min_display_ex: Option<f64>,
    pub stack_modifier: Option<StackModifier>,
    pub runeshape_gem_trade2_pricing: Option<bool>,
}

/// Partial patch for `modules`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ModuleSettingsPatch {
    pub expedition: Option<bool>,
    pub ritual: Option<bool>,
    pub essence_vaal: Option<bool>,
    pub stash_pricer: Option<bool>,
}

/// Partial patch for `updates`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct UpdateSettingsPatch {
    pub auto_check: Option<bool>,
    pub auto_install: Option<bool>,
    pub repo: Option<String>,
}

/// Partial JSON payload accepted by `PATCH /api/settings`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SettingsPatch {
    pub league: Option<String>,
    pub display_currency: Option<DisplayCurrency>,
    pub language: Option<String>,
    pub hotkeys: Option<HotkeyBindingsPatch>,
    pub overlay: Option<OverlaySettingsPatch>,
    pub modules: Option<ModuleSettingsPatch>,
    pub updates: Option<UpdateSettingsPatch>,
}

/// Live OS registration status for a single hotkey slot.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct HotkeySlotStatus {
    pub combo: String,
    pub active: bool,
    pub error: Option<String>,
}

/// Live OS registration status across all 3 global hotkey slots.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct HotkeyStatusMap {
    pub wallet_scan: HotkeySlotStatus,
    pub overlay_scan: HotkeySlotStatus,
    pub overlay_hide: HotkeySlotStatus,
}

impl HotkeyStatusMap {
    /// Builds a live status map from the current `HotkeyRuntime`.
    #[must_use]
    pub fn from_runtime(rt: &HotkeyRuntime) -> Self {
        let mk = |slot: HotkeySlot| {
            let st = rt.slot(slot);
            HotkeySlotStatus {
                combo: st.saved.canonical().to_owned(),
                active: st.active,
                error: st.error.clone(),
            }
        };
        Self {
            wallet_scan: mk(HotkeySlot::WalletScan),
            overlay_scan: mk(HotkeySlot::OverlayScan),
            overlay_hide: mk(HotkeySlot::OverlayHide),
        }
    }
}

/// Authoritative response returned by `GET /api/settings`, `PATCH /api/settings`,
/// and broadcast over SSE `settings_changed`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SettingsResponse {
    pub settings: MultitoolSettings,
    pub hotkey_status: HotkeyStatusMap,
    pub current_version: String,
}

impl SettingsResponse {
    /// Builds a `SettingsResponse` from in-memory settings and hotkey runtime state.
    #[must_use]
    pub fn new(settings: MultitoolSettings, rt: &HotkeyRuntime) -> Self {
        Self {
            settings,
            hotkey_status: HotkeyStatusMap::from_runtime(rt),
            current_version: env!("CARGO_PKG_VERSION").to_owned(),
        }
    }
}

impl SettingsPatch {
    /// Returns `[wallet_scan_patched, overlay_scan_patched, overlay_hide_patched]`.
    #[must_use]
    pub const fn patched_hotkey_slots(&self) -> [bool; 3] {
        match &self.hotkeys {
            Some(hk) => [
                hk.wallet_scan.is_some(),
                hk.overlay_scan.is_some(),
                hk.overlay_hide.is_some(),
            ],
            None => [false; 3],
        }
    }

    /// Validates and applies this partial patch onto `current`, returning the canonicalized next
    /// settings (with unchanged `version`; caller bumps `version` on persistence) and parsed
    /// `[WalletScan, OverlayScan, OverlayHide]` hotkey specs.
    ///
    /// # Errors
    /// Returns a localized Russian validation error if any field or hotkey combination is invalid
    /// or if two hotkey slots collide.
    pub fn apply_to(
        &self,
        current: &MultitoolSettings,
    ) -> Result<(MultitoolSettings, [HotkeySpec; 3]), String> {
        let mut next = current.clone();

        if let Some(ref league) = self.league {
            league.trim().clone_into(&mut next.league);
        }
        if let Some(currency) = self.display_currency {
            next.display_currency = currency;
        }
        if let Some(ref lang) = self.language {
            let norm = lang.trim().to_ascii_lowercase();
            if norm != "ru" && norm != "en" {
                return Err(format!(
                    "Неподдерживаемый язык «{lang}». Допустимы только «ru» и «en»."
                ));
            }
            next.language = norm;
        }

        if let Some(ref ov) = self.overlay {
            if let Some(v) = ov.show_unknown_badges {
                next.overlay.show_unknown_badges = v;
            }
            if let Some(v) = ov.show_legend {
                next.overlay.show_legend = v;
            }
            if let Some(v) = ov.hide_on_focus_loss {
                next.overlay.hide_on_focus_loss = v;
            }
            if let Some(v) = ov.copy_overlay_screenshot {
                next.overlay.copy_overlay_screenshot = v;
            }
            if let Some(min_ex) = ov.min_display_ex {
                if !min_ex.is_finite() || min_ex < 0.0 {
                    return Err(
                        "Порог min_display_ex должен быть конечным неотрицательным числом."
                            .to_owned(),
                    );
                }
                next.overlay.min_display_ex = min_ex;
            }
            if let Some(modifier) = ov.stack_modifier {
                next.overlay.stack_modifier = modifier;
            }
            if let Some(v) = ov.runeshape_gem_trade2_pricing {
                next.overlay.runeshape_gem_trade2_pricing = v;
            }
        }

        if let Some(ref mods) = self.modules {
            if let Some(v) = mods.expedition {
                next.modules.expedition = v;
            }
            if let Some(v) = mods.ritual {
                next.modules.ritual = v;
            }
            if let Some(v) = mods.essence_vaal {
                next.modules.essence_vaal = v;
            }
            if let Some(v) = mods.stash_pricer {
                next.modules.stash_pricer = v;
            }
        }

        if let Some(ref upd) = self.updates {
            if let Some(v) = upd.auto_check {
                next.updates.auto_check = v;
            }
            if let Some(v) = upd.auto_install {
                next.updates.auto_install = v;
            }
            if let Some(ref repo) = upd.repo {
                let valid = crate::self_update::validate_repo_slug(repo).map_err(|_| {
                    "Репозиторий обновлений должен быть в формате «owner/repo» (только латиница, цифры, '-', '_', '.')."
                        .to_owned()
                })?;
                if valid != current.updates.repo.trim() {
                    next.updates.auto_install = false;
                }
                valid.clone_into(&mut next.updates.repo);
            }
        }

        if let Some(ref hk) = self.hotkeys {
            if let Some(ref w) = hk.wallet_scan {
                w.trim().clone_into(&mut next.hotkeys.wallet_scan);
            }
            if let Some(ref os) = hk.overlay_scan {
                os.trim().clone_into(&mut next.hotkeys.overlay_scan);
            }
            if let Some(ref oh) = hk.overlay_hide {
                oh.trim().clone_into(&mut next.hotkeys.overlay_hide);
            }
        }

        let specs = validate_hotkey_bindings(&next.hotkeys)?;
        specs[0]
            .canonical()
            .clone_into(&mut next.hotkeys.wallet_scan);
        specs[1]
            .canonical()
            .clone_into(&mut next.hotkeys.overlay_scan);
        specs[2]
            .canonical()
            .clone_into(&mut next.hotkeys.overlay_hide);

        Ok((next, specs))
    }
}

/// Parses all 3 hotkey slots and enforces pairwise uniqueness across slots.
///
/// # Errors
/// Returns a localized Russian error if any slot fails `HotkeySpec::parse` or collides with
/// another slot.
pub fn validate_hotkey_bindings(bindings: &HotkeyBindings) -> Result<[HotkeySpec; 3], String> {
    let wallet = HotkeySpec::parse(&bindings.wallet_scan)
        .map_err(|e| format!("{}: {e}", HotkeySlot::WalletScan.label_ru()))?;
    let overlay_scan = HotkeySpec::parse(&bindings.overlay_scan)
        .map_err(|e| format!("{}: {e}", HotkeySlot::OverlayScan.label_ru()))?;
    let overlay_hide = HotkeySpec::parse(&bindings.overlay_hide)
        .map_err(|e| format!("{}: {e}", HotkeySlot::OverlayHide.label_ru()))?;

    let specs = [wallet, overlay_scan, overlay_hide];
    for i in 0..HotkeySlot::ALL.len() {
        for j in (i + 1)..HotkeySlot::ALL.len() {
            if specs[i] == specs[j] {
                return Err(format!(
                    "Конфликт горячих клавиш: «{}» и «{}» используют одну и ту же комбинацию {}.",
                    HotkeySlot::ALL[i].label_ru(),
                    HotkeySlot::ALL[j].label_ru(),
                    specs[i].canonical()
                ));
            }
        }
    }
    Ok(specs)
}

fn pick_non_colliding_fallback(slot: HotkeySlot, taken: &[HotkeySpec]) -> HotkeySpec {
    const FALLBACKS: &[&str] = &[
        DEFAULT_HOTKEY,
        DEFAULT_OVERLAY_SCAN_HOTKEY,
        DEFAULT_OVERLAY_HIDE_HOTKEY,
        "F8",
        "F9",
        "F11",
        "Ctrl+Shift+F8",
        "Ctrl+Shift+F10",
    ];
    let preferred = HotkeySpec::default_for_slot(slot);
    if !taken.contains(&preferred) {
        return preferred;
    }
    for &cand in FALLBACKS {
        if let Ok(spec) = HotkeySpec::parse(cand)
            && !taken.contains(&spec)
        {
            return spec;
        }
    }
    preferred
}

fn sanitize_loaded_settings(
    mut settings: MultitoolSettings,
) -> (MultitoolSettings, [HotkeySpec; 3]) {
    let trimmed_league = settings.league.trim().to_owned();
    settings.league = trimmed_league;
    let lang = settings.language.trim().to_ascii_lowercase();
    settings.language = if lang == "en" {
        "en".to_owned()
    } else {
        "ru".to_owned()
    };
    if !settings.overlay.min_display_ex.is_finite() || settings.overlay.min_display_ex < 0.0 {
        settings.overlay.min_display_ex = 0.0;
    }
    let valid_repo = crate::self_update::validate_repo_slug(&settings.updates.repo)
        .ok()
        .map(str::to_owned);
    if let Some(repo) = valid_repo {
        settings.updates.repo = repo;
    } else {
        DEFAULT_UPDATE_REPO.clone_into(&mut settings.updates.repo);
    }
    if settings.version == 0 {
        settings.version = 1;
    }

    let raw_slots = [
        settings.hotkeys.wallet_scan.as_str(),
        settings.hotkeys.overlay_scan.as_str(),
        settings.hotkeys.overlay_hide.as_str(),
    ];
    let mut resolved: Vec<HotkeySpec> = Vec::with_capacity(3);
    for (idx, raw) in raw_slots.into_iter().enumerate() {
        let slot = HotkeySlot::ALL[idx];
        let spec = match HotkeySpec::parse(raw) {
            Ok(parsed) if !resolved.contains(&parsed) => parsed,
            _ => pick_non_colliding_fallback(slot, &resolved),
        };
        resolved.push(spec);
    }

    let [w, os, oh] = match <[HotkeySpec; 3]>::try_from(resolved) {
        Ok(arr) => arr,
        Err(_) => [
            HotkeySpec::default_for_slot(HotkeySlot::WalletScan),
            HotkeySpec::default_for_slot(HotkeySlot::OverlayScan),
            HotkeySpec::default_for_slot(HotkeySlot::OverlayHide),
        ],
    };
    w.canonical().clone_into(&mut settings.hotkeys.wallet_scan);
    os.canonical()
        .clone_into(&mut settings.hotkeys.overlay_scan);
    oh.canonical()
        .clone_into(&mut settings.hotkeys.overlay_hide);

    (settings, [w, os, oh])
}

/// Loads unified settings from SQLite `app_settings["multitool_settings"]`, transparently
/// migrating legacy `app_settings["screenshot_hotkey"]` if present.
#[must_use]
pub fn load_multitool_settings(store: &CatalogStore) -> (MultitoolSettings, [HotkeySpec; 3]) {
    let legacy_hotkey = store
        .get_app_setting(HOTKEY_SETTING_KEY)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<String>(&raw).ok());

    let loaded = store
        .get_app_setting(MULTITOOL_SETTINGS_KEY)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<MultitoolSettings>(&raw).ok());

    let settings = if let Some(mut existing) = loaded {
        if existing.hotkeys.wallet_scan.trim().is_empty()
            && let Some(legacy) = legacy_hotkey
        {
            existing.hotkeys.wallet_scan = legacy;
        }
        existing
    } else {
        let mut defaults = MultitoolSettings::default();
        if let Some(legacy) = legacy_hotkey
            && HotkeySpec::parse(&legacy).is_ok()
        {
            defaults.hotkeys.wallet_scan = legacy;
        }
        defaults
    };

    sanitize_loaded_settings(settings)
}

/// Persists `MultitoolSettings` under `app_settings["multitool_settings"]` and mirrors
/// `hotkeys.wallet_scan` under legacy `app_settings["screenshot_hotkey"]` atomically inside one
/// SQLite transaction.
///
/// # Errors
/// Returns an error if JSON serialization or SQLite persistence fails.
pub fn save_multitool_settings(
    store: &mut CatalogStore,
    settings: &MultitoolSettings,
) -> Result<(), AppError> {
    save_multitool_settings_with_league_reset(store, settings, false)
}

/// Atomically persists `MultitoolSettings` + legacy `screenshot_hotkey` mirror in one SQLite
/// transaction, optionally deleting `league_manual` when switching back to Auto league.
///
/// # Errors
/// Returns an error if JSON serialization or SQLite persistence fails.
pub fn save_multitool_settings_with_league_reset(
    store: &mut CatalogStore,
    settings: &MultitoolSettings,
    clear_league_manual: bool,
) -> Result<(), AppError> {
    let json = serde_json::to_string(settings)?;
    let legacy_json = serde_json::to_string(&settings.hotkeys.wallet_scan)?;
    if clear_league_manual {
        store.set_app_settings_batch(&[
            (MULTITOOL_SETTINGS_KEY, Some(json.as_str())),
            (HOTKEY_SETTING_KEY, Some(legacy_json.as_str())),
            ("league_manual", None),
        ])?;
    } else {
        store.set_app_settings_batch(&[
            (MULTITOOL_SETTINGS_KEY, Some(json.as_str())),
            (HOTKEY_SETTING_KEY, Some(legacy_json.as_str())),
        ])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn defaults_are_valid_and_conflict_free() {
        let def = MultitoolSettings::default();
        assert_eq!(def.version, 1);
        assert_eq!(def.league, "");
        assert_eq!(def.display_currency, DisplayCurrency::Auto);
        assert_eq!(def.language, "ru");
        assert_eq!(def.hotkeys.wallet_scan, "Ctrl+Shift+F9");
        assert_eq!(def.hotkeys.overlay_scan, "F7");
        assert_eq!(def.hotkeys.overlay_hide, "F10");
        assert!(def.overlay.show_unknown_badges);
        assert!(!def.overlay.show_legend);
        assert!(def.overlay.hide_on_focus_loss);
        assert!(!def.overlay.copy_overlay_screenshot);
        assert!((def.overlay.min_display_ex - 0.0).abs() < f64::EPSILON);
        assert_eq!(def.overlay.stack_modifier, StackModifier::Shift);
        assert!(def.modules.expedition);
        assert!(def.modules.ritual);
        assert!(def.modules.essence_vaal);
        assert!(def.modules.stash_pricer);
        assert!(def.updates.auto_check);
        assert!(!def.updates.auto_install);
        assert_eq!(def.updates.repo, DEFAULT_UPDATE_REPO);

        let specs = validate_hotkey_bindings(&def.hotkeys).unwrap();
        assert_eq!(specs[0].canonical(), "Ctrl+Shift+F9");
        assert_eq!(specs[1].canonical(), "F7");
        assert_eq!(specs[2].canonical(), "F10");
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn patch_validates_fields_and_rejects_duplicate_hotkeys() {
        let base = MultitoolSettings::default();

        // Reject invalid language
        let err = SettingsPatch {
            language: Some("de".to_owned()),
            ..Default::default()
        }
        .apply_to(&base)
        .unwrap_err();
        assert!(err.contains("ru"));

        // Reject negative / NaN min_display_ex
        for bad in [-1.0, f64::NAN, f64::INFINITY] {
            let err = SettingsPatch {
                overlay: Some(OverlaySettingsPatch {
                    min_display_ex: Some(bad),
                    ..Default::default()
                }),
                ..Default::default()
            }
            .apply_to(&base)
            .unwrap_err();
            assert!(err.contains("min_display_ex"));
        }

        // Reject duplicate hotkey across slots
        let err = SettingsPatch {
            hotkeys: Some(HotkeyBindingsPatch {
                wallet_scan: Some("f7".to_owned()),
                ..Default::default()
            }),
            ..Default::default()
        }
        .apply_to(&base)
        .unwrap_err();
        assert!(err.contains("Конфликт"));

        // Reject invalid repo slugs (extra slashes, traversal, query chars).
        for bad_repo in ["owner/repo/extra", "owner/..", "owner/repo?x=1", "./repo"] {
            let err = SettingsPatch {
                updates: Some(UpdateSettingsPatch {
                    repo: Some(bad_repo.to_owned()),
                    ..Default::default()
                }),
                ..Default::default()
            }
            .apply_to(&base)
            .unwrap_err();
            assert!(err.contains("owner/repo"), "unexpected error: {err}");

            let mut dirty = MultitoolSettings::default();
            dirty.updates.repo = bad_repo.to_owned();
            let (sanitized, _) = sanitize_loaded_settings(dirty);
            assert_eq!(sanitized.updates.repo, DEFAULT_UPDATE_REPO);
        }

        // Allow swapping two slots simultaneously in one patch
        let (swapped, specs) = SettingsPatch {
            hotkeys: Some(HotkeyBindingsPatch {
                overlay_scan: Some("f10".to_owned()),
                overlay_hide: Some("f7".to_owned()),
                ..Default::default()
            }),
            display_currency: Some(DisplayCurrency::Divine),
            ..Default::default()
        }
        .apply_to(&base)
        .unwrap();
        assert_eq!(swapped.display_currency, DisplayCurrency::Divine);
        assert_eq!(swapped.hotkeys.overlay_scan, "F10");
        assert_eq!(swapped.hotkeys.overlay_hide, "F7");
        assert_eq!(specs[1].canonical(), "F10");
        assert_eq!(specs[2].canonical(), "F7");

        // Patch copy_overlay_screenshot on and off, and verify serde default on legacy JSON.
        let (enabled, _) = SettingsPatch {
            overlay: Some(OverlaySettingsPatch {
                copy_overlay_screenshot: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        }
        .apply_to(&base)
        .unwrap();
        assert!(enabled.overlay.copy_overlay_screenshot);

        let (disabled, _) = SettingsPatch {
            overlay: Some(OverlaySettingsPatch {
                copy_overlay_screenshot: Some(false),
                ..Default::default()
            }),
            ..Default::default()
        }
        .apply_to(&enabled)
        .unwrap();
        assert!(!disabled.overlay.copy_overlay_screenshot);

        let legacy: OverlaySettings = serde_json::from_str("{}").unwrap();
        assert!(!legacy.show_legend);
        assert!(!legacy.copy_overlay_screenshot);
        assert_eq!(legacy.stack_modifier, StackModifier::Shift);
        assert!(legacy.runeshape_gem_trade2_pricing);

        let legacy_mods: ModuleSettings = serde_json::from_str("{}").unwrap();
        assert!(legacy_mods.stash_pricer);

        for (variant, expected) in [
            (StackModifier::Shift, "\"shift\""),
            (StackModifier::Ctrl, "\"ctrl\""),
            (StackModifier::Alt, "\"alt\""),
        ] {
            assert_eq!(serde_json::to_string(&variant).unwrap(), expected);
            assert_eq!(
                serde_json::from_str::<StackModifier>(expected).unwrap(),
                variant
            );
        }

        let (patched_stash, _) = SettingsPatch {
            overlay: Some(OverlaySettingsPatch {
                stack_modifier: Some(StackModifier::Alt),
                ..Default::default()
            }),
            modules: Some(ModuleSettingsPatch {
                stash_pricer: Some(false),
                ..Default::default()
            }),
            ..Default::default()
        }
        .apply_to(&base)
        .unwrap();
        assert_eq!(patched_stash.overlay.stack_modifier, StackModifier::Alt);
        assert!(!patched_stash.modules.stash_pricer);

        for (variant, expected) in [
            (DisplayCurrency::Auto, "\"Auto\""),
            (DisplayCurrency::Exalted, "\"Exalted\""),
            (DisplayCurrency::Chaos, "\"Chaos\""),
            (DisplayCurrency::Divine, "\"Divine\""),
        ] {
            assert_eq!(serde_json::to_string(&variant).unwrap(), expected);
            assert_eq!(
                serde_json::from_str::<DisplayCurrency>(expected).unwrap(),
                variant
            );
        }
    }

    #[test]
    fn loads_legacy_screenshot_hotkey_and_avoids_default_collision() {
        let dir = std::env::temp_dir().join(format!(
            "poe2_settings_legacy_{}",
            crate::portable::generate_session_token().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut store = CatalogStore::open(&dir).unwrap();
        // Legacy user previously bound screenshot_hotkey to F7 (which matches overlay_scan default).
        store.set_app_setting(HOTKEY_SETTING_KEY, "\"F7\"").unwrap();

        let (loaded, specs) = load_multitool_settings(&store);
        assert_eq!(loaded.hotkeys.wallet_scan, "F7");
        assert_ne!(loaded.hotkeys.overlay_scan, "F7");
        assert_ne!(specs[0], specs[1]);
        assert_ne!(specs[0], specs[2]);
        assert_ne!(specs[1], specs[2]);

        // Switching updates.repo MUST always force auto_install = false (even if auto_install was
        // previously true and omitted or explicitly true in the same patch).
        let mut with_auto_install = MultitoolSettings::default();
        with_auto_install.updates.auto_install = true;
        let (switched_omit, _) = SettingsPatch {
            updates: Some(UpdateSettingsPatch {
                repo: Some("other/repo".to_owned()),
                ..Default::default()
            }),
            ..Default::default()
        }
        .apply_to(&with_auto_install)
        .unwrap();
        assert_eq!(switched_omit.updates.repo, "other/repo");
        assert!(!switched_omit.updates.auto_install);

        let (switched_true, _) = SettingsPatch {
            updates: Some(UpdateSettingsPatch {
                repo: Some("  other/repo  ".to_owned()),
                auto_install: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        }
        .apply_to(&with_auto_install)
        .unwrap();
        assert_eq!(switched_true.updates.repo, "other/repo");
        assert!(!switched_true.updates.auto_install);

        // Sending the unchanged repo slug preserves auto_install = true.
        let (same_repo, _) = SettingsPatch {
            updates: Some(UpdateSettingsPatch {
                repo: Some(format!(" {DEFAULT_UPDATE_REPO} ")),
                auto_install: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        }
        .apply_to(&with_auto_install)
        .unwrap();
        assert_eq!(same_repo.updates.repo, DEFAULT_UPDATE_REPO);
        assert!(same_repo.updates.auto_install);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
