#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::env;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use poe2_app::{InstanceLock, resolve_data_dir, start_server_with_tray, tray, win_hooks};

#[allow(clippy::struct_excessive_bools)]
struct CliArgs {
    data_dir: Option<PathBuf>,
    game_dir: Option<PathBuf>,
    no_tray: bool,
    no_browser: bool,
    no_auto_dump: bool,
    no_auto_sync: bool,
    print_url: bool,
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
    };
    while let Some(arg) = args.next() {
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
            "--help" | "-h" => {
                println!(
                    "poe2-app [--data-dir <path>] [--game-dir <path>] [--no-tray] [--no-browser] [--no-auto-dump] [--no-auto-sync] [--print-url]"
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(out)
}

fn main() -> ExitCode {
    let cli = match parse_cli_args() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };

    let data_dir = match resolve_data_dir(cli.data_dir.as_deref()) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("failed to resolve portable data directory: {e}");
            return ExitCode::FAILURE;
        }
    };

    // Acquire OS kernel single-instance lock BEFORE opening SQLite or binding the port.
    let _lock = match InstanceLock::acquire(&data_dir) {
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
            return ExitCode::FAILURE;
        }
    };

    let running = match rt.block_on(start_server_with_tray(data_dir, cli.game_dir, !cli.no_tray)) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("failed to start local server: {e}");
            return ExitCode::FAILURE;
        }
    };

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

    // Automatically synchronize live poe.ninja / poe2scout rates (30m TTL) and community mod
    // spawn weights (24h TTL, Craft of Exile + PoE2DB) on startup and periodically while running.
    if !cli.no_auto_sync {
        let state_for_sync = Arc::clone(&running.state);
        let mut sync_shutdown_rx = running.state.shutdown_tx.subscribe();
        rt.spawn(async move {
            loop {
                if let Some(league) = state_for_sync.market_needs_startup_sync() {
                    let _ = state_for_sync.sync_market_prices(&league, true).await;
                }
                let _ = state_for_sync.sync_community_weights(false).await;
                tokio::select! {
                    () = tokio::time::sleep(std::time::Duration::from_secs(30 * 60)) => {}
                    changed = sync_shutdown_rx.changed() => {
                        if changed.is_err() || *sync_shutdown_rx.borrow() {
                            break;
                        }
                    }
                }
            }
        });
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

    running.state.request_shutdown();
    let _ = rt.block_on(running.join_handle);
    ExitCode::SUCCESS
}
