#![forbid(unsafe_code)]

use std::net::{IpAddr, Ipv4Addr};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use clap::Parser;
use futures_util::{SinkExt, StreamExt};
use reqwest::Client;
use reqwest::StatusCode;
use reqwest::header::{CONTENT_TYPE, COOKIE, LOCATION, SET_COOKIE, USER_AGENT};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use lanpipe::cli::Cli;
use lanpipe::lifecycle::ShutdownReason;
use lanpipe::net::interfaces::{InterfaceCandidate, NetworkState};
use lanpipe::net::qr::{StartupBannerInfo, build_join_url, write_nic_switch_banner};
use lanpipe::server::{bind_tcp_listener, build_router, spawn_workspace_server};
use lanpipe::state::AppState;

fn no_redirect_client() -> Client {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("build reqwest client")
}

#[tokio::test]
async fn nic_tab_cycling_re_renders_qr_without_dropping_active_ws_session() {
    let cli = Cli::try_parse_from(["lanpipe", "--bind", "127.0.0.1", "--port", "0", "--pad"])
        .expect("valid CLI");
    let cfg = cli.resolve_config(true).expect("resolve config");
    let state = AppState::new(cfg.clone()).expect("create AppState");

    let (listener, _) =
        bind_tcp_listener(IpAddr::V4(Ipv4Addr::LOCALHOST), 0).expect("bind listener");
    let router = build_router(Arc::clone(&state));
    let (addr, server_task) =
        spawn_workspace_server(listener, router, Arc::clone(&state)).expect("spawn server");

    let base_url = format!("http://{addr}");
    let client = no_redirect_client();
    let join_resp = client
        .get(format!("{base_url}/join?t={}", state.auth.join_token()))
        .header(USER_AGENT, "lanpipe-m5-test/1.0")
        .send()
        .await
        .expect("join");
    assert_eq!(join_resp.status(), StatusCode::SEE_OTHER);
    let cookie = join_resp
        .headers()
        .get(SET_COOKIE)
        .expect("Set-Cookie")
        .to_str()
        .expect("utf8 cookie")
        .split(';')
        .next()
        .expect("cookie kv")
        .to_owned();

    let mut ws_req = format!("ws://{addr}/ws")
        .into_client_request()
        .expect("ws req");
    ws_req
        .headers_mut()
        .insert("Cookie", cookie.parse().expect("cookie hdr"));
    ws_req
        .headers_mut()
        .insert("Origin", base_url.parse().expect("origin hdr"));
    let (mut ws, _) = tokio_tungstenite::connect_async(ws_req)
        .await
        .expect("ws connect");

    // Simulate cycling between two ranked LAN NICs (`FR-2.2` / `T-NET-02`).
    let mock_net = NetworkState::from_candidates(vec![
        InterfaceCandidate {
            name: "wlan0".to_owned(),
            ip: Ipv4Addr::new(192, 168, 1, 42),
            is_p2p: false,
            score: 165,
        },
        InterfaceCandidate {
            name: "eth0".to_owned(),
            ip: Ipv4Addr::new(10, 0, 0, 7),
            is_p2p: false,
            score: 140,
        },
    ]);
    assert_eq!(
        mock_net.active_ip(),
        IpAddr::V4(Ipv4Addr::new(192, 168, 1, 42))
    );

    let switched_ip = mock_net.cycle_next_ip().expect("second candidate ip");
    assert_eq!(switched_ip, IpAddr::V4(Ipv4Addr::new(10, 0, 0, 7)));
    let switched_name = mock_net.active_iface_name().expect("active iface name");
    assert_eq!(switched_name, "eth0");
    let join_url = build_join_url(false, switched_ip, addr.port(), state.auth.join_token());
    let banner = StartupBannerInfo::from_session(
        &cfg,
        switched_ip,
        Some(switched_name),
        addr.port(),
        &join_url,
        mock_net.candidates().len(),
    );
    let mut buf = Vec::new();
    write_nic_switch_banner(&mut buf, &banner).expect("write switch banner");
    let rendered = String::from_utf8(buf).expect("utf8 banner");
    assert!(rendered.contains("eth0 (10.0.0.7:"));
    assert!(rendered.contains(&join_url));

    // Existing WebSocket connection must remain live and answer ping/pong cleanly.
    ws.send(WsMessage::Text(
        "{\"type\":\"ping\",\"payload\":{\"ts_ms\":12345}}".into(),
    ))
    .await
    .expect("send ping");
    let mut saw_pong = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        let msg = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .expect("ws timeout")
            .expect("ws open")
            .expect("ws frame");
        if let WsMessage::Text(txt) = msg {
            let parsed: Value = serde_json::from_str(&txt).expect("json frame");
            if parsed["type"] == "pong" && parsed["payload"]["ts_ms"] == 12345 {
                saw_pong = true;
                break;
            }
        }
    }
    assert!(saw_pong, "WS session must remain alive across NIC switch");

    let _ = ws.close(None).await;
    state
        .lifecycle
        .initiate_shutdown(ShutdownReason::HostSignal);
    let _ = tokio::time::timeout(Duration::from_secs(2), server_task).await;
}

#[tokio::test]
async fn quiet_mode_emits_only_single_join_url_even_during_tus_upload() {
    let bin = env!("CARGO_BIN_EXE_lanpipe");
    let drop_dir = tempfile::tempdir().expect("temp drop dir");

    let mut child = tokio::process::Command::new(bin)
        .args([
            "--bind",
            "127.0.0.1",
            "--port",
            "0",
            "--drop",
            drop_dir.path().to_str().expect("utf8 path"),
            "--quiet",
            "--once",
            "--ttl",
            "10s",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn lanpipe --quiet");

    let mut stdout = child.stdout.take().expect("stdout pipe");
    let mut stderr = BufReader::new(child.stderr.take().expect("stderr pipe"));
    let mut join_line = String::new();
    tokio::time::timeout(Duration::from_secs(5), stderr.read_line(&mut join_line))
        .await
        .expect("timed out reading join URL line")
        .expect("read join URL line");
    let join_url = join_line.trim().to_owned();
    assert!(
        join_url.starts_with("http://127.0.0.1:") && join_url.contains("/join?t="),
        "unexpected quiet join line: {join_url:?}"
    );
    let base_url = join_url
        .split("/join?t=")
        .next()
        .expect("base url")
        .to_owned();

    let client = no_redirect_client();
    let join_resp = client
        .get(&join_url)
        .header(USER_AGENT, "lanpipe-quiet-test/1.0")
        .send()
        .await
        .expect("join");
    assert_eq!(join_resp.status(), StatusCode::SEE_OTHER);
    let cookie = join_resp
        .headers()
        .get(SET_COOKIE)
        .expect("cookie")
        .to_str()
        .expect("utf8")
        .split(';')
        .next()
        .expect("kv")
        .to_owned();

    let payload = vec![0x42_u8; 64 * 1024];
    let filename_b64 = STANDARD.encode("quiet-test.bin");
    let create_resp = client
        .post(format!("{base_url}/api/uploads"))
        .header(COOKIE, &cookie)
        .header("Tus-Resumable", "1.0.0")
        .header("Upload-Length", payload.len().to_string())
        .header("Upload-Metadata", format!("filename {filename_b64}"))
        .send()
        .await
        .expect("tus create");
    assert_eq!(create_resp.status(), StatusCode::CREATED);
    let loc = create_resp
        .headers()
        .get(LOCATION)
        .expect("Location")
        .to_str()
        .expect("utf8 loc")
        .to_owned();
    let patch_url = if loc.starts_with("http") {
        loc
    } else {
        format!("{base_url}{loc}")
    };

    let patch_resp = client
        .patch(&patch_url)
        .header(COOKIE, &cookie)
        .header("Tus-Resumable", "1.0.0")
        .header(CONTENT_TYPE, "application/offset+octet-stream")
        .header("Upload-Offset", "0")
        .body(payload.clone())
        .send()
        .await
        .expect("tus patch");
    assert_eq!(patch_resp.status(), StatusCode::NO_CONTENT);

    // Wait for --once graceful shutdown.
    let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .expect("timed out waiting for --once shutdown")
        .expect("wait child");
    assert_eq!(status.code(), Some(0));

    let mut remaining_stderr = String::new();
    stderr
        .read_to_string(&mut remaining_stderr)
        .await
        .expect("read remaining stderr");
    assert!(
        remaining_stderr.is_empty(),
        "quiet mode must not print progress or shutdown lines, got: {remaining_stderr:?}"
    );

    let mut stdout_bytes = Vec::new();
    stdout
        .read_to_end(&mut stdout_bytes)
        .await
        .expect("read stdout");
    assert!(stdout_bytes.is_empty(), "stdout must be completely empty");

    let saved = std::fs::read(drop_dir.path().join("quiet-test.bin")).expect("saved file");
    assert_eq!(saved.len(), payload.len());
}

#[test]
fn tui_rejects_quiet_combo_and_degrades_cleanly_without_tty() {
    let bin = env!("CARGO_BIN_EXE_lanpipe");

    let conflict_out = Command::new(bin)
        .args(["--tui", "--quiet"])
        .stdin(Stdio::null())
        .output()
        .expect("run --tui --quiet");
    assert_eq!(conflict_out.status.code(), Some(2));
    assert!(conflict_out.stdout.is_empty());
    let conflict_stderr = String::from_utf8(conflict_out.stderr).expect("utf8");
    assert!(conflict_stderr.contains("--tui cannot be combined with --quiet"));

    let fallback_out = Command::new(bin)
        .args([
            "--bind",
            "127.0.0.1",
            "--port",
            "0",
            "--ttl",
            "250ms",
            "--tui",
            "--pad",
        ])
        .stdin(Stdio::null())
        .output()
        .expect("run --tui without tty");
    assert_eq!(fallback_out.status.code(), Some(0));
    assert!(fallback_out.stdout.is_empty());
    let fallback_stderr = String::from_utf8(fallback_out.stderr).expect("utf8");
    assert!(
        fallback_stderr.contains("falling back to plain terminal output"),
        "expected plain terminal fallback warning, got: {fallback_stderr:?}"
    );
    assert!(fallback_stderr.contains("Join URL:"));
}
