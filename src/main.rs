#![forbid(unsafe_code)]

use std::fmt;
use std::io::{self, IsTerminal, Write};
use std::net::{SocketAddr, TcpListener};
use std::process::ExitCode;
use std::sync::Arc;

use anyhow::Context;
use clap::Parser;
use tracing_subscriber::EnvFilter;

use lanpipe::cli::Cli;
use lanpipe::net::diag::{check_wsl2_warning_stderr, spawn_no_connection_watchdog};
use lanpipe::net::qr::{StartupBannerInfo, build_join_url, print_startup_banner_stderr};
use lanpipe::server::{
    await_server_and_cleanup, bind_tcp_listener, build_router, spawn_workspace_server,
};
use lanpipe::state::AppState;

fn main() -> ExitCode {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) => {
            let code = u8::try_from(err.exit_code()).unwrap_or(1);
            write_stderr_raw(&err);
            return ExitCode::from(code);
        }
    };

    let stdin_is_terminal = io::stdin().is_terminal();
    let config = match cli.resolve_config(stdin_is_terminal) {
        Ok(cfg) => cfg,
        Err(err) => {
            eprint_error(err);
            return ExitCode::from(2);
        }
    };

    init_tracing(config.verbose);

    if config.tls {
        eprint_error(
            "--tls / --tls-cert / --tls-key is not yet implemented in Milestone M0 (scheduled for Milestone M4)",
        );
        return ExitCode::from(1);
    }

    // Perform synchronous OS interface discovery and TCP bind before entering Tokio worker threads.
    let state = match AppState::new(config) {
        Ok(state) => state,
        Err(err) => {
            eprint_error(format_args!(
                "failed to initialize session security state: {err}"
            ));
            return ExitCode::from(1);
        }
    };

    let (listener, local_addr) = match bind_tcp_listener(state.config.bind_ip, state.config.port) {
        Ok(bound) => bound,
        Err(err) => {
            eprint_error(format_args!(
                "failed to bind workspace listener on {}:{}: {err}",
                state.config.bind_ip, state.config.port
            ));
            return ExitCode::from(1);
        }
    };

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprint_error(format_args!("failed to initialize async runtime: {err}"));
            return ExitCode::from(1);
        }
    };

    match runtime.block_on(run_session(state, listener, local_addr)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprint_error(format_args!("{err:#}"));
            ExitCode::from(1)
        }
    }
}

fn eprint_error(msg: impl fmt::Display) {
    let stderr = io::stderr();
    let mut handle = stderr.lock();
    let _ = writeln!(handle, "error: {msg}");
    let _ = handle.flush();
}

fn write_stderr_raw(msg: impl fmt::Display) {
    let stderr = io::stderr();
    let mut handle = stderr.lock();
    let _ = write!(handle, "{msg}");
    let _ = handle.flush();
}

fn init_tracing(verbose: bool) {
    let default_filter = if verbose {
        "lanpipe=debug,tower_http=debug"
    } else {
        "warn"
    };
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_filter));

    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(io::stderr)
        .with_target(false)
        .try_init();
}

async fn run_session(
    state: Arc<AppState>,
    listener: TcpListener,
    local_addr: SocketAddr,
) -> anyhow::Result<()> {
    if let Some(ref pipe_hub) = state.pipe {
        lanpipe::pipe::spawn_stdin_reader(Arc::clone(pipe_hub), state.lifecycle.clone());
    }

    let router = build_router(state.clone());
    let (_, server_task) = spawn_workspace_server(listener, router, state.clone())
        .context("failed to start workspace server")?;

    let active_ip = state.network.active_ip();
    let active_iface_name = state.network.active_candidate().map(|c| c.name.as_str());
    let join_url = build_join_url(
        state.config.tls,
        active_ip,
        local_addr.port(),
        state.auth.join_token(),
    );

    let banner = StartupBannerInfo::from_session(
        &state.config,
        active_ip,
        active_iface_name,
        local_addr.port(),
        &join_url,
        state.network.candidates().len(),
    );
    print_startup_banner_stderr(&banner).context("failed to write startup banner to stderr")?;

    check_wsl2_warning_stderr(state.network.candidates(), state.config.quiet).await;
    spawn_no_connection_watchdog(
        state.auth.clone(),
        state.lifecycle.clone(),
        state.config.quiet,
    );

    state
        .lifecycle
        .spawn_watchdogs(state.config.ttl, state.config.idle);
    state.lifecycle.spawn_signal_handler();

    await_server_and_cleanup(server_task, &state)
        .await
        .context("workspace server exited abnormally")?;

    if let Some(err) = state.recv.as_ref().and_then(|r| r.take_fatal_error()) {
        return Err(anyhow::anyhow!("receive stream failed: {err}"));
    }

    if !state.config.quiet {
        let reason = state
            .lifecycle
            .shutdown_reason()
            .map(|r| r.as_str())
            .unwrap_or("completed");
        write_stderr_raw(format_args!("lanpipe stopped ({reason}).\n"));
    }

    Ok(())
}
