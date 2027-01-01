use std::io::{Cursor, Read};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use futures_util::{SinkExt, StreamExt};
use reqwest::header::{
    ACCEPT_RANGES, CONTENT_DISPOSITION, CONTENT_RANGE, CONTENT_TYPE, COOKIE, RANGE, SET_COOKIE,
    USER_AGENT,
};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use lanpipe::cli::Cli;
use lanpipe::lifecycle::ShutdownReason;
use lanpipe::server::{bind_tcp_listener, build_router, spawn_workspace_server};
use lanpipe::state::AppState;

struct TestServer {
    addr: SocketAddr,
    state: Arc<AppState>,
    handle: tokio::task::JoinHandle<std::io::Result<()>>,
}

impl TestServer {
    async fn start(args: &[&str]) -> Self {
        let mut full_args = vec!["lanpipe", "--bind", "127.0.0.1", "--port", "0"];
        full_args.extend_from_slice(args);
        let cli = Cli::try_parse_from(full_args).expect("valid test CLI args");
        let config = cli.resolve_config(true).expect("valid session config");
        let state = AppState::new(config).expect("create AppState");

        let (listener, _) =
            bind_tcp_listener(IpAddr::V4(Ipv4Addr::LOCALHOST), 0).expect("bind listener");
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

    fn ws_url(&self) -> String {
        format!("ws://{}/ws", self.addr)
    }

    async fn shutdown(self) {
        self.state
            .lifecycle
            .initiate_shutdown(ShutdownReason::HostSignal);
        let _ = tokio::time::timeout(Duration::from_secs(3), self.handle).await;
    }
}

fn raw_client() -> Client {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("build client")
}

async fn join_cookie(client: &Client, server: &TestServer, ua: &str) -> String {
    let resp = client
        .get(format!(
            "{}/join?t={}",
            server.base_url(),
            server.state.auth.join_token()
        ))
        .header(USER_AGENT, ua)
        .send()
        .await
        .expect("join");
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    resp.headers()
        .get(SET_COOKIE)
        .expect("Set-Cookie")
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned()
}

async fn connect_ws(
    server: &TestServer,
    cookie: &str,
    origin: Option<&str>,
) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>> {
    let mut req = server.ws_url().into_client_request().expect("ws request");
    req.headers_mut()
        .insert("Cookie", cookie.parse().expect("cookie header"));
    if let Some(orig) = origin {
        req.headers_mut()
            .insert("Origin", orig.parse().expect("origin header"));
    }
    let (stream, _) = tokio_tungstenite::connect_async(req)
        .await
        .expect("ws connect");
    stream
}

async fn next_ws_json(
    stream: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
) -> Value {
    let msg = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .expect("ws recv timeout")
        .expect("ws stream open")
        .expect("ws frame ok");
    match msg {
        WsMessage::Text(text) => serde_json::from_str(text.as_str()).expect("valid json ws frame"),
        other => panic!("expected text ws frame, got {other:?}"),
    }
}

#[tokio::test]
async fn files_range_download_206_416_head_and_once_mode() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file_path = dir.path().join("sample data.bin");
    let payload: Vec<u8> = (0..(200 * 1024)).map(|i| (i % 251) as u8).collect();
    std::fs::write(&file_path, &payload).expect("write test payload");

    let server = TestServer::start(&[file_path.to_str().unwrap()]).await;
    let client = raw_client();
    let cookie = join_cookie(&client, &server, "curl/8.0").await;

    // 1. Listing exposes opaque ID and zero host paths
    let list_resp = client
        .get(format!("{}/api/files", server.base_url()))
        .header(COOKIE, &cookie)
        .send()
        .await
        .expect("list files");
    assert_eq!(list_resp.status(), StatusCode::OK);
    let list_json: Value = list_resp.json().await.expect("files json");
    let shared = list_json["shared"].as_array().expect("shared array");
    assert_eq!(shared.len(), 1);
    let file_id = shared[0]["id"].as_str().expect("opaque id").to_owned();
    assert!(file_id.starts_with("r_"));
    assert_eq!(shared[0]["name"], "sample data.bin");
    assert_eq!(shared[0]["kind"], "file");
    assert_eq!(shared[0]["size"], payload.len() as u64);

    // 2. HEAD returns exact length and Accept-Ranges with empty body
    let head = client
        .head(format!("{}/api/files/{file_id}", server.base_url()))
        .header(COOKIE, &cookie)
        .send()
        .await
        .expect("head file");
    assert_eq!(head.status(), StatusCode::OK);
    assert_eq!(
        head.headers()
            .get(ACCEPT_RANGES)
            .and_then(|v| v.to_str().ok()),
        Some("bytes")
    );
    assert!(
        head.headers()
            .get(CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok())
            .unwrap()
            .contains("attachment;")
    );
    assert!(head.bytes().await.unwrap().is_empty());

    // 3. Range: bytes=0-1023 returns 206 Partial Content with exact slice
    let part = client
        .get(format!("{}/api/files/{file_id}", server.base_url()))
        .header(COOKIE, &cookie)
        .header(RANGE, "bytes=0-1023")
        .send()
        .await
        .expect("range request");
    assert_eq!(part.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        part.headers()
            .get(CONTENT_RANGE)
            .and_then(|v| v.to_str().ok()),
        Some(format!("bytes 0-1023/{}", payload.len()).as_str())
    );
    let part_bytes = part.bytes().await.expect("part bytes");
    assert_eq!(part_bytes.as_ref(), &payload[..1024]);

    // 4. Suffix range bytes=-512
    let suffix = client
        .get(format!("{}/api/files/{file_id}", server.base_url()))
        .header(COOKIE, &cookie)
        .header(RANGE, "bytes=-512")
        .send()
        .await
        .expect("suffix range");
    assert_eq!(suffix.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        suffix.bytes().await.unwrap().as_ref(),
        &payload[payload.len() - 512..]
    );

    // 5. Out-of-bounds range returns 416 Range Not Satisfiable
    let oob = client
        .get(format!("{}/api/files/{file_id}", server.base_url()))
        .header(COOKIE, &cookie)
        .header(RANGE, "bytes=999999-1000000")
        .send()
        .await
        .expect("oob range");
    assert_eq!(oob.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(
        oob.headers()
            .get(CONTENT_RANGE)
            .and_then(|v| v.to_str().ok()),
        Some(format!("bytes */{}", payload.len()).as_str())
    );

    // 6. Full download matches byte-for-byte
    let full = client
        .get(format!("{}/api/files/{file_id}", server.base_url()))
        .header(COOKIE, &cookie)
        .send()
        .await
        .expect("full download");
    assert_eq!(full.status(), StatusCode::OK);
    assert_eq!(full.bytes().await.unwrap().as_ref(), payload.as_slice());

    // 7. Unknown/path-like IDs return 404 (SEC-2)
    let missing = client
        .get(format!("{}/api/files/nonexistent", server.base_url()))
        .header(COOKIE, &cookie)
        .send()
        .await
        .expect("missing resource");
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    server.shutdown().await;

    // 8. --once triggers shutdown after first completed GET download (not HEAD)
    let once_server = TestServer::start(&["--once", file_path.to_str().unwrap()]).await;
    let once_cookie = join_cookie(&client, &once_server, "curl/8.0").await;
    let once_list: Value = client
        .get(format!("{}/api/files", once_server.base_url()))
        .header(COOKIE, &once_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let once_id = once_list["shared"][0]["id"].as_str().unwrap();

    let once_head = client
        .head(format!("{}/api/files/{once_id}", once_server.base_url()))
        .header(COOKIE, &once_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(once_head.status(), StatusCode::OK);
    assert!(once_server.state.lifecycle.shutdown_reason().is_none());

    let once_get = client
        .get(format!("{}/api/files/{once_id}", once_server.base_url()))
        .header(COOKIE, &once_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(once_get.status(), StatusCode::OK);
    assert_eq!(once_get.bytes().await.unwrap().len(), payload.len());

    tokio::time::timeout(Duration::from_secs(3), once_server.handle)
        .await
        .expect("--once server shuts down")
        .expect("join ok")
        .expect("server ok");
    assert_eq!(
        once_server.state.lifecycle.shutdown_reason(),
        Some(ShutdownReason::OnceComplete)
    );
}

#[tokio::test]
async fn streaming_directory_zip_extracts_cleanly_and_excludes_escaping_symlinks() {
    let parent = tempfile::tempdir().expect("parent tempdir");
    let outside_secret = parent.path().join("outside-secret.txt");
    std::fs::write(&outside_secret, b"TOP_SECRET_DO_NOT_LEAK").expect("write secret");

    let shared_dir = parent.path().join("project-bundle");
    std::fs::create_dir_all(shared_dir.join("nested/deep")).expect("create subdirs");
    let big_bytes: Vec<u8> = (0..(140 * 1024)).map(|i| ((i * 31) % 256) as u8).collect();
    std::fs::write(shared_dir.join("root.bin"), &big_bytes).expect("write root.bin");
    std::fs::write(shared_dir.join("nested/deep/note.txt"), b"hello nested zip")
        .expect("write note.txt");

    // Attempt to place an escaping symlink inside the shared directory.
    let symlink_created = create_file_symlink(&outside_secret, &shared_dir.join("escape.txt"));
    #[cfg(unix)]
    assert!(
        symlink_created,
        "creating test symlink must succeed on Unix"
    );

    let server = TestServer::start(&[shared_dir.to_str().unwrap()]).await;
    let client = raw_client();
    let cookie = join_cookie(&client, &server, "curl/8.0").await;

    let list: Value = client
        .get(format!("{}/api/files", server.base_url()))
        .header(COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let dir_id = list["shared"][0]["id"].as_str().unwrap();
    assert_eq!(list["shared"][0]["kind"], "directory");
    assert_eq!(list["shared"][0]["item_count"], 2);

    // HEAD on directory returns 200 application/zip and no Accept-Ranges
    let head = client
        .head(format!("{}/api/files/{dir_id}", server.base_url()))
        .header(COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(head.status(), StatusCode::OK);
    assert_eq!(
        head.headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/zip")
    );
    assert!(head.headers().get(ACCEPT_RANGES).is_none());

    // Stream ZIP and verify with independent `zip` crate (`async-zip-test`)
    let zip_resp = client
        .get(format!("{}/api/files/{dir_id}", server.base_url()))
        .header(COOKIE, &cookie)
        .send()
        .await
        .expect("zip get");
    assert_eq!(zip_resp.status(), StatusCode::OK);
    assert_eq!(
        zip_resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/zip")
    );
    let zip_bytes = zip_resp.bytes().await.expect("zip bytes");

    let mut archive =
        async_zip_test::ZipArchive::new(Cursor::new(zip_bytes)).expect("valid ZIP archive");
    assert_eq!(archive.len(), 2);

    let mut note_buf = String::new();
    archive
        .by_name("nested/deep/note.txt")
        .expect("nested/deep/note.txt present")
        .read_to_string(&mut note_buf)
        .unwrap();
    assert_eq!(note_buf, "hello nested zip");

    let mut bin_buf = Vec::new();
    archive
        .by_name("root.bin")
        .expect("root.bin present")
        .read_to_end(&mut bin_buf)
        .unwrap();
    assert_eq!(bin_buf, big_bytes);

    if symlink_created {
        assert!(
            archive.by_name("escape.txt").is_err(),
            "escaping symlink must never be included in streamed ZIP"
        );
    }

    // Deleting the shared directory after startup must return 404 on HEAD & GET (CR-P2-001)
    std::fs::remove_dir_all(&shared_dir).expect("remove shared_dir");
    let vanished_head = client
        .head(format!("{}/api/files/{dir_id}", server.base_url()))
        .header(COOKIE, &cookie)
        .send()
        .await
        .expect("vanished head");
    assert_eq!(vanished_head.status(), StatusCode::NOT_FOUND);

    let vanished_get = client
        .get(format!("{}/api/files/{dir_id}", server.base_url()))
        .header(COOKIE, &cookie)
        .send()
        .await
        .expect("vanished get");
    assert_eq!(vanished_get.status(), StatusCode::NOT_FOUND);

    server.shutdown().await;
}

fn create_file_symlink(target: &std::path::Path, link: &std::path::Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_file(target, link).is_ok()
    }
}

#[tokio::test]
async fn scratchpad_ws_fanout_size_cap_read_only_and_origin_cswsh_guard() {
    let server = TestServer::start(&[]).await;
    let client = raw_client();
    let cookie_a = join_cookie(
        &client,
        &server,
        "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) Safari/604.1",
    )
    .await;
    let cookie_b = join_cookie(&client, &server, "curl/8.0").await;

    // 1. Unauthenticated /ws upgrade rejected with 401
    let unauth_req = server.ws_url().into_client_request().unwrap();
    let unauth_err = tokio_tungstenite::connect_async(unauth_req)
        .await
        .expect_err("unauth ws must fail");
    assert!(unauth_err.to_string().contains("401"));

    // 2. Cross-origin /ws upgrade rejected with 403 (CSWSH SEC-4)
    let mut bad_origin_req = server.ws_url().into_client_request().unwrap();
    bad_origin_req
        .headers_mut()
        .insert("Cookie", cookie_a.parse().unwrap());
    bad_origin_req
        .headers_mut()
        .insert("Origin", "https://evil.example".parse().unwrap());
    let cswsh_err = tokio_tungstenite::connect_async(bad_origin_req)
        .await
        .expect_err("cross-origin ws must fail");
    assert!(cswsh_err.to_string().contains("403"));

    // 3. Connect Peer A and Peer B with valid Origin
    let good_origin = format!("http://127.0.0.1:{}", server.addr.port());
    let mut ws_a = connect_ws(&server, &cookie_a, Some(&good_origin)).await;
    let mut ws_b = connect_ws(&server, &cookie_b, Some(&good_origin)).await;

    assert_eq!(next_ws_json(&mut ws_a).await["type"], "hello");
    let sync_a = next_ws_json(&mut ws_a).await;
    assert_eq!(sync_a["type"], "scratchpad_sync");
    assert_eq!(sync_a["payload"]["items"].as_array().unwrap().len(), 0);

    assert_eq!(next_ws_json(&mut ws_b).await["type"], "hello");
    assert_eq!(next_ws_json(&mut ws_b).await["type"], "scratchpad_sync");

    // 4. Peer A adds note -> both peers receive scratchpad_added
    ws_a.send(WsMessage::Text(
        json!({
            "type": "scratchpad_add",
            "payload": { "text": "https://example.com/callback" }
        })
        .to_string()
        .into(),
    ))
    .await
    .unwrap();

    let added_a = next_ws_json(&mut ws_a).await;
    let added_b = next_ws_json(&mut ws_b).await;
    assert_eq!(added_a["type"], "scratchpad_added");
    assert_eq!(added_b["type"], "scratchpad_added");
    assert_eq!(
        added_b["payload"]["item"]["text"],
        "https://example.com/callback"
    );
    assert_eq!(added_b["payload"]["item"]["author"], "iPhone Safari");
    let item_id = added_a["payload"]["item"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // 5. > 64 KiB note rejected with PAYLOAD_TOO_LARGE
    let oversized = "x".repeat(65 * 1024);
    ws_a.send(WsMessage::Text(
        json!({
            "type": "scratchpad_add",
            "payload": { "text": oversized }
        })
        .to_string()
        .into(),
    ))
    .await
    .unwrap();
    let err_msg = next_ws_json(&mut ws_a).await;
    assert_eq!(err_msg["type"], "error");
    assert_eq!(err_msg["payload"]["code"], "PAYLOAD_TOO_LARGE");

    // 6. Late-joining Peer C receives existing item in scratchpad_sync
    let mut ws_c = connect_ws(&server, &cookie_b, Some(&good_origin)).await;
    assert_eq!(next_ws_json(&mut ws_c).await["type"], "hello");
    let sync_c = next_ws_json(&mut ws_c).await;
    assert_eq!(sync_c["type"], "scratchpad_sync");
    assert_eq!(sync_c["payload"]["items"].as_array().unwrap().len(), 1);

    // 7. Peer B deletes item -> peers receive scratchpad_deleted
    ws_b.send(WsMessage::Text(
        json!({
            "type": "scratchpad_delete",
            "payload": { "id": item_id }
        })
        .to_string()
        .into(),
    ))
    .await
    .unwrap();
    let del_a = next_ws_json(&mut ws_a).await;
    assert_eq!(del_a["type"], "scratchpad_deleted");
    assert_eq!(del_a["payload"]["id"], item_id);

    // 8. Ping -> Pong
    ws_a.send(WsMessage::Text(
        json!({ "type": "ping", "payload": { "ts_ms": 12345 } })
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    let pong = next_ws_json(&mut ws_a).await;
    assert_eq!(pong["type"], "pong");
    assert_eq!(pong["payload"]["ts_ms"], 12345);

    // 8b. Graceful shutdown delivers session_closing before socket close (CR-P2-003)
    server
        .state
        .lifecycle
        .initiate_shutdown(ShutdownReason::HostSignal);
    let closing = next_ws_json(&mut ws_a).await;
    assert_eq!(closing["type"], "session_closing");
    assert_eq!(closing["payload"]["reason"], "host_signal");
    assert_eq!(closing["payload"]["grace_ms"], 5000);

    server.shutdown().await;

    // 9. Read-only mode blocks WS scratchpad_add with FORBIDDEN_READ_ONLY
    let ro_server = TestServer::start(&["--read-only"]).await;
    let ro_cookie = join_cookie(&client, &ro_server, "curl/8.0").await;
    let ro_origin = format!("http://127.0.0.1:{}", ro_server.addr.port());
    let mut ro_ws = connect_ws(&ro_server, &ro_cookie, Some(&ro_origin)).await;
    assert_eq!(next_ws_json(&mut ro_ws).await["type"], "hello");
    assert_eq!(next_ws_json(&mut ro_ws).await["type"], "scratchpad_sync");

    ro_ws
        .send(WsMessage::Text(
            json!({
                "type": "scratchpad_add",
                "payload": { "text": "blocked note" }
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
    let ro_err = next_ws_json(&mut ro_ws).await;
    assert_eq!(ro_err["type"], "error");
    assert_eq!(ro_err["payload"]["code"], "FORBIDDEN_READ_ONLY");

    ro_server.shutdown().await;
}

#[cfg(not(feature = "dev-no-web"))]
#[tokio::test]
async fn embedded_spa_serves_br_gz_etag_304_and_zero_external_assets() {
    use reqwest::header::{
        ACCEPT_ENCODING, CACHE_CONTROL, CONTENT_ENCODING, ETAG, IF_NONE_MATCH, ORIGIN, VARY,
    };

    let server = TestServer::start(&[]).await;
    let client = raw_client();
    let cookie = join_cookie(&client, &server, "curl/8.0").await;

    // 1. Brotli negotiation + ETag + 304 Not Modified
    let br_resp = client
        .get(format!("{}/", server.base_url()))
        .header(COOKIE, &cookie)
        .header(ACCEPT_ENCODING, "gzip, deflate, br")
        .send()
        .await
        .expect("get / br");
    assert_eq!(br_resp.status(), StatusCode::OK);
    assert_eq!(
        br_resp
            .headers()
            .get(CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok()),
        Some("br")
    );
    assert_eq!(
        br_resp.headers().get(VARY).and_then(|v| v.to_str().ok()),
        Some("Accept-Encoding")
    );
    let etag = br_resp
        .headers()
        .get(ETAG)
        .expect("ETag present")
        .to_str()
        .unwrap()
        .to_owned();

    let not_mod = client
        .get(format!("{}/", server.base_url()))
        .header(COOKIE, &cookie)
        .header(ACCEPT_ENCODING, "br")
        .header(IF_NONE_MATCH, &etag)
        .send()
        .await
        .expect("304 check");
    assert_eq!(not_mod.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(
        not_mod
            .headers()
            .get(CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("private, no-cache")
    );

    // 2. Gzip negotiation
    let gz_resp = client
        .get(format!("{}/", server.base_url()))
        .header(COOKIE, &cookie)
        .header(ACCEPT_ENCODING, "gzip")
        .send()
        .await
        .expect("get / gzip");
    assert_eq!(gz_resp.status(), StatusCode::OK);
    assert_eq!(
        gz_resp
            .headers()
            .get(CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok()),
        Some("gzip")
    );

    // 3. Uncompressed HTML & referenced local assets have zero external URLs (FR-7.1)
    let html_resp = client
        .get(format!("{}/", server.base_url()))
        .header(COOKIE, &cookie)
        .header(ACCEPT_ENCODING, "identity")
        .send()
        .await
        .expect("get / identity");
    assert_eq!(html_resp.status(), StatusCode::OK);
    assert_eq!(
        html_resp
            .headers()
            .get(CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("private, no-cache")
    );
    let html = html_resp.text().await.expect("html text");
    assert!(html.contains("<div id=\"app\">"));
    let html_without_svg_ns = html.replace("http://www.w3.org/2000/svg", "");
    assert!(
        !html_without_svg_ns.contains("https://") && !html_without_svg_ns.contains("http://"),
        "embedded index.html must contain zero external asset URLs"
    );

    // Verify embedded JS/CSS asset referenced from index.html is served with immutable cache
    let asset_path = html
        .split('"')
        .find(|part| part.starts_with("/assets/") && part.ends_with(".js"))
        .expect("script asset path in index.html");
    let asset_resp = client
        .get(format!("{}{asset_path}", server.base_url()))
        .header(COOKIE, &cookie)
        .header(ACCEPT_ENCODING, "br")
        .send()
        .await
        .expect("fetch embedded js asset");
    assert_eq!(asset_resp.status(), StatusCode::OK);
    assert_eq!(
        asset_resp
            .headers()
            .get(CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok()),
        Some("br")
    );
    assert_eq!(
        asset_resp
            .headers()
            .get(CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("private, max-age=31536000, immutable")
    );
    let asset_plain = client
        .get(format!("{}{asset_path}", server.base_url()))
        .header(COOKIE, &cookie)
        .header(ACCEPT_ENCODING, "identity")
        .send()
        .await
        .expect("fetch embedded js identity");
    let asset_body = asset_plain.text().await.expect("asset text");
    let asset_scrubbed = asset_body
        .replace("http://www.w3.org/2000/svg", "")
        .replace("http://www.w3.org/1998/Math/MathML", "")
        .replace("http://www.w3.org/1999/xhtml", "")
        .replace("http://localhost", "");
    assert!(
        !asset_scrubbed.contains("https://") && !asset_scrubbed.contains("http://"),
        "embedded JS asset must contain zero external URLs"
    );

    if let Some(css_path) = html
        .split('"')
        .find(|part| part.starts_with("/assets/") && part.ends_with(".css"))
    {
        let css_plain = client
            .get(format!("{}{css_path}", server.base_url()))
            .header(COOKIE, &cookie)
            .header(ACCEPT_ENCODING, "identity")
            .send()
            .await
            .expect("fetch embedded css identity");
        assert_eq!(css_plain.status(), StatusCode::OK);
        let css_body = css_plain.text().await.expect("css text");
        assert!(
            !css_body.contains("https://") && !css_body.contains("http://"),
            "embedded CSS asset must contain zero external URLs"
        );
    }

    // HEAD /, POST / -> 405 with Allow: GET, HEAD; direct .br/.gz -> 404; br;q=0 -> identity
    let head_root = client
        .head(format!("{}/", server.base_url()))
        .header(COOKIE, &cookie)
        .send()
        .await
        .expect("head /");
    assert_eq!(head_root.status(), StatusCode::OK);

    let post_root = client
        .post(format!("{}/", server.base_url()))
        .header(COOKIE, &cookie)
        .send()
        .await
        .expect("post /");
    assert_eq!(post_root.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(
        post_root
            .headers()
            .get("allow")
            .and_then(|v| v.to_str().ok()),
        Some("GET, HEAD")
    );

    // Unauthenticated POST / must return 401 uniformly (no 405 oracle).
    let unauth_post_root = client
        .post(format!("{}/", server.base_url()))
        .send()
        .await
        .expect("unauth post /");
    assert_eq!(unauth_post_root.status(), StatusCode::UNAUTHORIZED);

    // HEAD /join?t=<valid> returns 405 with Allow: GET and no Set-Cookie.
    let head_join = client
        .head(format!(
            "{}/join?t={}",
            server.base_url(),
            server.state.auth.join_token()
        ))
        .send()
        .await
        .expect("head /join");
    assert_eq!(head_join.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(
        head_join
            .headers()
            .get("allow")
            .and_then(|v| v.to_str().ok()),
        Some("GET")
    );
    assert!(head_join.headers().get(SET_COOKIE).is_none());

    let direct_br = client
        .get(format!("{}{asset_path}.br", server.base_url()))
        .header(COOKIE, &cookie)
        .send()
        .await
        .expect("direct .br");
    assert_eq!(direct_br.status(), StatusCode::NOT_FOUND);

    let br_disabled = client
        .get(format!("{}/", server.base_url()))
        .header(COOKIE, &cookie)
        .header(ACCEPT_ENCODING, "br; q=0, identity")
        .send()
        .await
        .expect("br q=0");
    assert_eq!(br_disabled.status(), StatusCode::OK);
    assert!(br_disabled.headers().get(CONTENT_ENCODING).is_none());

    // Verify Origin check isn't bypassed for API even when SPA is active
    let bad_origin = client
        .get(format!("{}/api/files", server.base_url()))
        .header(COOKIE, &cookie)
        .header(ORIGIN, "https://evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_origin.status(), StatusCode::FORBIDDEN);

    server.shutdown().await;
}

#[tokio::test]
async fn ws_upgrade_rejects_with_429_when_connection_cap_is_exhausted() {
    let server = TestServer::start(&[]).await;
    let client = raw_client();
    let cookie = join_cookie(&client, &server, "Windows Chrome/130.0").await;

    let permits = server
        .state
        .ws_permits
        .clone()
        .try_acquire_many_owned(lanpipe::state::MAX_CONCURRENT_WS_CONNECTIONS as u32)
        .expect("drain all ws permits");

    let mut req = server.ws_url().into_client_request().unwrap();
    req.headers_mut().insert("Cookie", cookie.parse().unwrap());
    let err = tokio_tungstenite::connect_async(req)
        .await
        .expect_err("ws upgrade must be rejected when cap reached");
    match err {
        tokio_tungstenite::tungstenite::Error::Http(resp) => {
            assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
        }
        other => panic!("expected HTTP 429 error, got {other:?}"),
    }

    drop(permits);

    let mut ws = connect_ws(&server, &cookie, None).await;
    assert_eq!(next_ws_json(&mut ws).await["type"], "hello");
    let _ = ws.close(None).await;

    server.shutdown().await;
}

#[tokio::test]
async fn stalled_file_download_times_out_and_releases_download_permit() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let dir = tempfile::tempdir().expect("tempdir");
    let big_file = dir.path().join("big.bin");
    // Large enough (16 MiB) to exceed Linux auto-tuned loopback TCP buffers and the 4-chunk queue.
    const BIG_FILE_SIZE: usize = 16 * 1024 * 1024;
    std::fs::write(&big_file, vec![0x5Au8; BIG_FILE_SIZE]).expect("write big file");

    let cli = Cli::try_parse_from([
        "lanpipe",
        "--bind",
        "127.0.0.1",
        "--port",
        "0",
        big_file.to_str().unwrap(),
    ])
    .expect("parse cli");
    let mut cfg = cli.resolve_config(true).expect("resolve cfg");
    cfg.body_read_timeout = Duration::from_millis(300);
    let state = AppState::new(cfg).expect("create state");
    let (listener, _) = bind_tcp_listener(IpAddr::V4(Ipv4Addr::LOCALHOST), 0).expect("bind");
    let router = build_router(Arc::clone(&state));
    let (addr, handle) =
        spawn_workspace_server(listener, router, Arc::clone(&state)).expect("spawn");
    let server = TestServer {
        addr,
        state,
        handle,
    };

    let client = raw_client();
    let cookie = join_cookie(&client, &server, "Android Chrome/130.0").await;
    let file_id = server.state.resources.list_descriptors()[0].id.clone();

    let mut tcp = tokio::net::TcpStream::connect(server.addr)
        .await
        .expect("connect raw tcp");
    let req = format!(
        "GET /api/files/{file_id} HTTP/1.1\r\nHost: {}\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n",
        server.addr
    );
    tcp.write_all(req.as_bytes()).await.unwrap();
    tcp.flush().await.unwrap();

    // Read only the status line and stop reading so the download producer stalls.
    let mut head_buf = vec![0u8; 512];
    let n = tcp.read(&mut head_buf).await.expect("read headers");
    let head = String::from_utf8_lossy(&head_buf[..n]);
    assert!(head.contains("200 OK"), "expected 200 OK, got {head:?}");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if server.state.download_permits.available_permits()
            == lanpipe::state::MAX_CONCURRENT_DOWNLOADS
            && server.state.lifecycle.active_transfers() == 0
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    assert_eq!(
        server.state.download_permits.available_permits(),
        lanpipe::state::MAX_CONCURRENT_DOWNLOADS
    );
    assert_eq!(server.state.lifecycle.active_transfers(), 0);

    // Read remaining bytes to EOF and prove the server aborted mid-stream instead of completing.
    let mut remainder = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(2), tcp.read_to_end(&mut remainder)).await;
    let total_bytes_read = n + remainder.len();
    assert!(
        total_bytes_read < BIG_FILE_SIZE,
        "expected stalled download to abort before full 16 MiB body (read {total_bytes_read} bytes)"
    );

    drop(tcp);
    server.shutdown().await;
}

#[tokio::test]
async fn download_range_validation_etag_last_modified_and_if_range() {
    let temp = tempfile::tempdir().expect("temp dir");
    let file_path = temp.path().join("range-check.bin");
    let payload: Vec<u8> = (0..1024_u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(&file_path, &payload).expect("write fixture");

    let server = TestServer::start(&[file_path.to_str().unwrap()]).await;
    let client = raw_client();
    let cookie = join_cookie(&client, &server, "curl/8.0").await;
    let file_id = server.state.resources.list_descriptors()[0].id.clone();
    let url = format!("{}/api/files/{file_id}", server.base_url());

    // Base GET emits ETag + Last-Modified.
    // RFC 9110 §14.2: HEAD ignores Range and returns 200 OK with full Content-Length.
    let head_range = client
        .head(&url)
        .header(COOKIE, &cookie)
        .header(RANGE, "bytes=0-15")
        .send()
        .await
        .expect("head with range");
    assert_eq!(head_range.status(), StatusCode::OK);
    assert_eq!(
        head_range
            .headers()
            .get(reqwest::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok()),
        Some("1024")
    );
    assert!(head_range.headers().get(CONTENT_RANGE).is_none());
    let full = client
        .get(&url)
        .header(COOKIE, &cookie)
        .send()
        .await
        .expect("full GET");
    assert_eq!(full.status(), StatusCode::OK);
    let etag = full
        .headers()
        .get(reqwest::header::ETAG)
        .expect("ETag header")
        .to_str()
        .unwrap()
        .to_owned();
    assert!(full.headers().get(reqwest::header::LAST_MODIFIED).is_some());
    assert_eq!(full.bytes().await.unwrap().as_ref(), payload.as_slice());

    // Invalid Range syntax -> 200 OK full body (RFC 9110).
    let invalid_range = client
        .get(&url)
        .header(COOKIE, &cookie)
        .header(RANGE, "bytes=+0-10")
        .send()
        .await
        .expect("invalid range GET");
    assert_eq!(invalid_range.status(), StatusCode::OK);
    assert_eq!(
        invalid_range.bytes().await.unwrap().as_ref(),
        payload.as_slice()
    );

    // Valid syntactically but out-of-bounds Range -> 416 Range Not Satisfiable.
    let oob_range = client
        .get(&url)
        .header(COOKIE, &cookie)
        .header(RANGE, "bytes=2000-2048")
        .send()
        .await
        .expect("oob range GET");
    assert_eq!(oob_range.status(), StatusCode::RANGE_NOT_SATISFIABLE);

    // Matching strong If-Range -> 206 Partial Content.
    let if_range_match = client
        .get(&url)
        .header(COOKIE, &cookie)
        .header(RANGE, "bytes=10-19")
        .header("If-Range", &etag)
        .send()
        .await
        .expect("matching If-Range");
    assert_eq!(if_range_match.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        if_range_match.bytes().await.unwrap().as_ref(),
        &payload[10..20]
    );

    // Mismatched If-Range -> 200 OK full body.
    let if_range_miss = client
        .get(&url)
        .header(COOKIE, &cookie)
        .header(RANGE, "bytes=10-19")
        .header("If-Range", "\"stale-etag\"")
        .send()
        .await
        .expect("mismatched If-Range");
    assert_eq!(if_range_miss.status(), StatusCode::OK);
    assert_eq!(
        if_range_miss.bytes().await.unwrap().as_ref(),
        payload.as_slice()
    );

    server.shutdown().await;
}

#[tokio::test]
async fn ws_rejects_empty_note_invalid_json_binary_and_disabled_scratchpad() {
    let drop_dir = tempfile::tempdir().expect("tempdir");
    let server =
        TestServer::start(&["--drop", drop_dir.path().to_str().unwrap(), "--no-pad"]).await;
    let client = raw_client();
    let cookie = join_cookie(&client, &server, "iPhone Safari/604.1").await;
    let mut ws = connect_ws(&server, &cookie, None).await;
    assert_eq!(next_ws_json(&mut ws).await["type"], "hello");

    ws.send(WsMessage::Text("not valid json".into()))
        .await
        .unwrap();
    assert_eq!(
        next_ws_json(&mut ws).await["payload"]["code"],
        "INVALID_MESSAGE"
    );

    ws.send(WsMessage::Binary(vec![1, 2, 3].into()))
        .await
        .unwrap();
    assert_eq!(
        next_ws_json(&mut ws).await["payload"]["code"],
        "INVALID_MESSAGE"
    );

    ws.send(WsMessage::Text(
        json!({ "type": "scratchpad_add", "payload": { "text": "hello" } })
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    assert_eq!(
        next_ws_json(&mut ws).await["payload"]["code"],
        "INVALID_MESSAGE"
    );

    let _ = ws.close(None).await;
    server.shutdown().await;

    let pad_server = TestServer::start(&[]).await;
    let pad_cookie = join_cookie(&client, &pad_server, "iPhone Safari/604.1").await;
    let mut pad_ws = connect_ws(&pad_server, &pad_cookie, None).await;
    assert_eq!(next_ws_json(&mut pad_ws).await["type"], "hello");
    assert_eq!(next_ws_json(&mut pad_ws).await["type"], "scratchpad_sync");

    pad_ws
        .send(WsMessage::Text(
            json!({ "type": "scratchpad_add", "payload": { "text": "   \n  " } })
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    assert_eq!(
        next_ws_json(&mut pad_ws).await["payload"]["code"],
        "INVALID_MESSAGE"
    );
    let _ = pad_ws.close(None).await;
    pad_server.shutdown().await;
}
