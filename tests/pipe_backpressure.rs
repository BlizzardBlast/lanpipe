use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use clap::Parser;
use futures_util::StreamExt;
use reqwest::header::{COOKIE, SET_COOKIE, USER_AGENT};
use reqwest::{Client, StatusCode};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::Notify;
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
    async fn start_pipe(extra_args: &[&str]) -> Self {
        let mut full_args = vec!["lanpipe", "--bind", "127.0.0.1", "--port", "0"];
        full_args.extend_from_slice(extra_args);
        let cli = Cli::try_parse_from(full_args).expect("valid test CLI args");
        // Non-TTY stdin activates Pipe Out mode (`FR-1.1` / `FR-4.1`).
        let config = cli.resolve_config(false).expect("valid session config");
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

async fn join_cookie(client: &Client, base_url: &str, token: &str) -> String {
    let resp = client
        .get(format!("{base_url}/join?t={token}"))
        .header(USER_AGENT, "lanpipe-test/1.0")
        .send()
        .await
        .expect("join request");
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
    ws_url: &str,
    origin: &str,
    cookie: &str,
) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>> {
    let mut req = ws_url.into_client_request().expect("ws request");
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
    let msg = tokio::time::timeout(Duration::from_secs(5), stream.next())
        .await
        .expect("ws recv timeout")
        .expect("ws stream open")
        .expect("ws message");
    match msg {
        WsMessage::Text(text) => serde_json::from_str(&text).expect("valid JSON ws frame"),
        other => panic!("unexpected ws message: {other:?}"),
    }
}

#[tokio::test]
async fn bounded_ring_buffer_and_late_join_zero_gap_zero_duplicate() {
    let server = TestServer::start_pipe(&["--pipe-buffer-lines", "5000"]).await;
    let hub = server.state.pipe.as_ref().expect("pipe hub active").clone();

    // Push 6,000 lines before any peer connects (exceeds 5,000-line ring cap).
    for i in 1..=6_000_u64 {
        hub.push_line(format!("line {i}"));
    }

    let client = raw_client();
    let cookie = join_cookie(&client, &server.base_url(), server.state.auth.join_token()).await;
    let mut ws = connect_ws(&server.ws_url(), &server.base_url(), &cookie).await;

    let hello = next_ws_json(&mut ws).await;
    assert_eq!(hello["type"], "hello");

    let backlog = next_ws_json(&mut ws).await;
    assert_eq!(backlog["type"], "pipe_backlog");
    let backlog_frames = backlog["payload"]["frames"].as_array().unwrap();
    assert_eq!(backlog_frames.len(), 5_000);
    assert_eq!(backlog_frames[0]["seq"], 1_001);
    assert_eq!(backlog_frames[0]["text"], "line 1001");
    assert_eq!(backlog_frames[4_999]["seq"], 6_000);
    assert_eq!(backlog_frames[4_999]["text"], "line 6000");
    assert_eq!(backlog["payload"]["last_seq"], 6_000);
    assert_eq!(backlog["payload"]["eof"], false);

    // Push 50 live lines and EOF; verify exact contiguous handoff with zero gaps/duplicates.
    for i in 6_001..=6_050_u64 {
        hub.push_line(format!("line {i}"));
    }
    hub.mark_eof();

    let mut live_seqs = Vec::new();
    let got_eof;
    loop {
        let msg = next_ws_json(&mut ws).await;
        match msg["type"].as_str().unwrap() {
            "pipe_chunk" => {
                let frames = msg["payload"]["frames"].as_array().unwrap();
                assert!(frames.len() <= 32, "batch exceeded 32-frame limit");
                for f in frames {
                    live_seqs.push(f["seq"].as_u64().unwrap());
                }
            }
            "pipe_eof" => {
                got_eof = msg["payload"]["total_frames"].as_u64().unwrap();
                break;
            }
            other => panic!("unexpected ws event: {other}"),
        }
    }

    let expected_live: Vec<u64> = (6_001..=6_050).collect();
    assert_eq!(live_seqs, expected_live);
    assert_eq!(got_eof, 6_050);

    server.shutdown().await;
}

#[tokio::test]
async fn concurrent_producer_late_join_handoff_has_zero_gaps_or_duplicates() {
    let server = TestServer::start_pipe(&["--pipe-buffer-lines", "5000"]).await;
    let hub = server.state.pipe.as_ref().expect("pipe hub active").clone();

    let producer_hub = Arc::clone(&hub);
    let started = Arc::new(Notify::new());
    let started_tx = Arc::clone(&started);
    let producer = tokio::spawn(async move {
        for i in 1..=2_500_u64 {
            producer_hub.push_line(format!("stream-{i}"));
            if i == 50 {
                started_tx.notify_one();
            }
            if i % 25 == 0 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
        producer_hub.mark_eof();
    });

    // Wait deterministically until producer has emitted initial lines so WS joins mid-stream.
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .expect("producer did not emit initial lines");

    let client = raw_client();
    let cookie = join_cookie(&client, &server.base_url(), server.state.auth.join_token()).await;
    let mut ws = connect_ws(&server.ws_url(), &server.base_url(), &cookie).await;

    let hello = next_ws_json(&mut ws).await;
    assert_eq!(hello["type"], "hello");

    let mut seen_seqs = Vec::new();
    let mut backlog_eof = false;
    loop {
        let msg = next_ws_json(&mut ws).await;
        match msg["type"].as_str().unwrap() {
            "pipe_backlog" => {
                for f in msg["payload"]["frames"].as_array().unwrap() {
                    seen_seqs.push(f["seq"].as_u64().unwrap());
                }
                backlog_eof = msg["payload"]["eof"].as_bool().unwrap();
                if backlog_eof {
                    break;
                }
            }
            "pipe_chunk" => {
                for f in msg["payload"]["frames"].as_array().unwrap() {
                    seen_seqs.push(f["seq"].as_u64().unwrap());
                }
            }
            "pipe_eof" => {
                assert_eq!(msg["payload"]["total_frames"], 2_500);
                break;
            }
            other => panic!("unexpected ws event: {other}"),
        }
    }

    producer.await.unwrap();
    assert!(!seen_seqs.is_empty());
    let first = seen_seqs[0];
    let expected: Vec<u64> = (first..=2_500).collect();
    assert_eq!(seen_seqs, expected);
    let _ = backlog_eof;

    server.shutdown().await;
}

#[tokio::test]
async fn burst_500k_lines_triggers_pipe_lagged_without_stalling_producer() {
    let server = TestServer::start_pipe(&["--pipe-buffer-lines", "5000"]).await;
    let hub = server.state.pipe.as_ref().expect("pipe hub active").clone();

    let client = raw_client();
    let cookie = join_cookie(&client, &server.base_url(), server.state.auth.join_token()).await;
    let mut stalled_ws = connect_ws(&server.ws_url(), &server.base_url(), &cookie).await;

    assert_eq!(next_ws_json(&mut stalled_ws).await["type"], "hello");
    let backlog = next_ws_json(&mut stalled_ws).await;
    assert_eq!(backlog["type"], "pipe_backlog");

    // Do NOT read from `stalled_ws` while bursting 500,000 lines (`FR-4.3` / `T-PIPE-02`).
    let burst_start = Instant::now();
    for i in 1..=500_000_u64 {
        hub.push_line(format!("burst line {i} payload"));
    }
    let burst_elapsed = burst_start.elapsed();
    assert!(
        burst_elapsed < Duration::from_secs(10),
        "producer stalled on slow subscriber: {burst_elapsed:?}"
    );

    // Yield briefly so the WS task encounters broadcast Lagged, then push live tail + EOF.
    tokio::time::sleep(Duration::from_millis(50)).await;
    for i in 500_001..=500_005_u64 {
        hub.push_line(format!("tail line {i}"));
    }
    hub.mark_eof();

    let mut lagged_count = 0_u64;
    let mut skipped_total = 0_u64;
    let mut tail_seqs = Vec::new();
    let got_eof;

    loop {
        let msg = tokio::time::timeout(Duration::from_secs(10), stalled_ws.next())
            .await
            .expect("stalled ws drain timeout")
            .expect("stalled ws open")
            .expect("stalled ws frame");
        let WsMessage::Text(raw) = msg else {
            continue;
        };
        let parsed: Value = serde_json::from_str(&raw).expect("valid ws JSON");
        match parsed["type"].as_str().unwrap() {
            "pipe_lagged" => {
                lagged_count += 1;
                skipped_total += parsed["payload"]["skipped_frames"].as_u64().unwrap();
            }
            "pipe_chunk" => {
                for f in parsed["payload"]["frames"].as_array().unwrap() {
                    let seq = f["seq"].as_u64().unwrap();
                    if seq > 500_000 {
                        tail_seqs.push(seq);
                    }
                }
            }
            "pipe_eof" => {
                got_eof = parsed["payload"]["total_frames"].as_u64().unwrap();
                break;
            }
            other => panic!("unexpected ws event: {other}"),
        }
    }

    assert!(
        lagged_count >= 1,
        "expected pipe_lagged banner for slow client"
    );
    assert!(skipped_total > 0, "expected skipped_frames > 0");
    assert_eq!(tail_seqs, vec![500_001, 500_002, 500_003, 500_004, 500_005]);
    assert_eq!(got_eof, 500_005);

    server.shutdown().await;
}

#[tokio::test]
async fn cli_binary_pipe_out_streams_stdin_writes_zero_stdout_and_stays_alive_after_eof() {
    let bin = env!("CARGO_BIN_EXE_lanpipe");
    let mut child = Command::new(bin)
        .args([
            "--bind",
            "127.0.0.1",
            "--port",
            "0",
            "--no-qr",
            "--quiet",
            "--ttl",
            "3s",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn lanpipe in pipe out mode");

    {
        let mut child_stdin = child.stdin.take().expect("piped stdin");
        child_stdin
            .write_all(b"hello from pipe\r\n\x1b[32mgreen ansi\x1b[0m\n")
            .await
            .expect("write stdin");
        child_stdin.flush().await.expect("flush stdin");
        // Dropping `child_stdin` closes pipe -> EOF.
    }

    let stderr = child.stderr.take().expect("stderr");
    let mut stderr_reader = BufReader::new(stderr);
    let mut join_url = String::new();
    tokio::time::timeout(
        Duration::from_secs(5),
        stderr_reader.read_line(&mut join_url),
    )
    .await
    .expect("timed out reading quiet join URL from stderr")
    .expect("read quiet join URL from stderr");
    let join_url = join_url.trim().to_owned();
    assert!(
        join_url.starts_with("http://127.0.0.1:"),
        "unexpected join url on stderr: {join_url}"
    );

    let (base_url, _rest) = join_url.split_once("/join?t=").expect("join URL format");
    let base_url = base_url.to_owned();
    let ws_url = format!("{}/ws", base_url.replacen("http://", "ws://", 1));

    let client = raw_client();
    let resp = client
        .get(&join_url)
        .header(USER_AGENT, "lanpipe-e2e/1.0")
        .send()
        .await
        .expect("join GET");
    assert_eq!(resp.status(), StatusCode::SEE_OTHER);
    let cookie = resp
        .headers()
        .get(SET_COOKIE)
        .expect("Set-Cookie")
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();

    let session_resp = client
        .get(format!("{base_url}/api/session"))
        .header(COOKIE, &cookie)
        .send()
        .await
        .expect("get /api/session");
    assert_eq!(session_resp.status(), StatusCode::OK);
    let session_json: Value = session_resp.json().await.expect("session json");
    assert_eq!(session_json["capabilities"]["pipe_out"], true);
    assert_eq!(session_json["primary_tab"], "pipe");
    assert_eq!(session_json["limits"]["pipe_buffer_lines"], 5000);

    let mut ws = connect_ws(&ws_url, &base_url, &cookie).await;
    assert_eq!(next_ws_json(&mut ws).await["type"], "hello");

    let mut texts = Vec::new();
    let mut eof_seen = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        let msg = next_ws_json(&mut ws).await;
        match msg["type"].as_str().unwrap() {
            "pipe_backlog" => {
                for f in msg["payload"]["frames"].as_array().unwrap() {
                    texts.push(f["text"].as_str().unwrap().to_owned());
                }
                if msg["payload"]["eof"].as_bool().unwrap() {
                    eof_seen = true;
                    break;
                }
            }
            "pipe_chunk" => {
                for f in msg["payload"]["frames"].as_array().unwrap() {
                    texts.push(f["text"].as_str().unwrap().to_owned());
                }
            }
            "pipe_eof" => {
                eof_seen = true;
                break;
            }
            _ => {}
        }
    }

    assert!(eof_seen, "expected EOF from closed stdin");
    assert_eq!(
        texts,
        vec![
            "hello from pipe".to_owned(),
            "\x1b[32mgreen ansi\x1b[0m".to_owned()
        ]
    );

    // Server must remain alive after EOF until `--ttl 3s` expires, then exit 0 with empty stdout.
    let mut child_stdout = child.stdout.take().expect("stdout");
    let (status, out_bytes) = tokio::time::timeout(Duration::from_secs(8), async {
        let mut stderr_tail = String::new();
        let _ = stderr_reader.read_to_string(&mut stderr_tail).await;
        let mut out_bytes = Vec::new();
        let _ = child_stdout.read_to_end(&mut out_bytes).await;
        let status = child.wait().await.expect("wait child");
        (status, out_bytes)
    })
    .await
    .expect("lanpipe did not exit after TTL");

    assert!(status.success(), "expected clean TTL exit, got {status:?}");
    assert!(
        out_bytes.is_empty(),
        "stdout must be strictly empty in pipe_out mode (ADR-006)"
    );
}

#[tokio::test]
async fn cli_binary_pipe_out_exits_promptly_on_ttl_while_stdin_remains_open() {
    let bin = env!("CARGO_BIN_EXE_lanpipe");
    let mut child = Command::new(bin)
        .args([
            "--bind",
            "127.0.0.1",
            "--port",
            "0",
            "--no-qr",
            "--quiet",
            "--ttl",
            "1s",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn lanpipe with open stdin");

    // Keep `child_stdin` open (do NOT drop) to simulate a silent/long-running upstream pipe like `tail -f`.
    let mut child_stdin = child.stdin.take().expect("piped stdin");
    child_stdin
        .write_all(b"still open\n")
        .await
        .expect("write initial line");
    child_stdin.flush().await.expect("flush initial line");

    let stderr = child.stderr.take().expect("stderr");
    let mut stderr_reader = BufReader::new(stderr);
    let mut join_url = String::new();
    tokio::time::timeout(
        Duration::from_secs(5),
        stderr_reader.read_line(&mut join_url),
    )
    .await
    .expect("timed out reading join URL from stderr")
    .expect("read join URL from stderr");
    assert!(join_url.trim().starts_with("http://127.0.0.1:"));

    let mut child_stdout = child.stdout.take().expect("stdout");
    let (status, out_bytes) = tokio::time::timeout(Duration::from_secs(5), async {
        let mut stderr_tail = String::new();
        let _ = stderr_reader.read_to_string(&mut stderr_tail).await;
        let mut out_bytes = Vec::new();
        let _ = child_stdout.read_to_end(&mut out_bytes).await;
        let status = child.wait().await.expect("wait child");
        (status, out_bytes)
    })
    .await
    .expect("lanpipe hung during shutdown while stdin remained open");

    drop(child_stdin);
    assert!(
        status.success(),
        "expected clean exit code 0, got {status:?}"
    );
    assert!(
        out_bytes.is_empty(),
        "stdout must remain strictly empty (ADR-006)"
    );
}
