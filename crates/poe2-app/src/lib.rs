pub mod catalog_bridge;
pub mod disk_cache;
pub mod error;
pub mod hotkey;
pub mod portable;
pub mod server;
pub mod simulator;
pub mod tray;
pub mod win_hooks;

pub use error::AppError;
pub use hotkey::{HotkeySettingsResponse, HotkeySpec};
pub use portable::{
    InstanceLock, constant_time_eq, detect_steam_poe2_dir, generate_session_token,
    resolve_data_dir, validate_asset_filename,
};
pub use server::{
    AppState, RunningServer, StatusResponse, build_router, start_server, start_server_with_tray,
};
