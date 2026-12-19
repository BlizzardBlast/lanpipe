#![forbid(unsafe_code)]

use std::fmt;
use std::io::{self, IsTerminal, Write};
use std::net::{IpAddr, SocketAddr, TcpListener};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use clap::Parser;
use tracing_subscriber::EnvFilter;

use lanpipe::cli::Cli;
use lanpipe::net::diag::{check_wsl2_warning_stderr, spawn_no_connection_watchdog};
use lanpipe::net::interfaces::format_host_ip;
use lanpipe::net::mdns::MdnsAnnouncer;
use lanpipe::net::qr::{StartupBannerInfo, build_join_url, print_startup_banner_stderr};
use lanpipe::net::tty::{can_read_interactive_keys, spawn_plain_nic_switcher};
use lanpipe::proxy::{
    PROXY_HEALTH_POLL_INTERVAL, spawn_proxy_health_poller, spawn_proxy_listeners,
};
use lanpipe::server::tls::build_tls_config;
use lanpipe::server::{
    await_server_and_cleanup, bind_tcp_listener, build_router, spawn_workspace_server_with_tls,
};
use lanpipe::state::AppState;
use lanpipe::tui::spawn_tui_dashboard;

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

    let tui_active = config.tui && can_read_interactive_keys();
    init_tracing(config.verbose, tui_active);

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

    match runtime.block_on(run_session(state, listener, local_addr, tui_active)) {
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

fn init_tracing(verbose: bool, suppress_stderr: bool) {
    if suppress_stderr {
        return;
    }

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

struct MdnsGuard(Option<MdnsAnnouncer>);

impl MdnsGuard {
    async fn shutdown_async(&mut self) {
        if let Some(announcer) = self.0.take() {
            let _ = tokio::task::spawn_blocking(move || announcer.shutdown()).await;
        }
    }

    fn shutdown(&mut self) {
        if let Some(announcer) = self.0.take() {
            announcer.shutdown();
        }
    }
}

impl Drop for MdnsGuard {
    fn drop(&mut self) {
        self.shutdown();
    }
}

async fn run_session(
    state: Arc<AppState>,
    listener: TcpListener,
    local_addr: SocketAddr,
    tui_active: bool,
) -> anyhow::Result<()> {
    let active_ip = state.network.active_ip();
    let active_iface_name = state.network.active_candidate().map(|c| c.name.as_str());

    let mut mdns_guard = MdnsGuard(if state.config.mdns {
        match MdnsAnnouncer::start(
            state.session_id,
            state.config.tls,
            active_ip,
            local_addr.port(),
        ) {
            Ok(announcer) => {
                state.set_mdns_host(Some(announcer.hostname().to_owned()));
                Some(announcer)
            }
            Err(err) => {
                if !state.config.quiet {
                    write_stderr_raw(format_args!("warning: mDNS disabled ({err})\n"));
                }
                None
            }
        }
    } else {
        None
    });

    let mut candidate_ips: Vec<IpAddr> = state
        .network
        .candidates()
        .iter()
        .map(|c| IpAddr::V4(c.ip))
        .collect();
    if !candidate_ips.contains(&active_ip) {
        candidate_ips.push(active_ip);
    }

    let mdns_host_owned = mdns_guard.0.as_ref().map(|a| a.hostname().to_owned());
    let tls_config = build_tls_config(&state.config, &candidate_ips, mdns_host_owned.as_deref())
        .await
        .context("failed to configure TLS")?;

    if let Some(ref pipe_hub) = state.pipe {
        lanpipe::pipe::spawn_stdin_reader(Arc::clone(pipe_hub), state.lifecycle.clone());
    }

    // Bind and populate all proxy listeners before starting the workspace server so the
    // very first `/api/session` response always sees the complete proxy manifest (`CR-P1-002`).
    let proxy_tasks = if state.config.proxies.is_empty() {
        Vec::new()
    } else {
        let tasks = spawn_proxy_listeners(state.clone(), tls_config.clone())
            .await
            .context("failed to start reverse proxy listeners")?;
        spawn_proxy_health_poller(state.clone(), PROXY_HEALTH_POLL_INTERVAL);
        tasks
    };

    let router = build_router(state.clone());
    let (_, server_task) =
        spawn_workspace_server_with_tls(listener, router, state.clone(), tls_config)
            .context("failed to start workspace server")?;

    let join_url = build_join_url(
        state.config.tls,
        active_ip,
        local_addr.port(),
        state.auth.join_token(),
    );

    let mut tui_task = None;
    if tui_active {
        match spawn_tui_dashboard(state.clone(), local_addr.port(), mdns_host_owned.clone()) {
            Ok(handle) => {
                tui_task = Some(handle);
            }
            Err(err) => {
                write_stderr_raw(format_args!(
                    "warning: failed to start --tui dashboard ({err}); falling back to standard output\n"
                ));
            }
        }
    } else if state.config.tui && !state.config.quiet {
        write_stderr_raw(
            "warning: --tui requires an interactive terminal; falling back to standard output\n",
        );
    }

    if tui_task.is_none() {
        let banner = StartupBannerInfo::from_session(
            &state.config,
            active_ip,
            active_iface_name,
            local_addr.port(),
            &join_url,
            state.network.candidates().len(),
        )
        .with_mdns_host(mdns_host_owned.as_deref())
        .with_interactive_tab_switch(can_read_interactive_keys());
        print_startup_banner_stderr(&banner).context("failed to write startup banner to stderr")?;

        if !state.config.quiet {
            let scheme = if state.config.tls { "https" } else { "http" };
            let host = format_host_ip(active_ip);
            let summaries: Vec<(String, u16, String, u16)> = state
                .proxies
                .read()
                .iter()
                .map(|p| {
                    (
                        p.name.clone(),
                        p.lan_port,
                        p.upstream_host.clone(),
                        p.upstream_port,
                    )
                })
                .collect();
            for (name, lan_port, up_host, up_port) in summaries {
                write_stderr_raw(format_args!(
                    "Preview [{name}]: {scheme}://{host}:{lan_port}/ -> {up_host}:{up_port}\n"
                ));
            }
        }

        check_wsl2_warning_stderr(state.network.candidates(), state.config.quiet).await;
        spawn_no_connection_watchdog(
            state.auth.clone(),
            state.lifecycle.clone(),
            state.config.quiet,
        );
        spawn_plain_nic_switcher(state.clone(), local_addr.port(), mdns_host_owned);
    }

    state
        .lifecycle
        .spawn_watchdogs(state.config.ttl, state.config.idle);
    state.lifecycle.spawn_signal_handler();

    let server_res = await_server_and_cleanup(server_task, &state)
        .await
        .context("workspace server exited abnormally");

    if !proxy_tasks.is_empty() {
        let _ = tokio::time::timeout(
            Duration::from_secs(2),
            futures_util::future::join_all(proxy_tasks),
        )
        .await;
    }

    mdns_guard.shutdown_async().await;

    if let Some(handle) = tui_task {
        let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
    }

    server_res?;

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
