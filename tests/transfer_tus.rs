use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use clap::Parser;
use futures_util::StreamExt;
use reqwest::header::{CONTENT_TYPE, COOKIE, LOCATION, ORIGIN, SET_COOKIE, USER_AGENT};
use reqwest::{Client, StatusCode};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use lanpipe::cli::Cli;
use lanpipe::lifecycle::ShutdownReason;
use lanpipe::server::{
    await_server_and_cleanup, bind_tcp_listener, build_router, spawn_workspace_server,
};
use lanpipe::state::AppState;
use lanpipe::transfer::STAGING_DIR_NAME;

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
        await_server_and_cleanup(self.handle, &self.state)
            .await
            .expect("server shutdown and cleanup");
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
) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>> {
    let origin = format!("http://127.0.0.1:{}", server.addr.port());
    let mut req = server.ws_url().into_client_request().expect("ws request");
    req.headers_mut()
        .insert("Cookie", cookie.parse().expect("cookie header"));
    req.headers_mut()
        .insert("Origin", origin.parse().expect("origin header"));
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
    serde_json::from_str(msg.to_text().expect("text frame")).expect("valid json")
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn meta_filename_and_rel(filename: &str, rel_path: Option<&str>) -> String {
    let mut parts = vec![format!("filename {}", B64.encode(filename.as_bytes()))];
    if let Some(rel) = rel_path {
        parts.push(format!("relativePath {}", B64.encode(rel.as_bytes())));
    }
    parts.join(",")
}

async fn tus_create_upload(
    client: &Client,
    server: &TestServer,
    cookie: &str,
    len: u64,
    metadata: &str,
) -> reqwest::Response {
    client
        .post(format!("{}/api/uploads", server.base_url()))
        .header(COOKIE, cookie)
        .header("Tus-Resumable", "1.0.0")
        .header("Upload-Length", len.to_string())
        .header("Upload-Metadata", metadata)
        .send()
        .await
        .expect("POST /api/uploads")
}

async fn tus_patch_chunk(
    client: &Client,
    server: &TestServer,
    cookie: &str,
    location: &str,
    offset: u64,
    chunk: Vec<u8>,
) -> reqwest::Response {
    client
        .patch(format!("{}{location}", server.base_url()))
        .header(COOKIE, cookie)
        .header("Tus-Resumable", "1.0.0")
        .header(CONTENT_TYPE, "application/offset+octet-stream")
        .header("Upload-Offset", offset.to_string())
        .body(chunk)
        .send()
        .await
        .expect("PATCH /api/uploads/{id}")
}

#[tokio::test]
async fn tus_options_and_multi_chunk_upload_verifies_sha256_and_ws_broadcast() {
    let drop_dir = tempfile::tempdir().expect("tempdir");
    let drop_str = drop_dir.path().to_str().unwrap();
    // Share the drop directory as a Send path too to confirm .lanpipe-staging is hidden.
    let server = TestServer::start(&["--drop", drop_str, drop_str]).await;
    let client = raw_client();
    let cookie = join_cookie(&client, &server, "Android Chrome/131.0").await;

    let mut ws = connect_ws(&server, &cookie).await;
    assert_eq!(next_ws_json(&mut ws).await["type"], "hello");
    assert_eq!(next_ws_json(&mut ws).await["type"], "scratchpad_sync");

    // 1. OPTIONS /api/uploads
    let opts = client
        .request(
            reqwest::Method::OPTIONS,
            format!("{}/api/uploads", server.base_url()),
        )
        .header(COOKIE, &cookie)
        .send()
        .await
        .expect("OPTIONS");
    assert_eq!(opts.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        opts.headers()
            .get("Tus-Resumable")
            .and_then(|v| v.to_str().ok()),
        Some("1.0.0")
    );
    assert_eq!(
        opts.headers()
            .get("Tus-Version")
            .and_then(|v| v.to_str().ok()),
        Some("1.0.0")
    );
    assert_eq!(
        opts.headers()
            .get("Tus-Extension")
            .and_then(|v| v.to_str().ok()),
        Some("creation,termination")
    );
    let max_size: u64 = opts
        .headers()
        .get("Tus-Max-Size")
        .unwrap()
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(max_size > 0);

    // 2. Create multi-chunk upload (192 KiB)
    let payload: Vec<u8> = (0..(192 * 1024))
        .map(|i| ((i * 29 + 7) % 256) as u8)
        .collect();
    let create = tus_create_upload(
        &client,
        &server,
        &cookie,
        payload.len() as u64,
        &meta_filename_and_rel("firmware.bin", None),
    )
    .await;
    assert_eq!(create.status(), StatusCode::CREATED);
    assert_eq!(
        create
            .headers()
            .get("Tus-Resumable")
            .and_then(|v| v.to_str().ok()),
        Some("1.0.0")
    );
    assert_eq!(
        create
            .headers()
            .get("Upload-Offset")
            .and_then(|v| v.to_str().ok()),
        Some("0")
    );
    let location = create
        .headers()
        .get(LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert!(location.starts_with("/api/uploads/"));

    // Final file must NOT exist in drop_dir while upload is incomplete
    assert!(!drop_dir.path().join("firmware.bin").exists());
    assert!(drop_dir.path().join(STAGING_DIR_NAME).exists());

    // 3. Stream 3 chunks of 64 KiB each
    let chunk_size = 64 * 1024;
    let mut offset = 0usize;
    while offset < payload.len() {
        let end = (offset + chunk_size).min(payload.len());
        let patch = tus_patch_chunk(
            &client,
            &server,
            &cookie,
            &location,
            offset as u64,
            payload[offset..end].to_vec(),
        )
        .await;
        assert_eq!(patch.status(), StatusCode::NO_CONTENT);
        assert_eq!(
            patch
                .headers()
                .get("Upload-Offset")
                .and_then(|v| v.to_str().ok()),
            Some(end.to_string().as_str())
        );
        offset = end;
    }

    // 4. Verify SHA-256 on disk, staging file removed, /api/files updated, and WS files_updated sent
    let saved = tokio::fs::read(drop_dir.path().join("firmware.bin"))
        .await
        .expect("read uploaded file");
    assert_eq!(sha256_hex(&saved), sha256_hex(&payload));

    let mut staging_entries = std::fs::read_dir(drop_dir.path().join(STAGING_DIR_NAME)).unwrap();
    assert!(
        staging_entries.next().is_none(),
        "staging dir should be empty"
    );

    let ws_event = next_ws_json(&mut ws).await;
    assert_eq!(ws_event["type"], "files_updated");
    assert_eq!(ws_event["payload"]["received"]["name"], "firmware.bin");
    assert_eq!(ws_event["payload"]["received"]["rel_path"], "firmware.bin");
    assert_eq!(ws_event["payload"]["received"]["size"], payload.len());
    assert_eq!(
        ws_event["payload"]["received"]["uploaded_by"],
        "Android Chrome"
    );

    let files_resp: Value = client
        .get(format!("{}/api/files", server.base_url()))
        .header(COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(files_resp["received"].as_array().unwrap().len(), 1);
    assert_eq!(files_resp["received"][0]["name"], "firmware.bin");
    let received_id = files_resp["received"][0]["id"]
        .as_str()
        .expect("received file id");
    assert!(received_id.starts_with("d_"));
    assert_eq!(
        ws_event["payload"]["received"]["id"].as_str(),
        Some(received_id)
    );

    // Peers can download completed dropped files via opaque ResourceId (/api/files/{id}).
    let dl_resp = client
        .get(format!("{}/api/files/{received_id}", server.base_url()))
        .header(COOKIE, &cookie)
        .send()
        .await
        .expect("GET dropped file");
    assert_eq!(dl_resp.status(), StatusCode::OK);
    let disp = dl_resp
        .headers()
        .get("content-disposition")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(disp.starts_with("attachment;"));
    let dl_bytes = dl_resp.bytes().await.expect("dropped file bytes");
    assert_eq!(dl_bytes.as_ref(), payload.as_slice());

    server.shutdown().await;
}

#[tokio::test]
async fn tus_mid_patch_tcp_disconnect_resumes_via_head_to_exact_sha256() {
    let drop_dir = tempfile::tempdir().expect("tempdir");
    let server = TestServer::start(&["--drop", drop_dir.path().to_str().unwrap()]).await;
    let client = raw_client();
    let cookie = join_cookie(&client, &server, "iPhone Safari/604.1").await;

    let payload: Vec<u8> = (0..(128 * 1024))
        .map(|i| ((i * 17 + 3) % 256) as u8)
        .collect();
    let create = tus_create_upload(
        &client,
        &server,
        &cookie,
        payload.len() as u64,
        &meta_filename_and_rel("video.mp4", None),
    )
    .await;
    assert_eq!(create.status(), StatusCode::CREATED);
    let location = create
        .headers()
        .get(LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();

    // Open raw TCP stream, declare Content-Length = 128 KiB, send only 49_152 bytes, then drop socket!
    let partial_len = 49_152usize;
    let mut tcp = TcpStream::connect(server.addr)
        .await
        .expect("connect raw tcp");
    let req_head = format!(
        "PATCH {location} HTTP/1.1\r\n\
         Host: {}\r\n\
         Cookie: {cookie}\r\n\
         Tus-Resumable: 1.0.0\r\n\
         Content-Type: application/offset+octet-stream\r\n\
         Upload-Offset: 0\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n",
        server.addr,
        payload.len()
    );
    tcp.write_all(req_head.as_bytes()).await.unwrap();
    tcp.write_all(&payload[..partial_len]).await.unwrap();
    tcp.flush().await.unwrap();

    // Wait deterministically until the server writes at least part of the stream to .part
    // before abruptly dropping the TCP socket.
    let upload_id = location.strip_prefix("/api/uploads/").unwrap();
    let part_path = drop_dir
        .path()
        .join(STAGING_DIR_NAME)
        .join(format!("{upload_id}.part"));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        if tokio::fs::metadata(&part_path)
            .await
            .is_ok_and(|m| m.len() > 0)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    drop(tcp);

    // Wait for the aborted PATCH handler to release its transfer permit before HEAD so
    // loopback packet splitting cannot race a trailing flush against the resume offset check.
    let permit_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < permit_deadline {
        if server.state.transfer_permits.available_permits()
            == lanpipe::state::MAX_CONCURRENT_TRANSFERS
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Wait until HEAD responds (once server detects aborted TCP stream and releases write_lock)
    // using a separate deadline from the .part wait above.
    let head_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let mut resumed_offset: u64 = 0;
    while tokio::time::Instant::now() < head_deadline {
        let head = client
            .head(format!("{}{location}", server.base_url()))
            .header(COOKIE, &cookie)
            .header("Tus-Resumable", "1.0.0")
            .send()
            .await
            .unwrap();
        if head.status() == StatusCode::OK {
            resumed_offset = head
                .headers()
                .get("Upload-Offset")
                .unwrap()
                .to_str()
                .unwrap()
                .parse()
                .unwrap();
            if resumed_offset > 0 {
                assert_eq!(
                    head.headers()
                        .get("Upload-Length")
                        .and_then(|v| v.to_str().ok()),
                    Some(payload.len().to_string().as_str())
                );
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        resumed_offset > 0 && resumed_offset <= partial_len as u64,
        "expected committed partial offset in (0..={partial_len}], got {resumed_offset}"
    );

    // Resume PATCH from exact offset returned by HEAD
    let resume_patch = tus_patch_chunk(
        &client,
        &server,
        &cookie,
        &location,
        resumed_offset,
        payload[resumed_offset as usize..].to_vec(),
    )
    .await;
    assert_eq!(resume_patch.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        resume_patch
            .headers()
            .get("Upload-Offset")
            .and_then(|v| v.to_str().ok()),
        Some(payload.len().to_string().as_str())
    );

    let saved = tokio::fs::read(drop_dir.path().join("video.mp4"))
        .await
        .expect("final video.mp4");
    assert_eq!(sha256_hex(&saved), sha256_hex(&payload));

    server.shutdown().await;
}

#[tokio::test]
async fn tus_zero_byte_upload_finalizes_immediately() {
    let drop_dir = tempfile::tempdir().expect("tempdir");
    let server = TestServer::start(&["--drop", drop_dir.path().to_str().unwrap()]).await;
    let client = raw_client();
    let cookie = join_cookie(&client, &server, "curl/8.0").await;

    let mut ws = connect_ws(&server, &cookie).await;
    assert_eq!(next_ws_json(&mut ws).await["type"], "hello");
    assert_eq!(next_ws_json(&mut ws).await["type"], "scratchpad_sync");

    let create = tus_create_upload(
        &client,
        &server,
        &cookie,
        0,
        &meta_filename_and_rel("empty.txt", None),
    )
    .await;
    assert_eq!(create.status(), StatusCode::CREATED);
    assert_eq!(
        create
            .headers()
            .get("X-Lanpipe-Finalized")
            .and_then(|v| v.to_str().ok()),
        Some("true")
    );
    assert_eq!(
        create
            .headers()
            .get("Upload-Offset")
            .and_then(|v| v.to_str().ok()),
        Some("0")
    );

    let saved = tokio::fs::read(drop_dir.path().join("empty.txt"))
        .await
        .expect("empty.txt exists");
    assert!(saved.is_empty());

    let ws_event = next_ws_json(&mut ws).await;
    assert_eq!(ws_event["type"], "files_updated");
    assert_eq!(ws_event["payload"]["received"]["size"], 0);

    server.shutdown().await;
}

#[tokio::test]
async fn tus_protocol_errors_origin_and_disabled_drop() {
    // 1. --drop not enabled -> 404
    let no_drop_server = TestServer::start(&[]).await;
    let client = raw_client();
    let no_drop_cookie = join_cookie(&client, &no_drop_server, "curl/8.0").await;
    let opts_404 = client
        .request(
            reqwest::Method::OPTIONS,
            format!("{}/api/uploads", no_drop_server.base_url()),
        )
        .header(COOKIE, &no_drop_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(opts_404.status(), StatusCode::NOT_FOUND);
    no_drop_server.shutdown().await;

    // 2. Protocol validation errors with --drop active
    let drop_dir = tempfile::tempdir().expect("tempdir");
    let server = TestServer::start(&["--drop", drop_dir.path().to_str().unwrap()]).await;
    let cookie = join_cookie(&client, &server, "curl/8.0").await;

    // Missing Tus-Resumable -> 412 with Tus-Version: 1.0.0
    let missing_tus = client
        .post(format!("{}/api/uploads", server.base_url()))
        .header(COOKIE, &cookie)
        .header("Upload-Length", "5")
        .header("Upload-Metadata", meta_filename_and_rel("a.txt", None))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_tus.status(), StatusCode::PRECONDITION_FAILED);
    assert_eq!(
        missing_tus
            .headers()
            .get("Tus-Version")
            .and_then(|v| v.to_str().ok()),
        Some("1.0.0")
    );
    assert_eq!(
        missing_tus
            .headers()
            .get("Tus-Resumable")
            .and_then(|v| v.to_str().ok()),
        Some("1.0.0")
    );

    // Bad Origin -> 403 FORBIDDEN_ORIGIN
    let bad_origin = client
        .post(format!("{}/api/uploads", server.base_url()))
        .header(COOKIE, &cookie)
        .header(ORIGIN, "https://evil.example")
        .header("Tus-Resumable", "1.0.0")
        .header("Upload-Length", "5")
        .header("Upload-Metadata", meta_filename_and_rel("a.txt", None))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_origin.status(), StatusCode::FORBIDDEN);
    let body: Value = bad_origin.json().await.unwrap();
    assert_eq!(body["error"]["code"], "FORBIDDEN_ORIGIN");

    // Create valid 10-byte upload
    let create = tus_create_upload(
        &client,
        &server,
        &cookie,
        10,
        &meta_filename_and_rel("check.bin", None),
    )
    .await;
    let location = create
        .headers()
        .get(LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();

    // Wrong Content-Type -> 415
    let wrong_ct = client
        .patch(format!("{}{location}", server.base_url()))
        .header(COOKIE, &cookie)
        .header("Tus-Resumable", "1.0.0")
        .header(CONTENT_TYPE, "application/octet-stream")
        .header("Upload-Offset", "0")
        .body(vec![1u8; 5])
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_ct.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

    // Offset mismatch -> 409 OFFSET_MISMATCH
    let mismatch = tus_patch_chunk(&client, &server, &cookie, &location, 4, vec![1u8; 5]).await;
    assert_eq!(mismatch.status(), StatusCode::CONFLICT);
    let mismatch_json: Value = mismatch.json().await.unwrap();
    assert_eq!(mismatch_json["error"]["code"], "OFFSET_MISMATCH");

    server.shutdown().await;
}

#[tokio::test]
async fn tus_conflict_policies_rename_overwrite_and_reject() {
    let client = raw_client();

    // 1. Rename policy (default): sequential + concurrent uploads
    let rename_dir = tempfile::tempdir().expect("rename tempdir");
    let rename_server = TestServer::start(&[
        "--drop",
        rename_dir.path().to_str().unwrap(),
        "--on-conflict",
        "rename",
    ])
    .await;
    let cookie = join_cookie(&client, &rename_server, "curl/8.0").await;

    for content in [b"first".as_slice(), b"second".as_slice()] {
        let c = tus_create_upload(
            &client,
            &rename_server,
            &cookie,
            content.len() as u64,
            &meta_filename_and_rel("notes.txt", None),
        )
        .await;
        let loc = c.headers().get(LOCATION).unwrap().to_str().unwrap();
        let p = tus_patch_chunk(&client, &rename_server, &cookie, loc, 0, content.to_vec()).await;
        assert_eq!(p.status(), StatusCode::NO_CONTENT);
    }
    assert_eq!(
        std::fs::read(rename_dir.path().join("notes.txt")).unwrap(),
        b"first"
    );
    assert_eq!(
        std::fs::read(rename_dir.path().join("notes (1).txt")).unwrap(),
        b"second"
    );

    // Concurrent same-filename creation & finalization
    let c1 = tus_create_upload(
        &client,
        &rename_server,
        &cookie,
        4,
        &meta_filename_and_rel("race.txt", None),
    )
    .await;
    let c2 = tus_create_upload(
        &client,
        &rename_server,
        &cookie,
        4,
        &meta_filename_and_rel("race.txt", None),
    )
    .await;
    let loc1 = c1
        .headers()
        .get(LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let loc2 = c2
        .headers()
        .get(LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();

    let (r1, r2) = tokio::join!(
        tus_patch_chunk(&client, &rename_server, &cookie, &loc1, 0, b"aaaa".to_vec()),
        tus_patch_chunk(&client, &rename_server, &cookie, &loc2, 0, b"bbbb".to_vec())
    );
    assert_eq!(r1.status(), StatusCode::NO_CONTENT);
    assert_eq!(r2.status(), StatusCode::NO_CONTENT);
    assert!(rename_dir.path().join("race.txt").exists());
    assert!(rename_dir.path().join("race (1).txt").exists());
    rename_server.shutdown().await;

    // 2. Overwrite policy
    let ow_dir = tempfile::tempdir().expect("overwrite tempdir");
    let ow_server = TestServer::start(&[
        "--drop",
        ow_dir.path().to_str().unwrap(),
        "--on-conflict",
        "overwrite",
    ])
    .await;
    let ow_cookie = join_cookie(&client, &ow_server, "curl/8.0").await;
    for content in [b"v1-old".as_slice(), b"v2-new".as_slice()] {
        let c = tus_create_upload(
            &client,
            &ow_server,
            &ow_cookie,
            content.len() as u64,
            &meta_filename_and_rel("config.json", None),
        )
        .await;
        let loc = c.headers().get(LOCATION).unwrap().to_str().unwrap();
        let p = tus_patch_chunk(&client, &ow_server, &ow_cookie, loc, 0, content.to_vec()).await;
        assert_eq!(p.status(), StatusCode::NO_CONTENT);
    }
    assert_eq!(
        std::fs::read(ow_dir.path().join("config.json")).unwrap(),
        b"v2-new"
    );

    // Overwrite fails fast at POST /api/uploads when target is an existing directory (CR-P3-002)
    std::fs::create_dir_all(ow_dir.path().join("existing-dir")).unwrap();
    let quota_before_dir_conflict = ow_server.state.remaining_upload_bytes();
    let dir_conflict = tus_create_upload(
        &client,
        &ow_server,
        &ow_cookie,
        64,
        &meta_filename_and_rel("existing-dir", None),
    )
    .await;
    assert_eq!(dir_conflict.status(), StatusCode::CONFLICT);
    let dir_conflict_json: Value = dir_conflict.json().await.unwrap();
    assert_eq!(dir_conflict_json["error"]["code"], "CONFLICT_POLICY_REJECT");
    assert_eq!(
        ow_server.state.remaining_upload_bytes(),
        quota_before_dir_conflict
    );

    ow_server.shutdown().await;

    // 3. Reject policy
    let rej_dir = tempfile::tempdir().expect("reject tempdir");
    let rej_server = TestServer::start(&[
        "--drop",
        rej_dir.path().to_str().unwrap(),
        "--on-conflict",
        "reject",
        "--max-upload-size",
        "100",
    ])
    .await;
    let rej_cookie = join_cookie(&client, &rej_server, "curl/8.0").await;
    let c = tus_create_upload(
        &client,
        &rej_server,
        &rej_cookie,
        5,
        &meta_filename_and_rel("locked.bin", None),
    )
    .await;
    let loc = c.headers().get(LOCATION).unwrap().to_str().unwrap();
    let p = tus_patch_chunk(&client, &rej_server, &rej_cookie, loc, 0, b"12345".to_vec()).await;
    assert_eq!(p.status(), StatusCode::NO_CONTENT);

    let dup = tus_create_upload(
        &client,
        &rej_server,
        &rej_cookie,
        50,
        &meta_filename_and_rel("locked.bin", None),
    )
    .await;
    assert_eq!(dup.status(), StatusCode::CONFLICT);
    let dup_json: Value = dup.json().await.unwrap();
    assert_eq!(dup_json["error"]["code"], "CONFLICT_POLICY_REJECT");
    // Quota must not have been deducted for the rejected upload
    assert_eq!(rej_server.state.remaining_upload_bytes(), 95);

    rej_server.shutdown().await;
}

#[tokio::test]
async fn tus_nested_folder_upload_path_traversal_and_symlink_escape() {
    let parent = tempfile::tempdir().expect("parent tempdir");
    let outside = parent.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let outside_secret = outside.join("secret.txt");
    std::fs::write(&outside_secret, b"DO_NOT_OVERWRITE").unwrap();

    let drop_dir = parent.path().join("drop");
    std::fs::create_dir_all(&drop_dir).unwrap();

    let server = TestServer::start(&[
        "--drop",
        drop_dir.to_str().unwrap(),
        "--on-conflict",
        "overwrite",
    ])
    .await;
    let client = raw_client();
    let cookie = join_cookie(&client, &server, "curl/8.0").await;

    // 1. Valid nested folder upload
    let img_bytes = b"jpeg-header-payload";
    let nested_create = tus_create_upload(
        &client,
        &server,
        &cookie,
        img_bytes.len() as u64,
        &meta_filename_and_rel("img.jpg", Some("photos/2026/img.jpg")),
    )
    .await;
    assert_eq!(nested_create.status(), StatusCode::CREATED);
    let loc = nested_create
        .headers()
        .get(LOCATION)
        .unwrap()
        .to_str()
        .unwrap();
    let patch = tus_patch_chunk(&client, &server, &cookie, loc, 0, img_bytes.to_vec()).await;
    assert_eq!(patch.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        std::fs::read(drop_dir.join("photos/2026/img.jpg")).unwrap(),
        img_bytes
    );

    // 2. Exhaustive path traversal vectors -> 400 BAD_PATH
    let malicious_paths = [
        "../etc/passwd",
        "..\\evil.bat",
        "/abs/path.txt",
        "C:\\Startup\\evil.bat",
        "a/\0b.txt",
        "CON.txt",
        "sub/NUL",
        ".lanpipe-staging/escape.part",
        "trailing-dot.",
        "trailing-space ",
    ];
    for bad in malicious_paths {
        let resp = tus_create_upload(
            &client,
            &server,
            &cookie,
            4,
            &meta_filename_and_rel("safe.txt", Some(bad)),
        )
        .await;
        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "expected 400 for {bad:?}"
        );
        let err_json: Value = resp.json().await.unwrap();
        assert_eq!(err_json["error"]["code"], "BAD_PATH");
    }

    // 3. Symlink escape inside drop_dir (required on Unix; best-effort on Windows)
    let dir_symlink_created = create_dir_symlink(&outside, &drop_dir.join("sym_dir"));
    #[cfg(unix)]
    assert!(
        dir_symlink_created,
        "creating directory symlink must succeed on Unix"
    );
    if dir_symlink_created {
        let resp = tus_create_upload(
            &client,
            &server,
            &cookie,
            4,
            &meta_filename_and_rel("pwn.txt", Some("sym_dir/pwn.txt")),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let err_json: Value = resp.json().await.unwrap();
        assert_eq!(err_json["error"]["code"], "BAD_PATH");
    }
    let file_symlink_created = create_file_symlink(&outside_secret, &drop_dir.join("sym_file.txt"));
    #[cfg(unix)]
    assert!(
        file_symlink_created,
        "creating file symlink must succeed on Unix"
    );
    if file_symlink_created {
        let resp = tus_create_upload(
            &client,
            &server,
            &cookie,
            4,
            &meta_filename_and_rel("sym_file.txt", None),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let err_json: Value = resp.json().await.unwrap();
        assert_eq!(err_json["error"]["code"], "BAD_PATH");
        assert_eq!(std::fs::read(&outside_secret).unwrap(), b"DO_NOT_OVERWRITE");
    }

    server.shutdown().await;
}

#[tokio::test]
async fn tus_quota_enforcement_and_delete_reclaims_quota() {
    let drop_dir = tempfile::tempdir().expect("tempdir");
    let server = TestServer::start(&[
        "--drop",
        drop_dir.path().to_str().unwrap(),
        "--max-upload-size",
        "1000",
    ])
    .await;
    let client = raw_client();
    let cookie = join_cookie(&client, &server, "curl/8.0").await;

    let first = tus_create_upload(
        &client,
        &server,
        &cookie,
        600,
        &meta_filename_and_rel("first.bin", None),
    )
    .await;
    assert_eq!(first.status(), StatusCode::CREATED);
    let first_loc = first
        .headers()
        .get(LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert_eq!(server.state.remaining_upload_bytes(), 400);

    // 500 > 400 remaining -> 413 QUOTA_EXCEEDED
    let over = tus_create_upload(
        &client,
        &server,
        &cookie,
        500,
        &meta_filename_and_rel("over.bin", None),
    )
    .await;
    assert_eq!(over.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let over_json: Value = over.json().await.unwrap();
    assert_eq!(over_json["error"]["code"], "QUOTA_EXCEEDED");

    // DELETE first upload -> deletes .part and reclaims 600 bytes
    let del = client
        .delete(format!("{}{first_loc}", server.base_url()))
        .header(COOKIE, &cookie)
        .header("Tus-Resumable", "1.0.0")
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), StatusCode::NO_CONTENT);
    assert_eq!(server.state.remaining_upload_bytes(), 1000);
    let mut staging_entries = std::fs::read_dir(drop_dir.path().join(STAGING_DIR_NAME)).unwrap();
    assert!(staging_entries.next().is_none());

    // Now 900 bytes succeeds
    let second = tus_create_upload(
        &client,
        &server,
        &cookie,
        900,
        &meta_filename_and_rel("second.bin", None),
    )
    .await;
    assert_eq!(second.status(), StatusCode::CREATED);

    server.shutdown().await;
}

#[tokio::test]
async fn tus_once_and_shutdown_cleans_up_staging_dir() {
    let client = raw_client();

    // 1. --once exits cleanly after first completed upload
    let once_dir = tempfile::tempdir().expect("once tempdir");
    let once_server =
        TestServer::start(&["--drop", once_dir.path().to_str().unwrap(), "--once"]).await;
    let once_cookie = join_cookie(&client, &once_server, "curl/8.0").await;

    let c = tus_create_upload(
        &client,
        &once_server,
        &once_cookie,
        4,
        &meta_filename_and_rel("once.txt", None),
    )
    .await;
    let loc = c.headers().get(LOCATION).unwrap().to_str().unwrap();
    let p = tus_patch_chunk(
        &client,
        &once_server,
        &once_cookie,
        loc,
        0,
        b"done".to_vec(),
    )
    .await;
    assert_eq!(p.status(), StatusCode::NO_CONTENT);

    tokio::time::timeout(Duration::from_secs(3), once_server.handle)
        .await
        .expect("--once shuts down")
        .expect("join ok")
        .expect("server ok");
    assert_eq!(
        once_server.state.lifecycle.shutdown_reason(),
        Some(ShutdownReason::OnceComplete)
    );
    assert_eq!(
        std::fs::read(once_dir.path().join("once.txt")).unwrap(),
        b"done"
    );

    // 2. Incomplete .part upload is cleaned up when shutdown occurs (NFR-6)
    let clean_dir = tempfile::tempdir().expect("clean tempdir");
    let clean_server = TestServer::start(&["--drop", clean_dir.path().to_str().unwrap()]).await;
    let clean_cookie = join_cookie(&client, &clean_server, "curl/8.0").await;

    let inc = tus_create_upload(
        &client,
        &clean_server,
        &clean_cookie,
        1024,
        &meta_filename_and_rel("incomplete.bin", None),
    )
    .await;
    assert_eq!(inc.status(), StatusCode::CREATED);
    assert!(clean_dir.path().join(STAGING_DIR_NAME).exists());

    clean_server.shutdown().await;
    assert!(
        !clean_dir.path().join(STAGING_DIR_NAME).exists(),
        ".lanpipe-staging must be deleted on shutdown"
    );
}

#[tokio::test]
async fn recv_single_claim_returns_409_on_second_sender_and_streams_bytes() {
    let cli = Cli::try_parse_from(["lanpipe", "recv", "--bind", "127.0.0.1", "--port", "0"])
        .expect("valid recv CLI");
    let config = cli.resolve_config(true).expect("valid config");
    let (writer, mut reader) = tokio::io::duplex(256 * 1024);
    let state = AppState::with_recv_writer(config, writer).expect("AppState with recv writer");

    let (listener, _) =
        bind_tcp_listener(IpAddr::V4(Ipv4Addr::LOCALHOST), 0).expect("bind listener");
    let router = build_router(Arc::clone(&state));
    let (addr, handle) =
        spawn_workspace_server(listener, router, Arc::clone(&state)).expect("spawn server");

    let client = raw_client();
    let join_resp = client
        .get(format!("http://{addr}/join?t={}", state.auth.join_token()))
        .header(USER_AGENT, "iPhone Safari/604.1")
        .send()
        .await
        .unwrap();
    let cookie = join_resp
        .headers()
        .get(SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    let payload: Vec<u8> = (0..160_000).map(|i| ((i * 13 + 5) % 256) as u8).collect();
    let expected_sha = sha256_hex(&payload);

    // Stream req1 in two halves gated by a Notify so req2 deterministically arrives
    // while req1 holds the single-claim RecvGate.
    // `split` (80,000) exceeds RECV_BUF_CAPACITY (64 KiB) so BufWriter flushes to duplex immediately.
    let split = payload.len() / 2;
    let first_half = bytes::Bytes::copy_from_slice(&payload[..split]);
    let second_half = bytes::Bytes::copy_from_slice(&payload[split..]);
    let first_sent = Arc::new(tokio::sync::Notify::new());
    let release_second = Arc::new(tokio::sync::Notify::new());
    let first_sent_tx = Arc::clone(&first_sent);
    let release_second_rx = Arc::clone(&release_second);

    let gated_stream = futures_util::stream::unfold(0u8, move |stage| {
        let first = first_half.clone();
        let second = second_half.clone();
        let sent_tx = Arc::clone(&first_sent_tx);
        let rel_rx = Arc::clone(&release_second_rx);
        async move {
            match stage {
                0 => {
                    sent_tx.notify_one();
                    Some((Ok::<bytes::Bytes, std::io::Error>(first), 1))
                }
                1 => {
                    rel_rx.notified().await;
                    Some((Ok(second), 2))
                }
                _ => None,
            }
        }
    });

    let cookie_1 = cookie.clone();
    let cookie_2 = cookie.clone();
    let client_1 = client.clone();
    let client_2 = client.clone();

    let req1 = tokio::spawn(async move {
        client_1
            .post(format!("http://{addr}/api/receive"))
            .header(COOKIE, cookie_1)
            .header(CONTENT_TYPE, "application/octet-stream")
            .header("X-Filename", "dump%20v1.bin")
            .body(reqwest::Body::wrap_stream(gated_stream))
            .send()
            .await
            .unwrap()
    });

    first_sent.notified().await;
    // Wait until the first flushed bytes reach the duplex sink so RecvGate is guaranteed claimed.
    let mut probe = vec![0u8; 4096];
    let n = tokio::time::timeout(Duration::from_secs(3), reader.read(&mut probe))
        .await
        .expect("probe timeout")
        .expect("probe read ok");
    assert!(n > 0);
    probe.truncate(n);

    let reader_task = tokio::spawn(async move {
        let mut received = probe;
        reader.read_to_end(&mut received).await.unwrap();
        received
    });

    let r2 = client_2
        .post(format!("http://{addr}/api/receive"))
        .header(COOKIE, cookie_2)
        .header(CONTENT_TYPE, "text/plain; charset=utf-8")
        .body("second-sender-rejected")
        .send()
        .await
        .expect("second sender gets deterministic 409");
    assert_eq!(r2.status(), StatusCode::CONFLICT);
    let j2: Value = r2.json().await.unwrap();
    assert_eq!(j2["error"]["code"], "RECV_ALREADY_CLAIMED");

    release_second.notify_one();

    let resp1 = req1.await.unwrap();
    assert_eq!(resp1.status(), StatusCode::OK);
    let json1: Value = resp1.json().await.unwrap();
    assert_eq!(json1["bytes_written"], payload.len());

    tokio::time::timeout(Duration::from_secs(3), handle)
        .await
        .expect("recv server shutdown")
        .expect("join ok")
        .expect("server ok");
    assert_eq!(
        state.lifecycle.shutdown_reason(),
        Some(ShutdownReason::RecvComplete)
    );

    let received = reader_task.await.unwrap();
    assert_eq!(sha256_hex(&received), expected_sha);
}

#[tokio::test]
async fn recv_cli_binary_subprocess_writes_exact_bytes_to_stdout_only() {
    let bin = env!("CARGO_BIN_EXE_lanpipe");
    let mut child = tokio::process::Command::new(bin)
        .args(["recv", "--bind", "127.0.0.1", "--port", "0", "--quiet"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn lanpipe recv subprocess");

    let stderr = child.stderr.take().expect("stderr pipe");
    let mut stdout = child.stdout.take().expect("stdout pipe");

    let mut stderr_lines = BufReader::new(stderr).lines();
    let join_url = tokio::time::timeout(Duration::from_secs(5), stderr_lines.next_line())
        .await
        .expect("join URL line timeout")
        .expect("stderr read ok")
        .expect("stderr had join URL");
    assert!(
        join_url.starts_with("http://127.0.0.1:"),
        "unexpected quiet join URL: {join_url}"
    );

    let stdout_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        stdout.read_to_end(&mut buf).await.unwrap();
        buf
    });

    let client = raw_client();
    let join_resp = client.get(&join_url).send().await.expect("join subprocess");
    assert_eq!(join_resp.status(), StatusCode::SEE_OTHER);
    let cookie = join_resp
        .headers()
        .get(SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    let parsed_url = reqwest::Url::parse(&join_url).unwrap();
    let base = format!(
        "{}://{}:{}",
        parsed_url.scheme(),
        parsed_url.host_str().unwrap(),
        parsed_url.port().unwrap()
    );

    // Binary payload with NUL bytes, high bytes, and newlines
    let mut payload = Vec::with_capacity(65_536);
    for i in 0..65_536u32 {
        payload.push((i % 256) as u8);
    }
    let expected_sha = sha256_hex(&payload);

    let recv_resp = client
        .post(format!("{base}/api/receive"))
        .header(COOKIE, &cookie)
        .header(CONTENT_TYPE, "application/octet-stream")
        .header("X-Filename", "binary%00safe.bin")
        .body(payload.clone())
        .send()
        .await
        .expect("POST /api/receive");
    assert_eq!(recv_resp.status(), StatusCode::OK);
    let body: Value = recv_resp.json().await.unwrap();
    assert_eq!(body["bytes_written"], payload.len());

    let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .expect("subprocess exit timeout")
        .expect("wait ok");
    assert!(status.success(), "expected exit 0, got {status}");

    let stdout_bytes = stdout_task.await.unwrap();
    assert_eq!(stdout_bytes.len(), payload.len());
    assert_eq!(sha256_hex(&stdout_bytes), expected_sha);
}

fn create_dir_symlink(target: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_dir(target, link).is_ok()
    }
}

fn create_file_symlink(target: &Path, link: &Path) -> bool {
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
async fn tus_stalled_patch_body_times_out_with_408_and_releases_permits() {
    let drop_dir = tempfile::tempdir().expect("tempdir");
    let cli = Cli::try_parse_from([
        "lanpipe",
        "--bind",
        "127.0.0.1",
        "--port",
        "0",
        "--drop",
        drop_dir.path().to_str().unwrap(),
    ])
    .expect("parse cli");
    let mut cfg = cli.resolve_config(true).expect("resolve cfg");
    cfg.body_read_timeout = Duration::from_millis(400);
    let state = AppState::new(cfg).expect("app state");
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

    let payload = vec![0x42u8; 1000];
    let create = tus_create_upload(
        &client,
        &server,
        &cookie,
        payload.len() as u64,
        &meta_filename_and_rel("stalled.bin", None),
    )
    .await;
    assert_eq!(create.status(), StatusCode::CREATED);
    let location = create
        .headers()
        .get(LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();

    // Open raw TCP stream, declare Content-Length: 1000, send zero body bytes.
    let mut tcp = TcpStream::connect(server.addr)
        .await
        .expect("connect raw tcp");
    let req_head = format!(
        "PATCH {location} HTTP/1.1\r\n\
         Host: {}\r\n\
         Cookie: {cookie}\r\n\
         Tus-Resumable: 1.0.0\r\n\
         Content-Type: application/offset+octet-stream\r\n\
         Upload-Offset: 0\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n",
        server.addr,
        payload.len()
    );
    tcp.write_all(req_head.as_bytes()).await.unwrap();
    tcp.flush().await.unwrap();

    let mut resp_buf = Vec::new();
    let mut tmp = [0u8; 1024];
    let read_res = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match tokio::io::AsyncReadExt::read(&mut tcp, &mut tmp).await {
                Ok(0) => break,
                Ok(n) => {
                    resp_buf.extend_from_slice(&tmp[..n]);
                    if resp_buf.windows(2).any(|w| w == b"\r\n") {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    })
    .await;
    assert!(read_res.is_ok(), "server did not time out stalled PATCH");
    let resp_text = String::from_utf8_lossy(&resp_buf);
    let first_line = resp_text.lines().next().unwrap_or("");
    assert!(
        first_line.contains("408"),
        "expected HTTP 408 status line, got {first_line:?}"
    );
    drop(tcp);

    // Poll until handler cleanup drops permit & write lock.
    let release_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < release_deadline {
        if server.state.transfer_permits.available_permits()
            == lanpipe::state::MAX_CONCURRENT_TRANSFERS
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        server.state.transfer_permits.available_permits(),
        lanpipe::state::MAX_CONCURRENT_TRANSFERS
    );

    let head = client
        .head(format!("{}{location}", server.base_url()))
        .header(COOKIE, &cookie)
        .header("Tus-Resumable", "1.0.0")
        .send()
        .await
        .unwrap();
    assert_eq!(head.status(), StatusCode::OK);
    assert_eq!(
        head.headers()
            .get("Upload-Offset")
            .and_then(|v| v.to_str().ok()),
        Some("0")
    );

    // Follow-up full PATCH must succeed and finalize cleanly.
    let patch = client
        .patch(format!("{}{location}", server.base_url()))
        .header(COOKIE, &cookie)
        .header("Tus-Resumable", "1.0.0")
        .header(CONTENT_TYPE, "application/offset+octet-stream")
        .header("Upload-Offset", "0")
        .body(payload.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(patch.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        tokio::fs::read(drop_dir.path().join("stalled.bin"))
            .await
            .unwrap(),
        payload
    );

    server.shutdown().await;
}

#[tokio::test]
async fn tus_rejects_oversized_patch_duplicate_metadata_and_missing_upload_id() {
    let drop_dir = tempfile::tempdir().expect("temp drop dir");
    let server = TestServer::start(&["--drop", drop_dir.path().to_str().unwrap()]).await;
    let client = raw_client();
    let cookie = join_cookie(&client, &server, "lanpipe-tus-edge/1.0").await;

    // Duplicate Upload-Metadata keys -> 400 BAD_REQUEST
    let dup_meta = format!(
        "filename {},filename {}",
        B64.encode("a.txt"),
        B64.encode("b.txt")
    );
    let dup_resp = tus_create_upload(&client, &server, &cookie, 4, &dup_meta).await;
    assert_eq!(dup_resp.status(), StatusCode::BAD_REQUEST);
    let dup_json: Value = dup_resp.json().await.unwrap();
    assert_eq!(dup_json["error"]["code"], "BAD_REQUEST");

    // Duplicate Upload-Length header across multiple lines -> 400 BAD_REQUEST
    let mut dup_len_hdrs = reqwest::header::HeaderMap::new();
    dup_len_hdrs.insert(COOKIE, cookie.parse().unwrap());
    dup_len_hdrs.insert("Tus-Resumable", "1.0.0".parse().unwrap());
    dup_len_hdrs.append("Upload-Length", "4".parse().unwrap());
    dup_len_hdrs.append("Upload-Length", "8".parse().unwrap());
    dup_len_hdrs.insert(
        "Upload-Metadata",
        meta_filename_and_rel("dup-len.bin", None).parse().unwrap(),
    );
    let dup_len_resp = client
        .post(format!("{}/api/uploads", server.base_url()))
        .headers(dup_len_hdrs)
        .send()
        .await
        .unwrap();
    assert_eq!(dup_len_resp.status(), StatusCode::BAD_REQUEST);

    // Duplicate Upload-Metadata keys split across multiple header lines -> 400 BAD_REQUEST
    let mut split_meta_hdrs = reqwest::header::HeaderMap::new();
    split_meta_hdrs.insert(COOKIE, cookie.parse().unwrap());
    split_meta_hdrs.insert("Tus-Resumable", "1.0.0".parse().unwrap());
    split_meta_hdrs.insert("Upload-Length", "4".parse().unwrap());
    split_meta_hdrs.append(
        "Upload-Metadata",
        format!("filename {}", B64.encode("a.txt")).parse().unwrap(),
    );
    split_meta_hdrs.append(
        "Upload-Metadata",
        format!("filename {}", B64.encode("b.txt")).parse().unwrap(),
    );
    let split_meta_resp = client
        .post(format!("{}/api/uploads", server.base_url()))
        .headers(split_meta_hdrs)
        .send()
        .await
        .unwrap();
    assert_eq!(split_meta_resp.status(), StatusCode::BAD_REQUEST);

    // Nonexistent upload ID -> 404 NOT_FOUND on HEAD, PATCH, and DELETE
    let missing_url = format!("{}/api/uploads/u_does_not_exist", server.base_url());
    let head_missing = client
        .head(&missing_url)
        .header(COOKIE, &cookie)
        .header("Tus-Resumable", "1.0.0")
        .send()
        .await
        .unwrap();
    assert_eq!(head_missing.status(), StatusCode::NOT_FOUND);
    let patch_missing = client
        .patch(&missing_url)
        .header(COOKIE, &cookie)
        .header("Tus-Resumable", "1.0.0")
        .header(CONTENT_TYPE, "application/offset+octet-stream")
        .header("Upload-Offset", "0")
        .body(b"abc".to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(patch_missing.status(), StatusCode::NOT_FOUND);
    let del_missing = client
        .delete(&missing_url)
        .header(COOKIE, &cookie)
        .header("Tus-Resumable", "1.0.0")
        .send()
        .await
        .unwrap();
    assert_eq!(del_missing.status(), StatusCode::NOT_FOUND);

    // PATCH exceeding declared Upload-Length -> 413 PAYLOAD_TOO_LARGE
    let create = tus_create_upload(
        &client,
        &server,
        &cookie,
        4,
        &meta_filename_and_rel("small.bin", None),
    )
    .await;
    assert_eq!(create.status(), StatusCode::CREATED);
    let loc = create
        .headers()
        .get(LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let too_big = client
        .patch(format!("{}{loc}", server.base_url()))
        .header(COOKIE, &cookie)
        .header("Tus-Resumable", "1.0.0")
        .header(CONTENT_TYPE, "application/offset+octet-stream")
        .header("Upload-Offset", "0")
        .body(vec![0xAB_u8; 8])
        .send()
        .await
        .unwrap();
    assert_eq!(too_big.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let big_json: Value = too_big.json().await.unwrap();
    assert_eq!(big_json["error"]["code"], "PAYLOAD_TOO_LARGE");

    // Dropped .html file must be served as application/octet-stream attachment, never text/html.
    let html_body = b"<script>alert(1)</script>".to_vec();
    let html_create = tus_create_upload(
        &client,
        &server,
        &cookie,
        html_body.len() as u64,
        &meta_filename_and_rel("xss.html", None),
    )
    .await;
    assert_eq!(html_create.status(), StatusCode::CREATED);
    let html_loc = html_create
        .headers()
        .get(LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let html_patch = client
        .patch(format!("{}{html_loc}", server.base_url()))
        .header(COOKIE, &cookie)
        .header("Tus-Resumable", "1.0.0")
        .header(CONTENT_TYPE, "application/offset+octet-stream")
        .header("Upload-Offset", "0")
        .body(html_body.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(html_patch.status(), StatusCode::NO_CONTENT);

    let files_json: Value = client
        .get(format!("{}/api/files", server.base_url()))
        .header(COOKIE, &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let dropped_id = files_json["received"][0]["id"].as_str().unwrap();
    let dl = client
        .get(format!("{}/api/files/{dropped_id}", server.base_url()))
        .header(COOKIE, &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(dl.status(), StatusCode::OK);
    assert_eq!(
        dl.headers().get(CONTENT_TYPE).and_then(|v| v.to_str().ok()),
        Some("application/octet-stream")
    );
    let cd = dl
        .headers()
        .get(reqwest::header::CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(cd.starts_with("attachment;"), "unexpected CD header: {cd}");
    assert_eq!(dl.bytes().await.unwrap().as_ref(), html_body.as_slice());

    server.shutdown().await;
}

#[tokio::test]
async fn tus_rejects_chunked_overflow_concurrent_patch_and_bidi_filename() {
    let drop_dir = tempfile::tempdir().expect("tempdir");
    let server = TestServer::start(&["--drop", drop_dir.path().to_str().unwrap()]).await;
    let client = raw_client();
    let cookie = join_cookie(&client, &server, "curl/8.0").await;

    // 1. BiDi override in Upload-Metadata filename is rejected with 400 BAD_PATH.
    let bidi = tus_create_upload(
        &client,
        &server,
        &cookie,
        10,
        &meta_filename_and_rel("photo\u{202E}gnp.exe", None),
    )
    .await;
    assert_eq!(bidi.status(), StatusCode::BAD_REQUEST);
    let bidi_body: Value = bidi.json().await.unwrap();
    assert_eq!(bidi_body["error"]["code"], "BAD_PATH");

    // 2. Chunked PATCH without Content-Length exceeding Upload-Length returns 413.
    let created = tus_create_upload(
        &client,
        &server,
        &cookie,
        16,
        &meta_filename_and_rel("small.bin", None),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let location = created
        .headers()
        .get(LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();

    let mut tcp = TcpStream::connect(server.addr).await.unwrap();
    let overflow_chunk = b"01234567890123456789"; // 20 bytes > 16
    let chunked_req = format!(
        "PATCH {location} HTTP/1.1\r\n\
         Host: {}\r\n\
         Cookie: {cookie}\r\n\
         Tus-Resumable: 1.0.0\r\n\
         Content-Type: application/offset+octet-stream\r\n\
         Upload-Offset: 0\r\n\
         Transfer-Encoding: chunked\r\n\
         Connection: close\r\n\r\n\
         {:x}\r\n{}\r\n0\r\n\r\n",
        server.addr,
        overflow_chunk.len(),
        std::str::from_utf8(overflow_chunk).unwrap()
    );
    tcp.write_all(chunked_req.as_bytes()).await.unwrap();
    tcp.flush().await.unwrap();
    let mut resp_buf = Vec::new();
    let _ = tokio::time::timeout(
        Duration::from_secs(2),
        tokio::io::AsyncReadExt::read_to_end(&mut tcp, &mut resp_buf),
    )
    .await;
    let resp_str = String::from_utf8_lossy(&resp_buf);
    let status_line = resp_str.lines().next().unwrap_or("");
    assert!(
        status_line.contains("413"),
        "expected 413 Payload Too Large status line for chunked overflow, got: {resp_str}"
    );

    // 3. Concurrent PATCH requests serialize on write_lock so the second gets 409 OFFSET_MISMATCH.
    let conc_created = tus_create_upload(
        &client,
        &server,
        &cookie,
        100,
        &meta_filename_and_rel("conc.bin", None),
    )
    .await;
    assert_eq!(conc_created.status(), StatusCode::CREATED);
    let conc_loc = conc_created
        .headers()
        .get(LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let p1_body = vec![0xAAu8; 50];
    let p2_body = vec![0xBBu8; 50];
    let (r1, r2) = tokio::join!(
        client
            .patch(format!("{}{conc_loc}", server.base_url()))
            .header(COOKIE, &cookie)
            .header("Tus-Resumable", "1.0.0")
            .header(CONTENT_TYPE, "application/offset+octet-stream")
            .header("Upload-Offset", "0")
            .body(p1_body)
            .send(),
        client
            .patch(format!("{}{conc_loc}", server.base_url()))
            .header(COOKIE, &cookie)
            .header("Tus-Resumable", "1.0.0")
            .header(CONTENT_TYPE, "application/offset+octet-stream")
            .header("Upload-Offset", "0")
            .body(p2_body)
            .send(),
    );
    let mut statuses = [r1.unwrap().status(), r2.unwrap().status()];
    statuses.sort_by_key(|s| s.as_u16());
    assert_eq!(statuses, [StatusCode::NO_CONTENT, StatusCode::CONFLICT]);

    server.shutdown().await;
}
