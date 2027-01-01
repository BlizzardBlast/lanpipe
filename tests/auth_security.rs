use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::routing::get;
use clap::Parser;
use reqwest::header::{
    CACHE_CONTROL, CONTENT_TYPE, COOKIE, LOCATION, ORIGIN, SET_COOKIE, USER_AGENT,
};
use reqwest::{Client, StatusCode};
use serde_json::Value;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use lanpipe::cli::Cli;
use lanpipe::lifecycle::ShutdownReason;
use lanpipe::server::{
    apply_global_layers, await_server_and_cleanup, bind_tcp_listener, build_router,
    build_router_unwrapped, spawn_workspace_server,
};
use lanpipe::state::{AppState, ServerEvent};

struct TestServer {
    addr: SocketAddr,
    state: Arc<AppState>,
    handle: tokio::task::JoinHandle<std::io::Result<()>>,
}

impl TestServer {
    async fn start(args: &[&str], stdin_is_terminal: bool) -> Self {
        let mut full_args = vec!["lanpipe", "--bind", "127.0.0.1", "--port", "0"];
        full_args.extend_from_slice(args);
        let cli = Cli::try_parse_from(full_args).expect("valid test CLI args");
        let config = cli
            .resolve_config(stdin_is_terminal)
            .expect("valid test session config");
        let state = AppState::new(config).expect("create AppState");

        let (listener, _) =
            bind_tcp_listener(IpAddr::V4(Ipv4Addr::LOCALHOST), 0).expect("bind test listener");
        let router = build_router(Arc::clone(&state));
        let (addr, handle) =
            spawn_workspace_server(listener, router, Arc::clone(&state)).expect("spawn server");

        Self {
            addr,
            state,
            handle,
        }
    }

    fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    async fn shutdown(self) {
        self.state
            .lifecycle
            .initiate_shutdown(ShutdownReason::HostSignal);
        let _ = tokio::time::timeout(Duration::from_secs(3), self.handle).await;
    }
}

fn no_redirect_client() -> Client {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("build reqwest client")
}

async fn join_and_get_cookie(client: &Client, server: &TestServer, ua: &str) -> String {
    let url = format!(
        "{}/join?t={}",
        server.base_url(),
        server.state.auth.join_token()
    );
    let resp = client
        .get(&url)
        .header(USER_AGENT, ua)
        .send()
        .await
        .expect("join request");
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    let set_cookie = resp
        .headers()
        .get(SET_COOKIE)
        .expect("Set-Cookie header present")
        .to_str()
        .expect("valid Set-Cookie utf8");
    set_cookie
        .split(';')
        .next()
        .expect("cookie key=val")
        .to_owned()
}

fn assert_security_headers(headers: &reqwest::header::HeaderMap) {
    assert_eq!(
        headers
            .get("x-content-type-options")
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        headers.get("referrer-policy").and_then(|v| v.to_str().ok()),
        Some("no-referrer")
    );
    assert_eq!(
        headers.get("x-frame-options").and_then(|v| v.to_str().ok()),
        Some("DENY")
    );
    let csp = headers
        .get("content-security-policy")
        .and_then(|v| v.to_str().ok())
        .expect("CSP header present");
    assert!(csp.contains("default-src 'self'"));
    assert!(csp.contains("frame-ancestors 'none'"));
}

#[tokio::test]
async fn healthz_is_public_and_has_security_headers() {
    let server = TestServer::start(&[], true).await;
    let client = no_redirect_client();

    let resp = client
        .get(format!("{}/healthz", server.base_url()))
        .send()
        .await
        .expect("healthz request");
    assert_eq!(resp.status(), StatusCode::OK);
    assert_security_headers(resp.headers());

    let body: Value = resp.json().await.expect("json healthz");
    assert_eq!(body["status"], "ok");

    server.shutdown().await;
}

#[tokio::test]
async fn join_rejects_missing_and_invalid_tokens_with_401() {
    let server = TestServer::start(&[], true).await;
    let client = no_redirect_client();

    let missing = client
        .get(format!("{}/join", server.base_url()))
        .send()
        .await
        .expect("join without token");
    assert_eq!(missing.status(), StatusCode::UNAUTHORIZED);
    assert!(missing.headers().get(SET_COOKIE).is_none());
    assert_eq!(
        missing
            .headers()
            .get(CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_security_headers(missing.headers());

    let invalid = client
        .get(format!("{}/join?t=not-a-valid-token", server.base_url()))
        .send()
        .await
        .expect("join with invalid token");
    assert_eq!(invalid.status(), StatusCode::UNAUTHORIZED);
    assert!(invalid.headers().get(SET_COOKIE).is_none());

    server.shutdown().await;
}

#[tokio::test]
async fn join_handshake_sets_hmac_cookie_and_serves_session_manifest() {
    let server = TestServer::start(&["--ttl", "15m"], true).await;
    let client = no_redirect_client();

    let join_url = format!(
        "{}/join?t={}",
        server.base_url(),
        server.state.auth.join_token()
    );
    let resp = client
        .get(&join_url)
        .header(
            USER_AGENT,
            "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1",
        )
        .send()
        .await
        .expect("valid join");

    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        resp.headers().get(LOCATION).and_then(|v| v.to_str().ok()),
        Some("/")
    );
    assert_eq!(
        resp.headers()
            .get(CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_security_headers(resp.headers());

    let set_cookie = resp
        .headers()
        .get(SET_COOKIE)
        .expect("Set-Cookie header")
        .to_str()
        .expect("utf8 cookie");
    assert!(set_cookie.starts_with("lanpipe_sid="));
    assert!(set_cookie.contains("HttpOnly"));
    assert!(set_cookie.contains("SameSite=Lax"));
    assert!(set_cookie.contains("Path=/"));
    assert!(!set_cookie.contains("Domain="));
    assert!(!set_cookie.contains("Secure"));

    let cookie_pair = set_cookie.split(';').next().unwrap();

    // Root placeholder succeeds with valid cookie, 401 without
    let root_unauth = client
        .get(format!("{}/", server.base_url()))
        .send()
        .await
        .expect("unauth root");
    assert_eq!(root_unauth.status(), StatusCode::UNAUTHORIZED);

    let root_auth = client
        .get(format!("{}/", server.base_url()))
        .header(COOKIE, cookie_pair)
        .send()
        .await
        .expect("auth root");
    assert_eq!(root_auth.status(), StatusCode::OK);

    // /api/session returns full manifest with explicit JSON UTF-8 Content-Type and no-store
    let sess_resp = client
        .get(format!("{}/api/session", server.base_url()))
        .header(COOKIE, cookie_pair)
        .send()
        .await
        .expect("session manifest");
    assert_eq!(sess_resp.status(), StatusCode::OK);
    assert_eq!(
        sess_resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/json; charset=utf-8")
    );
    assert_eq!(
        sess_resp
            .headers()
            .get(CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_security_headers(sess_resp.headers());

    let manifest: Value = sess_resp.json().await.expect("session json");
    let first_peer_id = manifest["peer_id"]
        .as_str()
        .expect("peer_id string")
        .to_owned();
    assert_eq!(manifest["peer_label"], "iPhone Safari");
    assert_eq!(manifest["read_only"], false);
    assert_eq!(manifest["tls"], false);
    assert_eq!(manifest["primary_tab"], "scratchpad");
    assert!(manifest["expires_at"].as_str().is_some());
    assert_eq!(manifest["capabilities"]["send"], false);
    assert_eq!(manifest["capabilities"]["drop"], false);
    assert_eq!(manifest["capabilities"]["scratchpad"], true);
    assert_eq!(manifest["limits"]["max_scratchpad_item_bytes"], 65536);
    assert_eq!(manifest["limits"]["on_conflict"], "rename");

    // Re-visiting /join with existing valid cookie reuses the same peer_id without leaking entries
    let rejoin = client
        .get(&join_url)
        .header(COOKIE, cookie_pair)
        .send()
        .await
        .expect("rejoin");
    assert_eq!(rejoin.status(), StatusCode::SEE_OTHER);
    assert_eq!(server.state.auth.peer_count(), 1);
    let refreshed_cookie = rejoin
        .headers()
        .get(SET_COOKIE)
        .expect("refreshed cookie")
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let sess_again: Value = client
        .get(format!("{}/api/session", server.base_url()))
        .header(COOKIE, &refreshed_cookie)
        .send()
        .await
        .expect("session after rejoin")
        .json()
        .await
        .expect("session json");
    assert_eq!(sess_again["peer_id"], first_peer_id);

    // Multiple Cookie headers (RFC 9113 HTTP/2 split Cookie fields) authenticate cleanly
    let multi_cookie_resp = client
        .get(format!("{}/api/session", server.base_url()))
        .header(COOKIE, "other_app_session=xyz")
        .header(COOKIE, &refreshed_cookie)
        .send()
        .await
        .expect("multi cookie request");
    assert_eq!(multi_cookie_resp.status(), StatusCode::OK);

    server.shutdown().await;
}

#[tokio::test]
async fn forged_or_missing_cookie_returns_401_without_metadata_leak() {
    let server = TestServer::start(&[], true).await;
    let client = no_redirect_client();

    let unauth = client
        .get(format!("{}/api/session", server.base_url()))
        .send()
        .await
        .expect("unauth api/session");
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        unauth
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/json; charset=utf-8")
    );
    let body: Value = unauth.json().await.expect("json error");
    assert_eq!(body["error"]["code"], "UNAUTHORIZED");

    let forged = client
        .get(format!("{}/api/session", server.base_url()))
        .header(COOKIE, "lanpipe_sid=p_deadbeef.1700000000.forgedsignature")
        .send()
        .await
        .expect("forged cookie");
    assert_eq!(forged.status(), StatusCode::UNAUTHORIZED);
    let forged_body: Value = forged.json().await.expect("json error");
    assert_eq!(forged_body["error"]["code"], "UNAUTHORIZED");

    // Unauthenticated request to unknown API route still returns 401 (no route oracle)
    let unknown_unauth = client
        .get(format!("{}/api/does-not-exist", server.base_url()))
        .send()
        .await
        .expect("unauth unknown");
    assert_eq!(unknown_unauth.status(), StatusCode::UNAUTHORIZED);

    // Authenticated request to unknown API route returns 404 JSON
    let cookie = join_and_get_cookie(&client, &server, "curl/8.0").await;
    let unknown_auth = client
        .get(format!("{}/api/does-not-exist", server.base_url()))
        .header(COOKIE, &cookie)
        .send()
        .await
        .expect("auth unknown");
    assert_eq!(unknown_auth.status(), StatusCode::NOT_FOUND);
    let nf_body: Value = unknown_auth.json().await.expect("not found json");
    assert_eq!(nf_body["error"]["code"], "NOT_FOUND");

    server.shutdown().await;
}

#[tokio::test]
async fn origin_middleware_blocks_cross_origin_and_allows_bound_origin() {
    let server = TestServer::start(&[], true).await;
    let client = no_redirect_client();
    let cookie = join_and_get_cookie(&client, &server, "curl/8.0").await;

    for bad_origin in [
        "https://evil.example".to_owned(),
        format!("http://evil.example:{}", server.addr.port()),
        "null".to_owned(),
        format!("https://127.0.0.1:{}", server.addr.port()),
        format!("http://127.0.0.1:{}", server.addr.port().wrapping_add(1)),
    ] {
        let resp = client
            .post(format!("{}/api/uploads", server.base_url()))
            .header(COOKIE, &cookie)
            .header(ORIGIN, &bad_origin)
            .send()
            .await
            .expect("bad origin request");
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "expected 403 for Origin={bad_origin}"
        );
        let body: Value = resp.json().await.expect("json error");
        assert_eq!(body["error"]["code"], "FORBIDDEN_ORIGIN");
    }

    // Matching bound origin succeeds
    let good_origin = format!("http://127.0.0.1:{}", server.addr.port());
    let ok = client
        .get(format!("{}/api/session", server.base_url()))
        .header(COOKIE, &cookie)
        .header(ORIGIN, &good_origin)
        .send()
        .await
        .expect("good origin request");
    assert_eq!(ok.status(), StatusCode::OK);

    server.shutdown().await;
}

#[tokio::test]
async fn read_only_mode_blocks_mutating_api_requests_with_403() {
    let server = TestServer::start(&["--read-only"], true).await;
    let client = no_redirect_client();
    let cookie = join_and_get_cookie(&client, &server, "curl/8.0").await;

    let session = client
        .get(format!("{}/api/session", server.base_url()))
        .header(COOKIE, &cookie)
        .send()
        .await
        .expect("session get");
    assert_eq!(session.status(), StatusCode::OK);
    let body: Value = session.json().await.expect("session json");
    assert_eq!(body["read_only"], true);

    for req in [
        client.post(format!("{}/api/uploads", server.base_url())),
        client.patch(format!("{}/api/uploads/abc", server.base_url())),
        client.delete(format!("{}/api/uploads/abc", server.base_url())),
    ] {
        let resp = req
            .header(COOKIE, &cookie)
            .send()
            .await
            .expect("mutating request");
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let err: Value = resp.json().await.expect("error json");
        assert_eq!(err["error"]["code"], "FORBIDDEN_READ_ONLY");
    }

    server.shutdown().await;
}

#[tokio::test]
async fn panic_isolation_returns_500_json_and_keeps_server_alive() {
    let cli = Cli::try_parse_from(["lanpipe", "--bind", "127.0.0.1", "--port", "0"]).unwrap();
    let config = cli.resolve_config(true).unwrap();
    let state = AppState::new(config).unwrap();

    let (listener, _) = bind_tcp_listener(IpAddr::V4(Ipv4Addr::LOCALHOST), 0).unwrap();
    async fn panicking_handler() -> &'static str {
        panic!("simulated handler panic secret")
    }
    let panic_route: Router = Router::new().route("/test-panic", get(panicking_handler));
    let router = apply_global_layers(build_router_unwrapped(Arc::clone(&state)).merge(panic_route));
    let (addr, handle) = spawn_workspace_server(listener, router, Arc::clone(&state)).unwrap();

    let client = no_redirect_client();
    let panic_resp = client
        .get(format!("http://{addr}/test-panic"))
        .send()
        .await
        .expect("panic route");
    assert_eq!(panic_resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_security_headers(panic_resp.headers());
    let body_text = panic_resp.text().await.expect("panic body");
    assert!(!body_text.contains("simulated handler panic secret"));
    let body_json: Value = serde_json::from_str(&body_text).expect("json 500");
    assert_eq!(body_json["error"]["code"], "INTERNAL_ERROR");
    assert_eq!(
        body_json["error"]["message"],
        "An internal server error occurred."
    );

    // Server must still serve subsequent requests cleanly
    let healthy = client
        .get(format!("http://{addr}/healthz"))
        .send()
        .await
        .expect("healthz after panic");
    assert_eq!(healthy.status(), StatusCode::OK);

    state
        .lifecycle
        .initiate_shutdown(ShutdownReason::HostSignal);
    let _ = tokio::time::timeout(Duration::from_secs(3), handle).await;
}

#[tokio::test]
async fn ttl_and_idle_trigger_graceful_shutdown_and_staging_cleanup() {
    // 1. TTL expiration
    let server = TestServer::start(&["--ttl", "150ms"], true).await;
    let mut rx = server.state.events.subscribe();
    server
        .state
        .lifecycle
        .spawn_watchdogs(server.state.config.ttl, server.state.config.idle);

    let event = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("ttl event timeout")
        .expect("broadcast event");
    match event {
        ServerEvent::SessionClosing { reason, grace_ms } => {
            assert_eq!(reason, "ttl_expired");
            assert_eq!(grace_ms, 5000);
        }
        other => panic!("unexpected event: {other:?}"),
    }

    tokio::time::timeout(Duration::from_secs(3), server.handle)
        .await
        .expect("server exits after ttl")
        .expect("join ok")
        .expect("server ok");
    assert_eq!(
        server.state.lifecycle.shutdown_reason(),
        Some(ShutdownReason::TtlExpired)
    );

    // 2. Idle expiration + staging cleanup
    let drop_tmp = tempfile::tempdir().expect("tempdir");
    let staging = drop_tmp.path().join(".lanpipe-staging");
    std::fs::create_dir_all(&staging).expect("create staging dir");
    std::fs::write(staging.join("orphan.part"), b"partial").expect("write orphan part");

    let drop_str = drop_tmp.path().to_str().unwrap();
    let idle_server = TestServer::start(&["--drop", drop_str, "--idle", "150ms"], true).await;
    idle_server
        .state
        .lifecycle
        .spawn_watchdogs(idle_server.state.config.ttl, idle_server.state.config.idle);

    tokio::time::timeout(Duration::from_secs(3), idle_server.handle)
        .await
        .expect("idle server exits")
        .expect("join ok")
        .expect("server ok");
    assert_eq!(
        idle_server.state.lifecycle.shutdown_reason(),
        Some(ShutdownReason::IdleTimeout)
    );

    let staging_dir = idle_server
        .state
        .uploads
        .as_ref()
        .expect("uploads manager")
        .staging_dir();
    idle_server
        .state
        .lifecycle
        .drain_and_cleanup(Some(staging_dir))
        .await;
    assert!(
        !staging.exists(),
        ".lanpipe-staging must be wiped on teardown"
    );
    assert!(
        drop_tmp.path().exists(),
        "drop root directory itself must survive cleanup"
    );

    // 3. ActiveTransferGuard delays idle shutdown until the transfer completes
    let guarded_server = TestServer::start(&["--idle", "150ms"], true).await;
    let guard = guarded_server.state.lifecycle.begin_transfer();
    guarded_server
        .state
        .lifecycle
        .spawn_watchdogs(None, guarded_server.state.config.idle);

    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        guarded_server.state.lifecycle.shutdown_reason().is_none(),
        "idle timeout must not trigger while an active transfer guard is held"
    );

    drop(guard);
    tokio::time::timeout(Duration::from_secs(3), guarded_server.handle)
        .await
        .expect("server exits after transfer completes and idle elapses")
        .expect("join ok")
        .expect("server ok");
    assert_eq!(
        guarded_server.state.lifecycle.shutdown_reason(),
        Some(ShutdownReason::IdleTimeout)
    );

    // 4. Abnormal server exit still cancels watchdogs and removes .lanpipe-staging/ (NFR-6)
    let err_drop_tmp = tempfile::tempdir().expect("tempdir");
    let err_staging = err_drop_tmp.path().join(".lanpipe-staging");
    std::fs::create_dir_all(&err_staging).expect("create error-path staging");
    std::fs::write(err_staging.join("orphan.part"), b"partial").expect("write orphan");

    let cli = Cli::try_parse_from([
        "lanpipe",
        "--bind",
        "127.0.0.1",
        "--drop",
        err_drop_tmp.path().to_str().unwrap(),
        "--ttl",
        "1h",
    ])
    .expect("valid cli");
    let err_state = AppState::new(cli.resolve_config(true).unwrap()).unwrap();
    err_state
        .lifecycle
        .spawn_watchdogs(err_state.config.ttl, None);

    let failing_task = tokio::spawn(async {
        Err::<(), std::io::Error>(std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            "simulated listener failure",
        ))
    });
    let err_outcome = await_server_and_cleanup(failing_task, &err_state).await;
    assert!(err_outcome.is_err(), "server error must still propagate");
    assert!(
        err_state.lifecycle.cancel_token().is_cancelled(),
        "background watchdogs must be cancelled on server failure"
    );
    assert!(
        !err_staging.exists(),
        ".lanpipe-staging must be cleaned even when server exits with an error"
    );

    // 5. Normal TTL exit preserves ShutdownReason::TtlExpired through await_server_and_cleanup
    let ttl_server = TestServer::start(&["--ttl", "100ms"], true).await;
    ttl_server
        .state
        .lifecycle
        .spawn_watchdogs(ttl_server.state.config.ttl, None);
    let ok_outcome = await_server_and_cleanup(ttl_server.handle, &ttl_server.state).await;
    assert!(ok_outcome.is_ok());
    assert_eq!(
        ttl_server.state.lifecycle.shutdown_reason(),
        Some(ShutdownReason::TtlExpired)
    );
}

#[test]
fn cli_binary_writes_zero_bytes_to_stdout_and_enforces_exit_codes() {
    let bin = env!("CARGO_BIN_EXE_lanpipe");

    // Quiet mode: single join URL on stderr, zero bytes on stdout, exit 0
    let quiet_out = Command::new(bin)
        .args([
            "--bind",
            "127.0.0.1",
            "--port",
            "0",
            "--ttl",
            "250ms",
            "--pad",
            "--quiet",
        ])
        .stdin(Stdio::null())
        .output()
        .expect("run lanpipe --quiet");
    assert_eq!(quiet_out.status.code(), Some(0));
    assert!(
        quiet_out.stdout.is_empty(),
        "stdout must be empty, got: {:?}",
        String::from_utf8_lossy(&quiet_out.stdout)
    );
    let stderr_quiet = String::from_utf8(quiet_out.stderr).expect("utf8 stderr");
    let lines: Vec<&str> = stderr_quiet.lines().collect();
    assert_eq!(
        lines.len(),
        1,
        "quiet mode must emit exactly 1 line: {stderr_quiet}"
    );
    assert!(lines[0].starts_with("http://127.0.0.1:"));
    assert!(lines[0].contains("/join?t="));

    // Normal mode with QR: zero bytes on stdout, QR + banner on stderr, exit 0
    let qr_out = Command::new(bin)
        .args([
            "--bind",
            "127.0.0.1",
            "--port",
            "0",
            "--ttl",
            "250ms",
            "--pad",
        ])
        .stdin(Stdio::null())
        .output()
        .expect("run lanpipe with qr");
    assert_eq!(qr_out.status.code(), Some(0));
    assert!(
        qr_out.stdout.is_empty(),
        "stdout must be empty, got: {:?}",
        String::from_utf8_lossy(&qr_out.stdout)
    );
    let stderr_qr = String::from_utf8(qr_out.stderr).expect("utf8 stderr");
    assert!(stderr_qr.contains("Join URL:"));
    assert!(stderr_qr.contains('▀') || stderr_qr.contains('▄') || stderr_qr.contains('█'));

    // --tls starts HTTPS server with https:// join URL and zero stdout bytes
    let tls_out = Command::new(bin)
        .args([
            "--bind",
            "127.0.0.1",
            "--port",
            "0",
            "--ttl",
            "250ms",
            "--tls",
            "--pad",
            "--quiet",
        ])
        .stdin(Stdio::null())
        .output()
        .expect("run lanpipe --tls");
    assert_eq!(tls_out.status.code(), Some(0));
    assert!(tls_out.stdout.is_empty());
    let tls_stderr = String::from_utf8(tls_out.stderr).expect("utf8 stderr");
    let tls_lines: Vec<&str> = tls_stderr.lines().collect();
    assert_eq!(
        tls_lines.len(),
        1,
        "quiet tls mode must emit exactly 1 line: {tls_stderr}"
    );
    assert!(tls_lines[0].starts_with("https://127.0.0.1:"));
    assert!(tls_lines[0].contains("/join?t="));

    // Missing --tls-cert / --tls-key PEM files must fail fast with exit code 1 and zero stdout
    let bad_tls_out = Command::new(bin)
        .args([
            "--bind",
            "127.0.0.1",
            "--port",
            "0",
            "--tls-cert",
            "nonexistent-cert.pem",
            "--tls-key",
            "nonexistent-key.pem",
            "--pad",
        ])
        .stdin(Stdio::null())
        .output()
        .expect("run lanpipe with missing tls files");
    assert_eq!(bad_tls_out.status.code(), Some(1));
    assert!(bad_tls_out.stdout.is_empty());
    let bad_tls_stderr = String::from_utf8(bad_tls_out.stderr).expect("utf8 stderr");
    assert!(!bad_tls_stderr.trim().is_empty());

    // Invalid CLI flag combinations must exit with code 2 and zero stdout
    for bad_args in [
        vec!["--read-only", "--drop", "."],
        vec!["recv", "--read-only"],
        vec!["--proxy", "api=10.0.0.5:8080"],
    ] {
        let out = Command::new(bin)
            .args(&bad_args)
            .stdin(Stdio::null())
            .output()
            .expect("run invalid cli");
        assert_eq!(
            out.status.code(),
            Some(2),
            "expected exit code 2 for args {bad_args:?}"
        );
        assert!(out.stdout.is_empty());
    }
}

#[tokio::test]
async fn fetch_metadata_blocks_cross_site_mutations_and_allows_safe_or_same_origin() {
    let server = TestServer::start(&[], true).await;
    let client = no_redirect_client();
    let cookie = join_and_get_cookie(&client, &server, "Windows Chrome/130.0").await;

    // Mutating request with no Origin and Sec-Fetch-Site: cross-site -> 403 FORBIDDEN_ORIGIN
    let blocked = client
        .post(format!("{}/api/uploads", server.base_url()))
        .header(COOKIE, &cookie)
        .header("Sec-Fetch-Site", "cross-site")
        .send()
        .await
        .expect("cross-site POST");
    assert_eq!(blocked.status(), StatusCode::FORBIDDEN);
    let blocked_json: Value = blocked.json().await.expect("json error");
    assert_eq!(blocked_json["error"]["code"], "FORBIDDEN_ORIGIN");

    // Mutating request with Sec-Fetch-Site: same-origin -> not blocked by Fetch Metadata
    let same_origin = client
        .post(format!("{}/api/uploads", server.base_url()))
        .header(COOKIE, &cookie)
        .header("Sec-Fetch-Site", "same-origin")
        .send()
        .await
        .expect("same-origin POST");
    assert_ne!(same_origin.status(), StatusCode::FORBIDDEN);

    // Safe GET request with Sec-Fetch-Site: cross-site -> allowed
    let get_cross = client
        .get(format!("{}/api/session", server.base_url()))
        .header(COOKIE, &cookie)
        .header("Sec-Fetch-Site", "cross-site")
        .send()
        .await
        .expect("cross-site GET");
    assert_eq!(get_cross.status(), StatusCode::OK);

    server.shutdown().await;
}

#[tokio::test]
async fn join_endpoint_throttles_repeated_invalid_attempts_per_ip() {
    let server = TestServer::start(&[], true).await;
    let client = no_redirect_client();
    let bad_url = format!("{}/join?t=definitely-invalid", server.base_url());

    for attempt in 0..10 {
        let resp = client.get(&bad_url).send().await.expect("bad join");
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "attempt {attempt} should return 401"
        );
    }

    let throttled = client.get(&bad_url).send().await.expect("throttled join");
    assert_eq!(throttled.status(), StatusCode::TOO_MANY_REQUESTS);
    let retry_after: u64 = throttled
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .expect("Retry-After header")
        .parse()
        .expect("numeric Retry-After");
    assert!(
        (1..=60).contains(&retry_after),
        "expected Retry-After in 1..=60, got {retry_after}"
    );
    let body = throttled.text().await.expect("429 html body");
    assert!(body.contains("Too many attempts"));

    // Valid token is also blocked while the IP limiter window is active.
    let valid_url = format!(
        "{}/join?t={}",
        server.base_url(),
        server.state.auth.join_token()
    );
    let valid_blocked = client
        .get(&valid_url)
        .send()
        .await
        .expect("valid join while limited");
    assert_eq!(valid_blocked.status(), StatusCode::TOO_MANY_REQUESTS);

    server.shutdown().await;
}

#[tokio::test]
async fn origin_and_fetch_site_reject_duplicate_origins_and_cross_site_ws_upgrades() {
    let server = TestServer::start(&[], true).await;
    let client = no_redirect_client();
    let cookie = join_and_get_cookie(&client, &server, "Windows Chrome/130.0").await;

    // Duplicate Origin headers must be rejected with 403.
    let mut dup_headers = reqwest::header::HeaderMap::new();
    dup_headers.insert(COOKIE, cookie.parse().unwrap());
    dup_headers.append(ORIGIN, server.base_url().parse().unwrap());
    dup_headers.append(ORIGIN, server.base_url().parse().unwrap());
    let dup_origin = client
        .post(format!("{}/api/uploads", server.base_url()))
        .headers(dup_headers)
        .send()
        .await
        .expect("duplicate Origin POST");
    assert_eq!(dup_origin.status(), StatusCode::FORBIDDEN);

    // Sec-Fetch-Site: same-site and cross-site must be rejected on mutating requests and /ws upgrades.
    for site in ["same-site", "cross-site"] {
        let mut_resp = client
            .post(format!("{}/api/uploads", server.base_url()))
            .header(COOKIE, &cookie)
            .header("Sec-Fetch-Site", site)
            .send()
            .await
            .expect("fetch-site mutation");
        assert_eq!(
            mut_resp.status(),
            StatusCode::FORBIDDEN,
            "expected 403 for Sec-Fetch-Site: {site}"
        );

        let mut ws_req = format!("ws://{}/ws", server.addr)
            .into_client_request()
            .expect("ws req");
        ws_req
            .headers_mut()
            .insert("Cookie", cookie.parse().unwrap());
        ws_req
            .headers_mut()
            .insert("Origin", server.base_url().parse().unwrap());
        ws_req
            .headers_mut()
            .insert("Sec-Fetch-Site", site.parse().unwrap());
        let err = tokio_tungstenite::connect_async(ws_req)
            .await
            .expect_err("expected ws rejection");
        match err {
            tokio_tungstenite::tungstenite::Error::Http(resp) => {
                assert_eq!(resp.status(), StatusCode::FORBIDDEN);
            }
            other => panic!("expected HTTP 403 for ws Sec-Fetch-Site={site}, got {other:?}"),
        }
    }

    // POST /api/receive must return strictly 401 UNAUTHORIZED when unauthenticated (SEC-1) and 404 when not in recv mode.
    let unauth_recv = client
        .post(format!("{}/api/receive", server.base_url()))
        .body(b"hello".to_vec())
        .send()
        .await
        .expect("unauth receive");
    assert_eq!(unauth_recv.status(), StatusCode::UNAUTHORIZED);
    let unauth_body: Value = unauth_recv.json().await.expect("401 json");
    assert_eq!(unauth_body["error"]["code"], "UNAUTHORIZED");

    // Sec-Fetch-Site allowlist must reject comma-combined values on mutating requests.
    let combined_site = client
        .post(format!("{}/api/receive", server.base_url()))
        .header(COOKIE, &cookie)
        .header("Sec-Fetch-Site", "same-origin, cross-site")
        .body(b"hello".to_vec())
        .send()
        .await
        .expect("combined sec-fetch-site");
    assert_eq!(combined_site.status(), StatusCode::FORBIDDEN);

    let wrong_mode_recv = client
        .post(format!("{}/api/receive", server.base_url()))
        .header(COOKIE, &cookie)
        .body(b"hello".to_vec())
        .send()
        .await
        .expect("wrong mode receive");
    assert_eq!(wrong_mode_recv.status(), StatusCode::NOT_FOUND);

    server.shutdown().await;
}

#[tokio::test]
async fn join_failure_limiter_clears_after_valid_handshake_and_no_qr_suppresses_blocks() {
    let server = TestServer::start(&[], true).await;
    let client = no_redirect_client();

    // Fail 6 times (below block threshold of 10), then succeed -> counter resets.
    for _ in 0..6 {
        let bad = client
            .get(format!("{}/join?t=wrong", server.base_url()))
            .send()
            .await
            .unwrap();
        assert_eq!(bad.status(), StatusCode::UNAUTHORIZED);
    }
    let ok = client
        .get(format!(
            "{}/join?t={}",
            server.base_url(),
            server.state.auth.join_token()
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::SEE_OTHER);

    // After reset, 6 more invalid attempts (total 12 >= 10 threshold) must still return 401 (not 429).
    for _ in 0..6 {
        let bad = client
            .get(format!("{}/join?t=wrong", server.base_url()))
            .send()
            .await
            .unwrap();
        assert_eq!(bad.status(), StatusCode::UNAUTHORIZED);
    }
    server.shutdown().await;

    // --no-qr banner omits QR half-block characters on stderr.
    let cli = Cli::try_parse_from(["lanpipe", "--no-qr", "--bind", "127.0.0.1"]).unwrap();
    let cfg = cli.resolve_config(true).unwrap();
    assert!(cfg.no_qr);
    let info = lanpipe::net::qr::StartupBannerInfo::from_session(
        &cfg,
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        None,
        49152,
        "http://127.0.0.1:49152/join?t=tok",
        1,
    );
    let mut rendered_buf = Vec::new();
    lanpipe::net::qr::write_startup_banner(&mut rendered_buf, &info).unwrap();
    let rendered = String::from_utf8(rendered_buf).unwrap();
    assert!(!rendered.contains('█'));
    assert!(!rendered.contains('▀'));
    assert!(!rendered.contains('▄'));
}
