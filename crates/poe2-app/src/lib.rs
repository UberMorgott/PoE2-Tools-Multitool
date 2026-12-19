pub mod catalog_bridge;
pub mod disk_cache;
pub mod error;
pub mod hotkey;
pub mod ocr_install;
pub mod overlay;
pub mod overlay_modules;
pub mod overlay_runtime;
pub mod portable;
#[forbid(unsafe_code)]
pub mod self_update;
pub mod server;
pub mod settings;
pub mod simulator;
pub mod tray;
pub mod win_hooks;

pub use error::AppError;
pub use hotkey::{HotkeySettingsResponse, HotkeySlot, HotkeySpec};
pub use overlay::OverlayWindow;
pub use overlay_runtime::{OverlayRuntime, OverlayScanResult};
pub use portable::{
    InstanceLock, constant_time_eq, detect_steam_poe2_dir, generate_session_token,
    resolve_data_dir, validate_asset_filename,
};
pub use self_update::UpdateStatus;
pub use server::{
    AppState, OverlayActionDto, RunningServer, StatusResponse, build_router, start_server,
    start_server_with_tray,
};
pub use settings::{
    HotkeyBindings, HotkeySlotStatus, HotkeyStatusMap, ModuleSettings, MultitoolSettings,
    OverlaySettings, SettingsPatch, SettingsResponse, StackModifier, UpdateSettings,
};
