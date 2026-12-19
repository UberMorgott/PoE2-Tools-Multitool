#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::env;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use poe2_app::{
    AppError, InstanceLock, resolve_data_dir, self_update, start_server_with_tray, tray, win_hooks,
};

#[cfg(windows)]
#[allow(unsafe_code)]
fn enable_per_monitor_dpi_v2() {
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
    };
    // SAFETY: Process-wide DPI awareness setup called once before creating any Win32 window.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

#[cfg(not(windows))]
fn enable_per_monitor_dpi_v2() {}

#[allow(clippy::struct_excessive_bools)]
struct CliArgs {
    data_dir: Option<PathBuf>,
    game_dir: Option<PathBuf>,
    no_tray: bool,
    no_browser: bool,
    no_auto_dump: bool,
    no_auto_sync: bool,
    print_url: bool,
    after_update: bool,
    after_update_pid: Option<u32>,
    after_update_backup: Option<String>,
    after_update_sha256: Option<String>,
}

fn parse_cli_args() -> Result<CliArgs, String> {
    let mut args = env::args().skip(1);
    let mut out = CliArgs {
        data_dir: None,
        game_dir: None,
        no_tray: false,
        no_browser: false,
        no_auto_dump: false,
        no_auto_sync: false,
        print_url: false,
        after_update: false,
        after_update_pid: None,
        after_update_backup: None,
        after_update_sha256: None,
    };
    while let Some(arg) = args.next() {
        if let Some(pid_raw) = arg.strip_prefix(self_update::AFTER_UPDATE_PREFIX) {
            let pid = pid_raw
                .parse::<u32>()
                .map_err(|_| format!("invalid parent pid in {arg}"))?;
            out.after_update = true;
            out.after_update_pid = Some(pid);
            continue;
        }
        if let Some(backup_raw) = arg.strip_prefix(self_update::AFTER_UPDATE_BACKUP_PREFIX) {
            let valid = self_update::validate_backup_filename(backup_raw)
                .map_err(|e| format!("invalid backup filename in {arg}: {e}"))?;
            out.after_update = true;
            out.after_update_backup = Some(valid.to_owned());
            continue;
        }
        if let Some(sha_raw) = arg.strip_prefix(self_update::AFTER_UPDATE_SHA256_PREFIX) {
            let valid = self_update::validate_sha256_hex(sha_raw)
                .map_err(|e| format!("invalid sha256 in {arg}: {e}"))?;
            out.after_update = true;
            out.after_update_sha256 = Some(valid.to_ascii_lowercase());
            continue;
        }
        match arg.as_str() {
            "--data-dir" => {
                let val = args
                    .next()
                    .ok_or_else(|| "--data-dir requires a path argument".to_owned())?;
                out.data_dir = Some(PathBuf::from(val));
            }
            "--game-dir" => {
                let val = args
                    .next()
                    .ok_or_else(|| "--game-dir requires a path argument".to_owned())?;
                out.game_dir = Some(PathBuf::from(val));
            }
            "--no-tray" => out.no_tray = true,
            "--no-browser" => out.no_browser = true,
            "--no-auto-dump" => out.no_auto_dump = true,
            "--no-auto-sync" => out.no_auto_sync = true,
            "--print-url" => out.print_url = true,
            "--after-update" => out.after_update = true,
            "--help" | "-h" => {
                println!(
                    "poe2-app [--data-dir <path>] [--game-dir <path>] [--no-tray] [--no-browser] [--no-auto-dump] [--no-auto-sync] [--print-url] [--after-update[=<pid>]] [--after-update-backup=<filename>] [--after-update-sha256=<sha256>]"
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(out)
}

fn acquire_instance_lock_with_update_wait(
    data_dir: &std::path::Path,
    after_update: bool,
) -> Result<InstanceLock, AppError> {
    let max_attempts = if after_update { 50 } else { 1 };
    for attempt in 0..max_attempts {
        match InstanceLock::acquire(data_dir) {
            Ok(lock) => return Ok(lock),
            Err(AppError::AlreadyRunning(_)) if attempt + 1 < max_attempts => {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Err(err) => return Err(err),
        }
    }
    InstanceLock::acquire(data_dir)
}

fn spawn_background_sync_and_updates(
    rt: &tokio::runtime::Runtime,
    state: &Arc<poe2_app::AppState>,
) {
    state.overlay_runtime.enable_auto_refresh();
    let state_for_sync = Arc::clone(state);
    let mut sync_shutdown_rx = state.shutdown_tx.subscribe();
    rt.spawn(async move {
        let mut first_tick = true;
        let mut tick: u64 = 0;
        loop {
            let overlay_league = state_for_sync.current_settings().league;
            state_for_sync.trigger_overlay_market_refresh(overlay_league, !first_tick, true);
            if tick.is_multiple_of(3) {
                if let Some(league) = state_for_sync.market_needs_startup_sync() {
                    let _ = state_for_sync.sync_market_prices(&league, true).await;
                }
                let _ = state_for_sync.sync_community_weights(false).await;
            }
            first_tick = false;
            tick = tick.wrapping_add(1);
            tokio::select! {
                () = tokio::time::sleep(std::time::Duration::from_secs(10 * 60)) => {}
                changed = sync_shutdown_rx.changed() => {
                    if changed.is_err() || *sync_shutdown_rx.borrow() {
                        break;
                    }
                }
            }
        }
    });

    // Background rate-limit-free GitHub Releases update check (+ optional auto-install).
    if state.current_settings().updates.auto_check {
        let state_for_update = Arc::clone(state);
        rt.spawn(async move {
            let status = state_for_update.check_for_updates().await;
            if status.update_available && state_for_update.current_settings().updates.auto_install {
                let _ = state_for_update.install_latest_update(true).await;
            }
        });
    }
}

const PARENT_EXIT_WAIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
const SERVER_SHUTDOWN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);
const RUNTIME_SHUTDOWN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1);

fn attempt_post_update_rollback(
    after_update: bool,
    backup_filename: Option<&str>,
    expected_sha256: Option<&str>,
) {
    if after_update
        && let Ok(current_exe) = env::current_exe()
        && let Err(rb_err) = self_update::rollback_after_failed_update_with_backup(
            &current_exe,
            backup_filename,
            expected_sha256,
        )
    {
        eprintln!("failed to roll back update: {rb_err}");
    }
}

fn shutdown_server_with_timeout(
    rt: tokio::runtime::Runtime,
    running: poe2_app::RunningServer,
    timeout: std::time::Duration,
) {
    running.state.request_shutdown();
    let mut join_handle = running.join_handle;
    if rt
        .block_on(async { tokio::time::timeout(timeout, &mut join_handle).await })
        .is_err()
    {
        join_handle.abort();
        eprintln!(
            "[shutdown] HTTP server did not drain within {}s; forcing exit",
            timeout.as_secs()
        );
    }
    drop(running.state);
    rt.shutdown_timeout(RUNTIME_SHUTDOWN_TIMEOUT);
}

fn shutdown_server_bounded(rt: tokio::runtime::Runtime, running: poe2_app::RunningServer) {
    shutdown_server_with_timeout(rt, running, SERVER_SHUTDOWN_TIMEOUT);
}

fn main() -> ExitCode {
    enable_per_monitor_dpi_v2();

    let cli = match parse_cli_args() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };

    // Wait for the previous process to finish exiting BEFORE acquiring InstanceLock.
    if let Some(parent_pid) = cli.after_update_pid
        && !win_hooks::wait_for_pid_exit(parent_pid, PARENT_EXIT_WAIT_TIMEOUT)
    {
        eprintln!(
            "[self-update] previous process (PID {parent_pid}) did not exit within {}s; continuing to InstanceLock retry",
            PARENT_EXIT_WAIT_TIMEOUT.as_secs()
        );
    }

    let data_dir = match resolve_data_dir(cli.data_dir.as_deref()) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("failed to resolve portable data directory: {e}");
            return ExitCode::FAILURE;
        }
    };

    // Acquire OS kernel single-instance lock BEFORE opening SQLite or binding the port.
    let _lock = match acquire_instance_lock_with_update_wait(&data_dir, cli.after_update) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("failed to start tokio runtime: {e}");
            attempt_post_update_rollback(
                cli.after_update,
                cli.after_update_backup.as_deref(),
                cli.after_update_sha256.as_deref(),
            );
            return ExitCode::FAILURE;
        }
    };

    let running = match rt.block_on(start_server_with_tray(data_dir, cli.game_dir, !cli.no_tray)) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("failed to start local server: {e}");
            attempt_post_update_rollback(
                cli.after_update,
                cli.after_update_backup.as_deref(),
                cli.after_update_sha256.as_deref(),
            );
            return ExitCode::FAILURE;
        }
    };

    // Clean up previous `.<exe>.old*` / `.<exe>.failed*` / `.<exe>.new` self-update artifacts
    // ONLY AFTER the new binary has confirmed server & SQLite readiness.
    if let Ok(current_exe) = env::current_exe() {
        let _ = self_update::cleanup_old_binaries(&current_exe);
    }

    let launch_url = running.launch_url();
    if cli.print_url {
        println!("READY {launch_url}");
        let _ = std::io::stdout().flush();
    }
    if !cli.no_browser {
        win_hooks::open_url_in_browser(&launch_url);
    }

    // Automatically create or refresh the local Steam dump (and Wand/Currency PNG icons + game
    // fonts + UI frame textures) in the background on first launch or whenever PoE 2 updates.
    if !cli.no_auto_dump {
        let state_for_dump = Arc::clone(&running.state);
        rt.spawn_blocking(move || {
            let _ = state_for_dump.run_startup_auto_dump();
        });
    }

    // Automatically synchronize live poe.ninja / poe2scout rates (30m TTL), overlay live price
    // book + CDN Ritual icons (<data_dir>/cache/), community mod spawn weights (24h TTL), and
    // GitHub Releases update checks on startup and periodically while running.
    if !cli.no_auto_sync {
        spawn_background_sync_and_updates(&rt, &running.state);
    }

    // Wire Ctrl+C to graceful shutdown.
    let state_for_sig = Arc::clone(&running.state);
    rt.spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            state_for_sig.request_shutdown();
        }
    });

    if cli.no_tray {
        let mut shutdown_rx = running.state.shutdown_tx.subscribe();
        rt.block_on(async {
            while !*shutdown_rx.borrow() {
                if shutdown_rx.changed().await.is_err() {
                    break;
                }
            }
        });
    } else {
        tray::run_tray_and_hooks(&running.state, &launch_url);
    }

    shutdown_server_bounded(rt, running);
    ExitCode::SUCCESS
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::time::Duration;

    use super::{shutdown_server_bounded, shutdown_server_with_timeout};

    fn temp_data_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "poe2_main_shutdown_{tag}_{}",
            poe2_app::portable::generate_session_token().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn shutdown_server_bounded_runs_timeout_inside_tokio_reactor() {
        let dir = temp_data_dir("normal");
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let running = rt
            .block_on(poe2_app::start_server(dir.clone(), None))
            .expect("start server");

        // Must not panic with "there is no reactor running" when invoked outside Tokio context.
        shutdown_server_bounded(rt, running);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shutdown_server_with_timeout_aborts_hung_server_without_panicking() {
        let dir = temp_data_dir("timeout");
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut running = rt
            .block_on(poe2_app::start_server(dir.clone(), None))
            .expect("start server");
        let real_handle = std::mem::replace(
            &mut running.join_handle,
            rt.spawn(async {
                std::future::pending::<()>().await;
                Ok(())
            }),
        );
        real_handle.abort();

        shutdown_server_with_timeout(rt, running, Duration::from_millis(40));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
