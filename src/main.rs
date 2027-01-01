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
use tracing_subscriber::fmt::MakeWriter;

use lanpipe::cli::Cli;
use lanpipe::lifecycle::ShutdownReason;
use lanpipe::net::diag::{WSL2_NAT_WARNING, detect_wsl2_nat, spawn_no_connection_watchdog};
use lanpipe::net::mdns::MdnsAnnouncer;
use lanpipe::net::qr::{StartupBannerInfo, build_join_url, print_startup_banner_stderr};
use lanpipe::net::tty::{
    can_read_interactive_keys, ensure_terminal_restored, format_proxy_summary_lines,
    is_raw_mode_active, spawn_plain_nic_switcher,
};
use lanpipe::proxy::{
    PROXY_HEALTH_POLL_INTERVAL, spawn_proxy_health_poller, spawn_proxy_listeners,
};
use lanpipe::server::tls::build_tls_config;
use lanpipe::server::{bind_tcp_listener, build_router, spawn_workspace_server_with_tls};
use lanpipe::state::AppState;
use lanpipe::tui::{is_tui_active, spawn_tui_dashboard};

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
    let interactive_tty = can_read_interactive_keys();
    let config = match cli.resolve_config(stdin_is_terminal) {
        Ok(cfg) => cfg,
        Err(err) => {
            eprint_error(err);
            return ExitCode::from(2);
        }
    };

    // Gate stderr tracing dynamically on `!is_tui_active()` so fallback from `--tui` keeps logs.
    init_tracing(config.verbose);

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
            cleanup_staging_sync(&state);
            let bind_addr = SocketAddr::new(state.config.bind_ip, state.config.port);
            eprint_error(format_args!(
                "failed to bind workspace listener on {bind_addr}: {err}"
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
            cleanup_staging_sync(&state);
            eprint_error(format_args!("failed to initialize async runtime: {err}"));
            return ExitCode::from(1);
        }
    };

    let shutdown_timed_out = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let result = runtime.block_on(run_session(
        state,
        listener,
        local_addr,
        interactive_tty,
        Arc::clone(&shutdown_timed_out),
    ));
    ensure_terminal_restored();
    if shutdown_timed_out.load(std::sync::atomic::Ordering::Acquire) {
        runtime.shutdown_background();
    } else {
        runtime.shutdown_timeout(Duration::from_secs(1));
    }

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprint_error(format_args!("{err:#}"));
            ExitCode::from(1)
        }
    }
}

fn cleanup_staging_sync(state: &AppState) {
    if let Some(ref uploads) = state.uploads {
        let staging = uploads.staging_dir();
        if staging.exists()
            && let Err(err) = std::fs::remove_dir_all(staging)
        {
            tracing::warn!(
                path = %staging.display(),
                error = %err,
                "failed to remove staging directory during startup abort"
            );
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

struct SafeStderrMakeWriter;

enum SafeStderrWriter {
    Suppressed,
    Plain(io::Stderr),
    RawCrlf,
}

impl<'a> MakeWriter<'a> for SafeStderrMakeWriter {
    type Writer = SafeStderrWriter;

    fn make_writer(&'a self) -> Self::Writer {
        if is_tui_active() {
            SafeStderrWriter::Suppressed
        } else if is_raw_mode_active() {
            SafeStderrWriter::RawCrlf
        } else {
            SafeStderrWriter::Plain(io::stderr())
        }
    }
}

impl Write for SafeStderrWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Suppressed => Ok(buf.len()),
            Self::Plain(stderr) => stderr.write(buf),
            Self::RawCrlf => {
                let stderr = io::stderr();
                let mut handle = stderr.lock();
                for chunk in buf.split_inclusive(|&b| b == b'\n') {
                    if let Some(line) = chunk.strip_suffix(b"\n") {
                        handle.write_all(line)?;
                        if !line.ends_with(b"\r") {
                            handle.write_all(b"\r\n")?;
                        } else {
                            handle.write_all(b"\n")?;
                        }
                    } else {
                        handle.write_all(chunk)?;
                    }
                }
                Ok(buf.len())
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Suppressed => Ok(()),
            Self::Plain(stderr) => stderr.flush(),
            Self::RawCrlf => io::stderr().flush(),
        }
    }
}

fn init_tracing(verbose: bool) {
    let default_filter = if verbose { "lanpipe=debug" } else { "warn" };
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_filter));

    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(SafeStderrMakeWriter)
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
}

impl Drop for MdnsGuard {
    fn drop(&mut self) {
        if let Some(announcer) = self.0.take() {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn_blocking(move || announcer.shutdown());
            } else {
                announcer.shutdown();
            }
        }
    }
}

async fn cleanup_startup_failure(
    state: &AppState,
    proxy_tasks: Vec<tokio::task::JoinHandle<io::Result<()>>>,
    server_task: Option<tokio::task::JoinHandle<io::Result<()>>>,
    mdns_guard: &mut MdnsGuard,
    mdns_updater: Option<tokio::task::JoinHandle<()>>,
) {
    state
        .lifecycle
        .initiate_shutdown(ShutdownReason::HostSignal);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    if let Some(task) = server_task {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let _ = tokio::time::timeout(remaining, task).await;
    }
    if !proxy_tasks.is_empty() {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let _ = tokio::time::timeout(remaining, futures_util::future::join_all(proxy_tasks)).await;
    }
    if let Some(task) = mdns_updater {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let _ = tokio::time::timeout(remaining, task).await;
    }
    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
    let _ = tokio::time::timeout(remaining, mdns_guard.shutdown_async()).await;
    let staging_dir = state.uploads.as_ref().map(|u| u.staging_dir());
    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
    state
        .lifecycle
        .drain_and_cleanup_with_timeout(staging_dir, remaining)
        .await;
}

async fn run_session(
    state: Arc<AppState>,
    listener: TcpListener,
    local_addr: SocketAddr,
    interactive_tty: bool,
    shutdown_timed_out: Arc<std::sync::atomic::AtomicBool>,
) -> anyhow::Result<()> {
    // Register host signal handling before mDNS, TLS, proxy binds, or TUI takeover so
    // Ctrl+C/SIGTERM during startup tears down resources and restores the terminal cleanly.
    state.lifecycle.spawn_signal_handler();
    let cancel = state.lifecycle.cancel_token();

    let (active_ip, _, _) = state.network.active_snapshot();
    let active_iface_name = state.network.active_iface_name();

    let mut mdns_guard = MdnsGuard(if state.config.mdns {
        if active_ip.is_loopback() {
            if !state.config.quiet {
                write_stderr_raw(
                    "warning: skipping mDNS announcement because active bind IP is loopback\n",
                );
            }
            None
        } else {
            let session_id = state.session_id;
            let tls = state.config.tls;
            let port = local_addr.port();
            let started = tokio::task::spawn_blocking(move || {
                MdnsAnnouncer::start(session_id, tls, active_ip, port)
            })
            .await
            .map_err(|err| format!("mDNS startup task failed: {err}"))
            .and_then(|res| res);
            match started {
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
        }
    } else {
        None
    });

    // Serialize mDNS IP updates through a watch channel so rapid `Tab` NIC switches coalesce
    // and never commit out of order.
    let mut mdns_updater: Option<tokio::task::JoinHandle<()>> = None;
    let on_nic_switch: Option<Arc<dyn Fn(IpAddr) + Send + Sync>> =
        mdns_guard.0.as_ref().map(|announcer| {
            let (ip_tx, mut ip_rx) = tokio::sync::watch::channel(active_ip);
            let target = announcer.clone();
            let task_cancel = cancel.clone();
            mdns_updater = Some(tokio::spawn(async move {
                loop {
                    tokio::select! {
                        () = task_cancel.cancelled() => break,
                        changed = ip_rx.changed() => {
                            if changed.is_err() {
                                break;
                            }
                            let ip = *ip_rx.borrow_and_update();
                            let t = target.clone();
                            let _ = tokio::task::spawn_blocking(move || {
                                if let Err(err) = t.update_ip(ip) {
                                    tracing::warn!(error = %err, %ip, "failed to update mDNS IP after NIC switch");
                                }
                            }).await;
                        }
                    }
                }
            }));
            let cb: Arc<dyn Fn(IpAddr) + Send + Sync> = Arc::new(move |ip: IpAddr| {
                let _ = ip_tx.send(ip);
            });
            cb
        });

    if cancel.is_cancelled() {
        cleanup_startup_failure(&state, Vec::new(), None, &mut mdns_guard, mdns_updater).await;
        return Ok(());
    }

    let candidate_ips = state.network.tls_san_ips();

    let mdns_host_owned = mdns_guard.0.as_ref().map(|a| a.hostname().to_owned());
    let tls_config =
        match build_tls_config(&state.config, &candidate_ips, mdns_host_owned.as_deref()).await {
            Ok(cfg) => cfg,
            Err(err) => {
                cleanup_startup_failure(&state, Vec::new(), None, &mut mdns_guard, mdns_updater)
                    .await;
                return Err(err).context("failed to configure TLS");
            }
        };

    if cancel.is_cancelled() {
        cleanup_startup_failure(&state, Vec::new(), None, &mut mdns_guard, mdns_updater).await;
        return Ok(());
    }

    // Bind and populate all proxy listeners before starting the workspace server so the
    // very first `/api/session` response always sees the complete proxy manifest (`CR-P1-002`).
    let proxy_tasks = if state.config.proxies.is_empty() {
        Vec::new()
    } else {
        let tasks = match spawn_proxy_listeners(state.clone(), tls_config.clone()).await {
            Ok(t) => t,
            Err(err) => {
                cleanup_startup_failure(&state, Vec::new(), None, &mut mdns_guard, mdns_updater)
                    .await;
                return Err(err).context("failed to start reverse proxy listeners");
            }
        };
        spawn_proxy_health_poller(state.clone(), PROXY_HEALTH_POLL_INTERVAL);
        tasks
    };

    if cancel.is_cancelled() {
        cleanup_startup_failure(&state, proxy_tasks, None, &mut mdns_guard, mdns_updater).await;
        return Ok(());
    }

    let router = build_router(state.clone());
    let (_, mut server_task) =
        match spawn_workspace_server_with_tls(listener, router, state.clone(), tls_config) {
            Ok(pair) => pair,
            Err(err) => {
                cleanup_startup_failure(&state, proxy_tasks, None, &mut mdns_guard, mdns_updater)
                    .await;
                return Err(err).context("failed to start workspace server");
            }
        };

    let show_wsl2_warning = if state.config.quiet {
        false
    } else {
        detect_wsl2_nat(state.network.ipv4_candidates()).await
    };

    let join_url = build_join_url(
        state.config.tls,
        active_ip,
        local_addr.port(),
        state.auth.join_token(),
    );

    let tui_requested = state.config.tui;
    let tui_can_run = tui_requested && interactive_tty;
    let mut tui_failed = false;
    let mut tui_task = None;
    if tui_can_run {
        match spawn_tui_dashboard(
            state.clone(),
            local_addr.port(),
            mdns_host_owned.clone(),
            show_wsl2_warning,
            on_nic_switch.clone(),
        )
        .await
        {
            Ok(handle) => {
                tui_task = Some(handle);
            }
            Err(err) => {
                tui_failed = true;
                write_stderr_raw(format_args!(
                    "warning: failed to start --tui dashboard ({err}); falling back to plain terminal output\n"
                ));
            }
        }
    } else if tui_requested && !state.config.quiet {
        write_stderr_raw(
            "warning: --tui requires an interactive terminal; falling back to plain terminal output\n",
        );
    }

    let plain_nic_enabled = interactive_tty && !tui_failed;
    let mut plain_nic_task = None;
    if tui_task.is_none() {
        let banner = StartupBannerInfo::from_session(
            &state.config,
            active_ip,
            active_iface_name,
            local_addr.port(),
            &join_url,
            state.network.candidate_count(),
        )
        .with_mdns_host(mdns_host_owned.as_deref())
        .with_interactive_tab_switch(plain_nic_enabled);
        if let Err(err) = print_startup_banner_stderr(&banner) {
            cleanup_startup_failure(
                &state,
                proxy_tasks,
                Some(server_task),
                &mut mdns_guard,
                mdns_updater,
            )
            .await;
            return Err(err).context("failed to write startup banner to stderr");
        }

        if !state.config.quiet {
            for line in format_proxy_summary_lines(&state, active_ip) {
                write_stderr_raw(format_args!("{line}\n"));
            }

            if show_wsl2_warning {
                write_stderr_raw(format_args!("{WSL2_NAT_WARNING}\n"));
            }
        }

        spawn_no_connection_watchdog(
            state.auth.clone(),
            state.lifecycle.clone(),
            state.config.quiet,
        );
        plain_nic_task = spawn_plain_nic_switcher(
            state.clone(),
            local_addr.port(),
            mdns_host_owned,
            plain_nic_enabled,
            on_nic_switch,
        );
    }

    // Spawn the blocking stdin reader only after listeners and UI startup succeed so partial
    // startup errors never hang runtime drop waiting on stdin.
    if let Some(ref pipe_hub) = state.pipe {
        lanpipe::pipe::spawn_stdin_reader(Arc::clone(pipe_hub), state.lifecycle.clone());
    }

    state
        .lifecycle
        .spawn_watchdogs(state.config.ttl, state.config.idle);

    // Race cancellation against unexpected workspace server exit so a server crash never
    // deadlocks `run_session`.
    let early_server_res = tokio::select! {
        () = cancel.cancelled() => None,
        res = &mut server_task => {
            state.lifecycle.initiate_shutdown(ShutdownReason::HostSignal);
            Some(res)
        }
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);

    let (server_res, _, _, _, _) = tokio::join!(
        async {
            let outcome = match early_server_res {
                Some(res) => Ok(res),
                None => {
                    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                    tokio::time::timeout(remaining, server_task).await
                }
            };
            match outcome {
                Ok(Ok(Ok(()))) => Ok(()),
                Ok(Ok(Err(err))) => {
                    Err(anyhow::anyhow!(err)).context("workspace server exited abnormally")
                }
                Ok(Err(join_err)) => {
                    Err(anyhow::anyhow!(join_err)).context("workspace server task panicked")
                }
                Err(_) => {
                    shutdown_timed_out.store(true, std::sync::atomic::Ordering::Release);
                    Ok(())
                }
            }
        },
        async {
            if !proxy_tasks.is_empty() {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                match tokio::time::timeout(remaining, futures_util::future::join_all(proxy_tasks))
                    .await
                {
                    Ok(results) => {
                        for res in results {
                            match res {
                                Ok(Ok(())) => {}
                                Ok(Err(err)) => {
                                    tracing::warn!(error = %err, "proxy listener exited with error");
                                }
                                Err(join_err) => {
                                    tracing::error!(error = %join_err, "proxy listener task panicked");
                                }
                            }
                        }
                    }
                    Err(_) => {
                        shutdown_timed_out.store(true, std::sync::atomic::Ordering::Release);
                    }
                }
            }
        },
        async {
            if let Some(task) = mdns_updater {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if tokio::time::timeout(remaining, task).await.is_err() {
                    shutdown_timed_out.store(true, std::sync::atomic::Ordering::Release);
                }
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if tokio::time::timeout(remaining, mdns_guard.shutdown_async())
                .await
                .is_err()
            {
                shutdown_timed_out.store(true, std::sync::atomic::Ordering::Release);
            }
        },
        async {
            if let Some(handle) = tui_task {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if tokio::time::timeout(remaining, handle).await.is_err() {
                    shutdown_timed_out.store(true, std::sync::atomic::Ordering::Release);
                }
            }
        },
        async {
            if let Some(handle) = plain_nic_task {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if tokio::time::timeout(remaining, handle).await.is_err() {
                    shutdown_timed_out.store(true, std::sync::atomic::Ordering::Release);
                }
            }
        },
    );

    let staging_dir = state.uploads.as_ref().map(|u| u.staging_dir());
    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
    state
        .lifecycle
        .drain_and_cleanup_with_timeout(staging_dir, remaining)
        .await;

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
