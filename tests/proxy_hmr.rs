#![forbid(unsafe_code)]

use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, Method, Uri, header};
use axum::response::{IntoResponse, Json};
use axum::routing::any;
use axum_server::Handle;
use clap::Parser;
use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use reqwest::header::{ACCEPT, COOKIE, LOCATION, ORIGIN, SET_COOKIE, USER_AGENT};
use reqwest::{Client, StatusCode};
use rustls::DigitallySignedStruct;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use tokio_tungstenite::Connector;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::StatusCode as WsStatusCode;

use lanpipe::cli::Cli;
use lanpipe::lifecycle::ShutdownReason;
use lanpipe::proxy::{spawn_proxy_health_poller, spawn_proxy_listeners};
use lanpipe::server::tls::{build_tls_config, generate_ephemeral_self_signed_pem};
use lanpipe::server::{bind_tcp_listener, build_router, spawn_workspace_server_with_tls};
use lanpipe::state::AppState;

#[derive(Clone, Default)]
struct WsObservedHeaders {
    host: Option<String>,
    cookie: Option<String>,
}

#[derive(Clone, Default)]
struct MockUpstreamState {
    hit_count: Arc<AtomicUsize>,
    last_ws_headers: Arc<Mutex<Option<WsObservedHeaders>>>,
}

struct MockUpstream {
    port: u16,
    state: MockUpstreamState,
    handle: Handle<SocketAddr>,
    task: JoinHandle<std::io::Result<()>>,
}

impl MockUpstream {
    async fn start_ephemeral() -> Self {
        let listener =
            TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).expect("bind");
        Self::start_on_listener(listener, MockUpstreamState::default()).await
    }

    async fn start_on_port(port: u16, state: MockUpstreamState) -> Self {
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
        let mut last_err = None;
        for _ in 0..40 {
            match TcpListener::bind(addr) {
                Ok(listener) => return Self::start_on_listener(listener, state).await,
                Err(err) => {
                    last_err = Some(err);
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            }
        }
        panic!("failed to rebind mock upstream on {addr}: {last_err:?}");
    }

    async fn start_on_listener(listener: TcpListener, state: MockUpstreamState) -> Self {
        let port = listener.local_addr().expect("local addr").port();
        listener.set_nonblocking(true).expect("nonblocking");
        let handle = Handle::new();

        let app = Router::new()
            .route("/hmr", any(mock_hmr_handler))
            .fallback(any(mock_http_handler))
            .with_state(state.clone());

        let server_handle = handle.clone();
        let task = tokio::spawn(async move {
            axum_server::from_tcp(listener)?
                .handle(server_handle)
                .serve(app.into_make_service())
                .await
        });

        // Wait until the listening socket is accepting connections cleanly.
        let mut ready = false;
        for _ in 0..40 {
            if tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port))
                .await
                .is_ok()
            {
                ready = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(ready, "mock upstream on port {port} did not become ready");

        Self {
            port,
            state,
            handle,
            task,
        }
    }

    async fn stop(self) {
        self.handle.shutdown();
        let _ = tokio::time::timeout(Duration::from_secs(2), self.task).await;
    }
}

async fn mock_http_handler(
    State(state): State<MockUpstreamState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> impl IntoResponse {
    state.hit_count.fetch_add(1, Ordering::SeqCst);
    let get_hdr = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    };
    let cookies: Vec<String> = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .map(str::to_owned)
        .collect();

    Json(json!({
        "method": method.as_str(),
        "uri": uri.to_string(),
        "host": get_hdr("host"),
        "x_forwarded_host": get_hdr("x-forwarded-host"),
        "x_forwarded_proto": get_hdr("x-forwarded-proto"),
        "x_forwarded_for": get_hdr("x-forwarded-for"),
        "forwarded": get_hdr("forwarded"),
        "cookies": cookies,
    }))
}

async fn mock_hmr_handler(
    State(state): State<MockUpstreamState>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    state.hit_count.fetch_add(1, Ordering::SeqCst);
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let cookie = headers
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    *state.last_ws_headers.lock() = Some(WsObservedHeaders { host, cookie });

    ws.on_upgrade(|mut socket: WebSocket| async move {
        while let Some(Ok(msg)) = socket.recv().await {
            match msg {
                Message::Text(text) => {
                    if socket.send(Message::Text(text)).await.is_err() {
                        break;
                    }
                }
                Message::Binary(bin) => {
                    if socket.send(Message::Binary(bin)).await.is_err() {
                        break;
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
    })
}

struct TestProxyHarness {
    workspace_addr: SocketAddr,
    proxy_port: u16,
    state: Arc<AppState>,
    workspace_task: JoinHandle<std::io::Result<()>>,
    proxy_tasks: Vec<JoinHandle<std::io::Result<()>>>,
}

impl TestProxyHarness {
    async fn start(args: &[&str]) -> Self {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

        let mut full_args = vec!["lanpipe", "--bind", "127.0.0.1", "--port", "0"];
        full_args.extend_from_slice(args);
        let cli = Cli::try_parse_from(full_args).expect("valid CLI args");
        let config = cli.resolve_config(true).expect("valid session config");
        let state = AppState::new(config).expect("create AppState");

        let (listener, local_addr) =
            bind_tcp_listener(state.config.bind_ip, 0).expect("bind workspace");
        let candidate_ips = vec![IpAddr::V4(Ipv4Addr::LOCALHOST)];
        let tls_config = build_tls_config(&state.config, &candidate_ips, None)
            .await
            .expect("build tls config");

        let proxy_tasks = spawn_proxy_listeners(Arc::clone(&state), tls_config.clone())
            .await
            .expect("spawn proxy listeners");
        let proxy_port = state.proxies.read()[0].lan_port;

        let router = build_router(Arc::clone(&state));
        let (workspace_addr, workspace_task) =
            spawn_workspace_server_with_tls(listener, router, Arc::clone(&state), tls_config)
                .expect("spawn workspace server");
        assert_eq!(workspace_addr, local_addr);

        Self {
            workspace_addr,
            proxy_port,
            state,
            workspace_task,
            proxy_tasks,
        }
    }

    fn workspace_url(&self) -> String {
        let scheme = if self.state.config.tls {
            "https"
        } else {
            "http"
        };
        format!("{scheme}://{}", self.workspace_addr)
    }

    fn proxy_url(&self) -> String {
        let scheme = if self.state.config.tls {
            "https"
        } else {
            "http"
        };
        format!("{scheme}://127.0.0.1:{}", self.proxy_port)
    }

    fn ws_workspace_url(&self) -> String {
        let scheme = if self.state.config.tls { "wss" } else { "ws" };
        format!("{scheme}://{}/ws", self.workspace_addr)
    }

    fn ws_proxy_hmr_url(&self) -> String {
        let scheme = if self.state.config.tls { "wss" } else { "ws" };
        format!("{scheme}://127.0.0.1:{}/hmr", self.proxy_port)
    }

    async fn shutdown(self) {
        self.state
            .lifecycle
            .initiate_shutdown(ShutdownReason::HostSignal);
        let _ = tokio::time::timeout(Duration::from_secs(2), self.workspace_task).await;
        for task in self.proxy_tasks {
            let _ = tokio::time::timeout(Duration::from_secs(2), task).await;
        }
    }
}

fn no_redirect_client(tls: bool) -> Client {
    let mut builder = Client::builder().redirect(reqwest::redirect::Policy::none());
    if tls {
        builder = builder.danger_accept_invalid_certs(true);
    }
    builder.build().expect("build reqwest client")
}

async fn join_cookie_and_set_cookie_header(
    client: &Client,
    harness: &TestProxyHarness,
) -> (String, String) {
    let join_url = format!(
        "{}/join?t={}",
        harness.workspace_url(),
        harness.state.auth.join_token()
    );
    let resp = client
        .get(&join_url)
        .header(USER_AGENT, "lanpipe-proxy-test/1.0")
        .send()
        .await
        .expect("join request");
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        resp.headers().get(LOCATION).and_then(|v| v.to_str().ok()),
        Some("/")
    );
    let raw_set_cookie = resp
        .headers()
        .get(SET_COOKIE)
        .expect("Set-Cookie present")
        .to_str()
        .expect("utf8 Set-Cookie")
        .to_owned();
    let pair = raw_set_cookie
        .split(';')
        .next()
        .expect("cookie key=value")
        .to_owned();
    (pair, raw_set_cookie)
}

#[derive(Debug)]
struct AcceptAnyTestCertVerifier;

impl ServerCertVerifier for AcceptAnyTestCertVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        rustls::crypto::aws_lc_rs::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

fn insecure_test_wss_connector() -> Connector {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("default protocol versions")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptAnyTestCertVerifier))
        .with_no_client_auth();
    Connector::Rustls(Arc::new(config))
}

#[tokio::test]
async fn proxy_rejects_unauthenticated_http_and_ws_without_hitting_upstream() {
    let upstream = MockUpstream::start_ephemeral().await;
    let proxy_arg = format!("web={}", upstream.port);
    let harness = TestProxyHarness::start(&["--proxy", &proxy_arg]).await;
    let client = no_redirect_client(false);

    // 1. Unauthenticated JSON/API client -> 401 JSON
    let json_resp = client
        .get(format!("{}/api/data", harness.proxy_url()))
        .header(ACCEPT, "application/json")
        .send()
        .await
        .expect("unauth json proxy request");
    assert_eq!(json_resp.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        json_resp
            .headers()
            .get("x-content-type-options")
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    let json_body: Value = json_resp.json().await.expect("401 json");
    assert_eq!(json_body["error"]["code"], "UNAUTHORIZED");

    // 2. Unauthenticated browser navigation (`Accept: text/html`) -> 401 HTML + security headers
    let html_resp = client
        .get(format!("{}/", harness.proxy_url()))
        .header(ACCEPT, "text/html,application/xhtml+xml")
        .send()
        .await
        .expect("unauth html proxy request");
    assert_eq!(html_resp.status(), StatusCode::UNAUTHORIZED);
    assert!(html_resp.headers().get("content-security-policy").is_some());
    assert!(html_resp.text().await.expect("html body").contains("QR"));

    // 3. Unauthenticated WebSocket upgrade -> 401 before touching upstream
    let ws_req = harness
        .ws_proxy_hmr_url()
        .into_client_request()
        .expect("ws req");
    let ws_err = tokio_tungstenite::connect_async(ws_req)
        .await
        .expect_err("unauthenticated proxy ws must fail");
    match ws_err {
        tokio_tungstenite::tungstenite::Error::Http(resp) => {
            assert_eq!(resp.status(), WsStatusCode::UNAUTHORIZED);
        }
        other => panic!("expected HTTP 401 rejection, got: {other:?}"),
    }

    assert_eq!(
        upstream.state.hit_count.load(Ordering::SeqCst),
        0,
        "upstream must receive zero requests when proxy auth fails"
    );

    harness.shutdown().await;
    upstream.stop().await;
}

#[tokio::test]
async fn authenticated_proxy_rewrites_host_strips_lanpipe_sid_and_forwards_paths() {
    let upstream = MockUpstream::start_ephemeral().await;
    let proxy_arg = format!("web={}", upstream.port);
    let harness = TestProxyHarness::start(&["--proxy", &proxy_arg]).await;
    let client = no_redirect_client(false);
    let (cookie_pair, _) = join_cookie_and_set_cookie_header(&client, &harness).await;

    // Cross-port lanpipe_sid cookie must authenticate proxy requests, preserve app cookies,
    // strip lanpipe_sid before hitting upstream, rewrite Host -> localhost:<upstream_port>,
    // override spoofed forwarding headers (`CR-P1-001`), forward root-relative paths + query
    // strings intact, and avoid injecting workspace CSP.
    let forwarded = client
        .get(format!(
            "{}/assets/app.js?v=1&hmr=true",
            harness.proxy_url()
        ))
        .header(
            COOKIE,
            format!("app_session=abc123; {cookie_pair}; theme=dark"),
        )
        .header(ORIGIN, harness.proxy_url())
        .header("X-Forwarded-Host", "evil.example")
        .header("X-Forwarded-Proto", "https")
        .header("X-Forwarded-For", "10.99.99.99")
        .header(
            "Forwarded",
            "for=10.99.99.99;host=\"evil.example\";proto=https",
        )
        .send()
        .await
        .expect("authenticated proxy request");
    assert_eq!(forwarded.status(), StatusCode::OK);
    assert!(
        forwarded.headers().get("content-security-policy").is_none(),
        "workspace CSP must not break proxied dev-server scripts/styles"
    );

    let echoed: Value = forwarded.json().await.expect("upstream echo json");
    assert_eq!(echoed["method"], "GET");
    assert_eq!(echoed["uri"], "/assets/app.js?v=1&hmr=true");
    assert_eq!(echoed["host"], format!("localhost:{}", upstream.port));
    assert_eq!(
        echoed["x_forwarded_host"],
        format!("127.0.0.1:{}", harness.proxy_port)
    );
    assert_eq!(echoed["x_forwarded_proto"], "http");
    assert_eq!(echoed["x_forwarded_for"], "127.0.0.1");
    let fwd_hdr = echoed["forwarded"]
        .as_str()
        .expect("forwarded header present");
    assert!(
        !fwd_hdr.contains("10.99.99.99") && !fwd_hdr.contains("evil.example"),
        "spoofed Forwarded header must be stripped, got: {fwd_hdr}"
    );
    let upstream_cookies = echoed["cookies"].as_array().expect("cookies array");
    assert_eq!(upstream_cookies.len(), 1);
    let combined_cookie = upstream_cookies[0].as_str().expect("cookie str");
    assert!(combined_cookie.contains("app_session=abc123"));
    assert!(combined_cookie.contains("theme=dark"));
    assert!(
        !combined_cookie.contains("lanpipe_sid"),
        "lanpipe_sid session cookie must NEVER be leaked upstream"
    );

    // Cross-origin request from an untrusted site is rejected by Origin policy (403).
    let evil = client
        .post(format!("{}/api/action", harness.proxy_url()))
        .header(COOKIE, &cookie_pair)
        .header(ORIGIN, "http://evil.example")
        .send()
        .await
        .expect("evil origin request");
    assert_eq!(evil.status(), StatusCode::FORBIDDEN);
    let evil_json: Value = evil.json().await.expect("403 json");
    assert_eq!(evil_json["error"]["code"], "FORBIDDEN_ORIGIN");

    harness.shutdown().await;
    upstream.stop().await;
}

#[tokio::test]
async fn proxy_tunnels_bidirectional_websocket_hmr_frames() {
    let upstream = MockUpstream::start_ephemeral().await;
    let proxy_arg = format!("vite={}", upstream.port);
    let harness = TestProxyHarness::start(&["--proxy", &proxy_arg]).await;
    let client = no_redirect_client(false);
    let (cookie_pair, _) = join_cookie_and_set_cookie_header(&client, &harness).await;

    let mut req = harness
        .ws_proxy_hmr_url()
        .into_client_request()
        .expect("ws req");
    req.headers_mut().insert(
        "Cookie",
        format!("{cookie_pair}; hmr_token=ok")
            .parse()
            .expect("cookie"),
    );
    req.headers_mut()
        .insert("Origin", harness.proxy_url().parse().expect("origin"));

    let (mut ws, _) = tokio_tungstenite::connect_async(req)
        .await
        .expect("authenticated HMR WS upgrade must succeed");

    ws.send(WsMessage::Text(
        "{\"type\":\"update\",\"path\":\"/src/App.tsx\"}".into(),
    ))
    .await
    .expect("send text frame");
    let echoed_text = tokio::time::timeout(Duration::from_secs(3), ws.next())
        .await
        .expect("ws text timeout")
        .expect("ws open")
        .expect("ws text frame");
    assert_eq!(
        echoed_text,
        WsMessage::Text("{\"type\":\"update\",\"path\":\"/src/App.tsx\"}".into())
    );

    ws.send(WsMessage::Binary(vec![1_u8, 2, 3, 4].into()))
        .await
        .expect("send binary frame");
    let echoed_bin = tokio::time::timeout(Duration::from_secs(3), ws.next())
        .await
        .expect("ws binary timeout")
        .expect("ws open")
        .expect("ws bin frame");
    assert_eq!(echoed_bin, WsMessage::Binary(vec![1_u8, 2, 3, 4].into()));

    let observed = upstream
        .state
        .last_ws_headers
        .lock()
        .clone()
        .expect("ws headers observed");
    assert_eq!(
        observed.host.as_deref(),
        Some(format!("localhost:{}", upstream.port).as_str())
    );
    assert_eq!(observed.cookie.as_deref(), Some("hmr_token=ok"));

    let _ = ws.close(None).await;
    harness.shutdown().await;
    upstream.stop().await;
}

#[tokio::test]
async fn proxy_health_poller_broadcasts_online_offline_transitions_on_ws() {
    let upstream = MockUpstream::start_ephemeral().await;
    let upstream_port = upstream.port;
    let upstream_state = upstream.state.clone();
    let proxy_arg = format!("web={upstream_port}");
    let harness = TestProxyHarness::start(&["--proxy", &proxy_arg]).await;
    spawn_proxy_health_poller(Arc::clone(&harness.state), Duration::from_millis(80));

    let client = no_redirect_client(false);
    let (cookie_pair, _) = join_cookie_and_set_cookie_header(&client, &harness).await;

    let mut ws_req = harness
        .ws_workspace_url()
        .into_client_request()
        .expect("ws req");
    ws_req
        .headers_mut()
        .insert("Cookie", cookie_pair.parse().expect("cookie"));
    ws_req
        .headers_mut()
        .insert("Origin", harness.workspace_url().parse().expect("origin"));

    let (mut ws, _) = tokio_tungstenite::connect_async(ws_req)
        .await
        .expect("workspace ws connect");

    // Helper to wait for the next proxy_health WS frame matching expected `online` value.
    async fn wait_proxy_health(
        ws: &mut tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        expected_port: u16,
        expected_online: bool,
    ) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            let frame = tokio::time::timeout(remaining, ws.next())
                .await
                .expect("proxy_health WS timeout")
                .expect("ws stream open")
                .expect("ws msg");
            if let WsMessage::Text(text) = frame {
                let parsed: Value = serde_json::from_str(&text).expect("json frame");
                if parsed["type"] == "proxy_health"
                    && parsed["payload"]["lan_port"] == expected_port
                {
                    assert_eq!(parsed["payload"]["name"], "web");
                    if parsed["payload"]["online"] == expected_online {
                        return;
                    }
                }
            }
        }
    }

    // Stop mock upstream -> workspace /ws must emit proxy_health(online: false).
    upstream.stop().await;
    wait_proxy_health(&mut ws, harness.proxy_port, false).await;
    assert!(!harness.state.proxies.read()[0].online);

    // Restart mock upstream on the same port -> /ws must emit proxy_health(online: true).
    let restarted = MockUpstream::start_on_port(upstream_port, upstream_state).await;
    wait_proxy_health(&mut ws, harness.proxy_port, true).await;
    assert!(harness.state.proxies.read()[0].online);

    let _ = ws.close(None).await;
    harness.shutdown().await;
    restarted.stop().await;
}

#[tokio::test]
async fn ephemeral_tls_serves_https_and_wss_with_secure_cookie_and_forwarded_proto() {
    let upstream = MockUpstream::start_ephemeral().await;
    let proxy_arg = format!("app={}", upstream.port);
    let harness = TestProxyHarness::start(&["--tls", "--proxy", &proxy_arg]).await;
    let client = no_redirect_client(true);

    let (cookie_pair, raw_set_cookie) = join_cookie_and_set_cookie_header(&client, &harness).await;
    assert!(
        raw_set_cookie.contains("; Secure"),
        "--tls must emit Secure session cookie, got: {raw_set_cookie}"
    );

    let sess_resp: Value = client
        .get(format!("{}/api/session", harness.workspace_url()))
        .header(COOKIE, &cookie_pair)
        .send()
        .await
        .expect("https session manifest")
        .json()
        .await
        .expect("json manifest");
    assert_eq!(sess_resp["tls"], true);
    assert_eq!(sess_resp["primary_tab"], "proxy");

    let proxy_resp: Value = client
        .get(format!("{}/ping", harness.proxy_url()))
        .header(COOKIE, &cookie_pair)
        .send()
        .await
        .expect("https proxy get")
        .json()
        .await
        .expect("proxy echo");
    assert_eq!(proxy_resp["x_forwarded_proto"], "https");

    // Verify WSS tunneling over TLS through the proxy listener.
    let mut wss_req = harness
        .ws_proxy_hmr_url()
        .into_client_request()
        .expect("wss req");
    wss_req
        .headers_mut()
        .insert("Cookie", cookie_pair.parse().expect("cookie"));
    wss_req
        .headers_mut()
        .insert("Origin", harness.proxy_url().parse().expect("origin"));

    let (mut wss, _) = tokio_tungstenite::connect_async_tls_with_config(
        wss_req,
        None,
        false,
        Some(insecure_test_wss_connector()),
    )
    .await
    .expect("WSS connection over --tls proxy must succeed");

    wss.send(WsMessage::Text("tls-hmr-ping".into()))
        .await
        .expect("send wss frame");
    let reply = tokio::time::timeout(Duration::from_secs(3), wss.next())
        .await
        .expect("wss reply timeout")
        .expect("wss open")
        .expect("wss frame");
    assert_eq!(reply, WsMessage::Text("tls-hmr-ping".into()));

    let _ = wss.close(None).await;
    harness.shutdown().await;
    upstream.stop().await;
}

#[tokio::test]
async fn custom_tls_cert_and_key_files_load_and_missing_files_fail() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let dir = tempfile::tempdir().expect("tempdir");
    let cert_path = dir.path().join("custom-cert.pem");
    let key_path = dir.path().join("custom-key.pem");

    let generated =
        generate_ephemeral_self_signed_pem(&[IpAddr::V4(Ipv4Addr::LOCALHOST)], None).expect("gen");
    std::fs::write(&cert_path, &generated.cert_pem).expect("write cert");
    std::fs::write(&key_path, generated.key_pem.as_slice()).expect("write key");

    let cli = Cli::try_parse_from([
        "lanpipe",
        "--bind",
        "127.0.0.1",
        "--port",
        "0",
        "--tls-cert",
        cert_path.to_str().unwrap(),
        "--tls-key",
        key_path.to_str().unwrap(),
    ])
    .expect("valid custom tls CLI");
    let cfg = cli.resolve_config(true).expect("resolve config");
    let state = AppState::new(cfg).expect("create state");
    let tls_config = build_tls_config(&state.config, &[IpAddr::V4(Ipv4Addr::LOCALHOST)], None)
        .await
        .expect("load custom pem")
        .expect("tls config present");

    let (listener, local_addr) =
        bind_tcp_listener(state.config.bind_ip, 0).expect("bind workspace");
    let router = build_router(Arc::clone(&state));
    let (_, server_task) =
        spawn_workspace_server_with_tls(listener, router, Arc::clone(&state), Some(tls_config))
            .expect("spawn https server");

    let client = no_redirect_client(true);
    let health = client
        .get(format!("https://{local_addr}/healthz"))
        .send()
        .await
        .expect("https healthz");
    assert_eq!(health.status(), StatusCode::OK);

    state
        .lifecycle
        .initiate_shutdown(ShutdownReason::HostSignal);
    let _ = tokio::time::timeout(Duration::from_secs(2), server_task).await;

    // Missing PEM paths must return an Err cleanly.
    let cli_missing = Cli::try_parse_from([
        "lanpipe",
        "--tls-cert",
        dir.path().join("nope-cert.pem").to_str().unwrap(),
        "--tls-key",
        dir.path().join("nope-key.pem").to_str().unwrap(),
    ])
    .expect("parse missing paths");
    let cfg_missing = cli_missing.resolve_config(true).expect("resolve missing");
    let err = build_tls_config(&cfg_missing, &[], None)
        .await
        .expect_err("missing PEM files must return Err");
    assert!(err.to_string().contains("failed to load TLS cert/key"));
}

#[tokio::test]
async fn multiple_offline_proxies_probe_concurrently_and_populate_session_manifest() {
    let closed_ports: Vec<u16> = (0..3)
        .map(|_| {
            let listener = TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
                .expect("bind ephemeral port");
            let port = listener.local_addr().expect("local addr").port();
            drop(listener);
            port
        })
        .collect();

    let p0 = format!("one={}", closed_ports[0]);
    let p1 = format!("two={}", closed_ports[1]);
    let p2 = format!("three={}", closed_ports[2]);

    // Time `spawn_proxy_listeners` directly (excluding AppState/TLS setup) with 5 closed ports
    // so serial probing (>= 500ms at 100ms timeout/port) is unambiguously separated from concurrent probing (~100ms).
    let bench_ports: Vec<u16> = (0..5)
        .map(|_| {
            let listener = TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
                .expect("bind ephemeral port");
            let port = listener.local_addr().expect("local addr").port();
            drop(listener);
            port
        })
        .collect();
    let bench_args: Vec<String> = bench_ports
        .iter()
        .enumerate()
        .map(|(i, p)| format!("p{i}={p}"))
        .collect();
    let mut bench_cli = vec!["lanpipe", "--bind", "127.0.0.1", "--port", "0"];
    for a in &bench_args {
        bench_cli.push("--proxy");
        bench_cli.push(a);
    }
    let bench_state = AppState::new(
        Cli::try_parse_from(bench_cli)
            .expect("valid bench CLI")
            .resolve_config(true)
            .expect("valid bench cfg"),
    )
    .expect("bench state");
    let started = std::time::Instant::now();
    let bench_tasks = spawn_proxy_listeners(Arc::clone(&bench_state), None)
        .await
        .expect("spawn bench proxy listeners");
    let elapsed = started.elapsed();
    bench_state
        .lifecycle
        .initiate_shutdown(lanpipe::lifecycle::ShutdownReason::HostSignal);
    let _ = tokio::time::timeout(
        Duration::from_secs(2),
        futures_util::future::join_all(bench_tasks),
    )
    .await;
    assert!(
        elapsed < Duration::from_millis(450),
        "5 offline proxy startup probes must run concurrently (took {elapsed:?}, serial >= 500ms)"
    );

    let harness = TestProxyHarness::start(&["--proxy", &p0, "--proxy", &p1, "--proxy", &p2]).await;

    let client = no_redirect_client(false);
    let (cookie_pair, _) = join_cookie_and_set_cookie_header(&client, &harness).await;
    let sess: Value = client
        .get(format!("{}/api/session", harness.workspace_url()))
        .header(COOKIE, &cookie_pair)
        .send()
        .await
        .expect("session manifest")
        .json()
        .await
        .expect("json manifest");

    let proxies = sess["proxies"].as_array().expect("proxies array");
    assert_eq!(proxies.len(), 3);

    let mut lan_ports = std::collections::HashSet::new();
    for (idx, expected_name) in ["one", "two", "three"].iter().enumerate() {
        assert_eq!(proxies[idx]["name"], *expected_name);
        assert_eq!(proxies[idx]["upstream_port"], closed_ports[idx]);
        assert_eq!(proxies[idx]["online"], false);
        let lan_port = proxies[idx]["lan_port"].as_u64().expect("lan_port");
        assert!(
            lan_ports.insert(lan_port),
            "each proxy must have a unique port"
        );
    }

    harness.shutdown().await;
}

#[tokio::test]
async fn cross_port_origin_between_proxy_and_workspace_is_rejected() {
    let upstream = MockUpstream::start_ephemeral().await;
    let proxy_arg = format!("app={}", upstream.port);
    let harness = TestProxyHarness::start(&["--proxy", &proxy_arg]).await;
    let client = no_redirect_client(false);
    let (cookie_pair, _) = join_cookie_and_set_cookie_header(&client, &harness).await;

    let workspace_origin = harness.workspace_url();
    let proxy_origin = harness.proxy_url();

    // Workspace API rejects Origin pointing at proxy port.
    let ws_api_bad = client
        .get(format!("{}/api/files", harness.workspace_url()))
        .header(COOKIE, &cookie_pair)
        .header(ORIGIN, &proxy_origin)
        .send()
        .await
        .expect("workspace api with proxy origin");
    assert_eq!(ws_api_bad.status(), StatusCode::FORBIDDEN);

    // Workspace /ws rejects CSWSH Origin pointing at proxy port.
    let mut bad_ws_req = harness.ws_workspace_url().into_client_request().unwrap();
    bad_ws_req
        .headers_mut()
        .insert("Cookie", cookie_pair.parse().unwrap());
    bad_ws_req
        .headers_mut()
        .insert("Origin", proxy_origin.parse().unwrap());
    let ws_err = tokio_tungstenite::connect_async(bad_ws_req)
        .await
        .expect_err("workspace ws must reject proxy origin");
    match ws_err {
        tokio_tungstenite::tungstenite::Error::Http(resp) => {
            assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        }
        other => panic!("expected HTTP 403, got {other:?}"),
    }

    // Proxy rejects Origin pointing at workspace port.
    let proxy_bad = client
        .get(format!("{}/", harness.proxy_url()))
        .header(COOKIE, &cookie_pair)
        .header(ORIGIN, &workspace_origin)
        .send()
        .await
        .expect("proxy with workspace origin");
    assert_eq!(proxy_bad.status(), StatusCode::FORBIDDEN);

    // Same-port origins remain allowed on both listeners.
    let ws_api_ok = client
        .get(format!("{}/api/files", harness.workspace_url()))
        .header(COOKIE, &cookie_pair)
        .header(ORIGIN, &workspace_origin)
        .send()
        .await
        .expect("workspace api with own origin");
    assert_eq!(ws_api_ok.status(), StatusCode::OK);

    let proxy_ok = client
        .get(format!("{}/", harness.proxy_url()))
        .header(COOKIE, &cookie_pair)
        .header(ORIGIN, &proxy_origin)
        .send()
        .await
        .expect("proxy with own origin");
    assert_eq!(proxy_ok.status(), StatusCode::OK);

    upstream.stop().await;
    harness.shutdown().await;
}

#[tokio::test]
async fn proxy_enforces_fetch_site_strips_lanpipe_set_cookie_and_handles_offline_502() {
    let listener =
        TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).expect("bind");
    let port = listener.local_addr().expect("local addr").port();
    let app = Router::new().route(
        "/{*path}",
        any(|headers: HeaderMap| async move {
            let has_hop = headers.contains_key("x-custom-hop");
            let has_keep_alive = headers.contains_key("keep-alive");
            let has_host = headers.contains_key(header::HOST);
            let mut resp = Json(json!({
                "has_hop": has_hop,
                "has_keep_alive": has_keep_alive,
                "has_host": has_host,
            }))
            .into_response();
            resp.headers_mut().append(
                header::SET_COOKIE,
                "lanpipe_sid=evil; Path=/".parse().unwrap(),
            );
            resp.headers_mut()
                .append(header::SET_COOKIE, "app_pref=dark; Path=/".parse().unwrap());
            resp
        }),
    );
    let handle = Handle::new();
    let task_handle = handle.clone();
    let server_task = tokio::spawn(async move {
        axum_server::from_tcp(listener)
            .expect("from_tcp")
            .handle(task_handle)
            .serve(app.into_make_service())
            .await
    });
    // Wait until the raw mock upstream is accepting TCP connections.
    let ready_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < ready_deadline {
        if tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_ok()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let proxy_arg = format!("web={port}");
    let harness = TestProxyHarness::start(&["--proxy", &proxy_arg, "--read-only"]).await;
    let client = no_redirect_client(false);
    let (cookie_pair, _) = join_cookie_and_set_cookie_header(&client, &harness).await;

    // Sec-Fetch-Site: cross-site and same-site rejected on proxy mutations.
    for site in ["cross-site", "same-site"] {
        let resp = client
            .post(format!("{}/api/data", harness.proxy_url()))
            .header(COOKIE, &cookie_pair)
            .header("Sec-Fetch-Site", site)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    // --read-only allows proxy mutations, strips Connection-nominated hop headers and Keep-Alive
    // while preserving protected headers (Host), and strips Set-Cookie: lanpipe_sid.
    let ok_resp = client
        .post(format!("{}/api/data", harness.proxy_url()))
        .header(COOKIE, &cookie_pair)
        .header("Connection", "host, cookie, X-Custom-Hop")
        .header("Keep-Alive", "timeout=5")
        .header("X-Custom-Hop", "secret")
        .send()
        .await
        .unwrap();
    assert_eq!(ok_resp.status(), StatusCode::OK);
    let set_cookies: Vec<&str> = ok_resp
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect();
    assert!(
        !set_cookies.iter().any(|c| c.starts_with("lanpipe_sid=")),
        "upstream Set-Cookie lanpipe_sid must be stripped: {set_cookies:?}"
    );
    assert!(set_cookies.iter().any(|c| c.starts_with("app_pref=dark")));
    let body: Value = ok_resp.json().await.unwrap();
    assert_eq!(body["has_hop"], false);
    assert_eq!(body["has_keep_alive"], false);
    assert_eq!(body["has_host"], true);

    // Offline upstream returns 502 Bad Gateway without crashing lanpipe.
    handle.graceful_shutdown(Some(Duration::from_millis(200)));
    let _ = tokio::time::timeout(Duration::from_secs(3), server_task).await;
    let offline_resp = client
        .get(format!("{}/api/data", harness.proxy_url()))
        .header(COOKIE, &cookie_pair)
        .send()
        .await
        .unwrap();
    assert_eq!(offline_resp.status(), StatusCode::BAD_GATEWAY);

    harness.shutdown().await;
}
