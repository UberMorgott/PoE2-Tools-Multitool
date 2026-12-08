use std::env;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use poe2_app::{InstanceLock, resolve_data_dir, start_server, tray, win_hooks};

struct CliArgs {
    data_dir: Option<PathBuf>,
    game_dir: Option<PathBuf>,
    no_tray: bool,
    no_browser: bool,
    print_url: bool,
}

fn parse_cli_args() -> Result<CliArgs, String> {
    let mut args = env::args().skip(1);
    let mut out = CliArgs {
        data_dir: None,
        game_dir: None,
        no_tray: false,
        no_browser: false,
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
            "--print-url" => out.print_url = true,
            "--help" | "-h" => {
                println!(
                    "poe2-app [--data-dir <path>] [--game-dir <path>] [--no-tray] [--no-browser] [--print-url]"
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

    let running = match rt.block_on(start_server(data_dir, cli.game_dir)) {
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
