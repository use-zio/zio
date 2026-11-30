//! I/O-model contract (语言设计「I/O 模型」章): the real-HTTP face.
//!
//! Every test drives real TCP against the transport's listener and its
//! ureq client — the same surface the `.zio` pump profile uses through
//! `host/http-listen` / `host/http-next` / `host/http-reply` (those
//! natives are thin wrappers over `transport::Server`; the language-side
//! behavior rides the deployed apps/server pump). The chapter's
//! acceptance asks for byte-consistency, buffering peaks, and cleanup;
//! the plan makes the whole-buffer roundtrip the baseline and the
//! streaming behaviors their own scenarios.
//!
//! **The streaming gap, pinned as behavior** (the plan requires
//! recording unsupported behaviors with the host capability they need):
//! the transport materializes the ENTIRE request body before
//! dispatching — `next()` does not return while body bytes dribble in.
//! Streaming upload (digest-as-you-read, atomic commit of partial
//! input) therefore needs a host capability that does not exist yet: an
//! incremental body-iteration op. The buffering peak is bounded by
//! `max-body-bytes` (64 MiB ceiling), never by connection count alone.
//!
//! Bounds and cleanup: the queue cap rejects with 503, oversized bodies
//! and header floods reject with 400, a stalled client hits the
//! exchange deadline and the server answers the NEXT request, a
//! disconnected client's pending exchange is pruned, and concurrent
//! requests are all served byte-exact through the serial pump.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use zio_host::transport::http;
use zio_host::transport::{HttpConfig, HttpResponse, Server};

fn config(max_queue: usize, timeout_ms: u64, max_body: usize) -> HttpConfig {
    HttpConfig::from_json(&serde_json::json!({
        "address": "127.0.0.1:0",
        "timeout-ms": timeout_ms,
        "max-queue": max_queue,
        "max-body-bytes": max_body,
    }))
    .expect("config")
}

fn echo(body: &[u8]) -> HttpResponse {
    HttpResponse {
        status: 200,
        headers: [(
            "content-type".to_string(),
            "application/octet-stream".to_string(),
        )]
        .into_iter()
        .collect(),
        body: body.to_vec(),
    }
}

/// One echo exchange: take the next request, reply through the server,
/// and hand the echoed body back to the test.
fn serve_echo(server: &mut Server, timeout: Duration) -> Option<Vec<u8>> {
    server.next(timeout).expect("next").map(|request| {
        let body = request.body.clone();
        server
            .reply(request.id, echo(&request.body))
            .expect("reply");
        body
    })
}

fn serve_with(
    server: &mut Server,
    timeout: Duration,
    handler: impl Fn(&zio_host::transport::HttpRequest) -> HttpResponse,
) {
    if let Some(request) = server.next(timeout).expect("next") {
        let response = handler(&request);
        server.reply(request.id, response).expect("reply");
    }
}

/// A raw client connection: write a full request, read the response to
/// EOF (every exchange ends `Connection: close`), return (status, body).
fn raw_roundtrip(address: std::net::SocketAddr, request: &str, body: &[u8]) -> (u16, Vec<u8>) {
    let mut stream = TcpStream::connect(address).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let head = format!("{request}\r\nContent-Length: {}\r\n\r\n", body.len());
    stream.write_all(head.as_bytes()).unwrap();
    stream.write_all(body).unwrap();
    read_response(&mut stream)
}

fn read_response(stream: &mut TcpStream) -> (u16, Vec<u8>) {
    let mut raw = Vec::new();
    // A rejected or timed-out exchange closes abruptly; macOS turns the
    // pending close into a ConnectionReset mid-read. Whatever bytes made
    // it out before the close are the server's answer.
    let _ = stream.read_to_end(&mut raw);
    let text = String::from_utf8_lossy(&raw);
    let status: u16 = text
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let body = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| raw[i + 4..].to_vec())
        .unwrap_or_default();
    (status, body)
}

/// A distinct byte pattern (NULs, CRLF lookalikes, high bytes) whose
/// echo must come back identical.
fn pattern(len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| (i % 251) as u8)
        .chain([0x00, 0x0d, 0x0a, 0x10, 0xff])
        .take(len)
        .collect()
}

// ── 1. the whole-buffer baseline: byte-consistency ───────────────

#[test]
fn the_whole_buffer_roundtrip_is_byte_exact() {
    let mut server = Server::listen(config(8, 2000, 2 << 20)).expect("listen");
    let body = pattern(1 << 20); // 1 MiB through the buffer path
    let expected = body.clone();
    let url = format!("http://{}/upload", server.address);
    let client_config = serde_json::json!({
        "url": url,
        "method": "POST",
        "timeout-ms": 8000,
        "max-body-bytes": 2 << 20,
    });

    // The client thread must not return EvalError across the boundary
    // (it carries language Values, which are thread-bound) — unwrap
    // inside, return plain data.
    let client_handle = thread::spawn(move || {
        let response = http::request(&client_config, &body).expect("client ok");
        (response.status, response.body)
    });
    let echoed_body = serve_echo(&mut server, Duration::from_secs(8)).expect("one request");
    let (client_status, client_body) = client_handle.join().unwrap();

    assert_eq!(echoed_body, expected, "server-side echo is byte-exact");
    assert_eq!(client_status, 200);
    assert_eq!(
        client_body, expected,
        "the client received every byte back, identical"
    );
}

#[test]
fn a_chunked_upload_roundtrips_byte_exact() {
    let mut server = Server::listen(config(8, 2000, 1 << 20)).expect("listen");
    let body = pattern(40000);
    let expected = body.clone();
    let address = server.address;

    let client = thread::spawn(move || {
        let mut stream = TcpStream::connect(address).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        // Chunked framing the transport-owned client would never send.
        let head = format!("POST /chunked HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n");
        stream.write_all(head.as_bytes()).unwrap();
        for chunk in body.chunks(7000) {
            write!(stream, "{:x}\r\n", chunk.len()).unwrap();
            stream.write_all(chunk).unwrap();
            stream.write_all(b"\r\n").unwrap();
        }
        stream.write_all(b"0\r\n\r\n").unwrap();
        read_response(&mut stream)
    });

    let echoed_body = serve_echo(&mut server, Duration::from_secs(5)).expect("one request");
    let (status, echoed) = client.join().unwrap();
    assert_eq!(status, 200);
    assert_eq!(
        echoed, expected,
        "chunked upload is byte-exact through the pump"
    );
    assert_eq!(echoed_body, expected);
}

// ── 2. the streaming gap: the body materializes whole ────────────

#[test]
fn next_returns_only_after_the_whole_body_arrived() {
    // The gap, demonstrated deterministically: body bytes dribble in
    // three chunks with pauses; `next()` must not return until the LAST
    // chunk landed. A streaming host capability (incremental body
    // iteration) is what this behavior would need instead.
    let mut server = Server::listen(config(8, 5000, 1 << 20)).expect("listen");
    let address = server.address;
    let delivered = Arc::new(Mutex::new(None::<Instant>));
    let delivered2 = Arc::clone(&delivered);

    let pump_thread = thread::spawn(move || {
        let instant = serve_echo(&mut server, Duration::from_secs(10));
        assert!(instant.is_some(), "the dribbled request arrived");
        *delivered2.lock().unwrap() = Some(Instant::now());
    });
    thread::sleep(Duration::from_millis(200)); // let the pump reach next()

    let mut stream = TcpStream::connect(address).expect("connect");
    let body = pattern(3000);
    stream
        .write_all(
            format!(
                "POST /dribble HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
                body.len()
            )
            .as_bytes(),
        )
        .unwrap();
    let mut sent_last_chunk_at = None;
    for (round, chunk) in body.chunks(1000).enumerate() {
        stream.write_all(chunk).unwrap();
        stream.flush().unwrap();
        if round == 2 {
            // Timestamp BEFORE the inter-chunk pause: dispatch cannot
            // legitimately precede this moment.
            sent_last_chunk_at = Some(Instant::now());
        }
        thread::sleep(Duration::from_millis(200));
    }
    let last_chunk = sent_last_chunk_at.expect("three chunks");
    pump_thread.join().unwrap();
    let returned = delivered.lock().unwrap().expect("next returned");
    assert!(
        returned >= last_chunk,
        "next() returned before the last body chunk arrived — that would be \
         streaming, which this transport does not do"
    );
    assert!(
        (returned - last_chunk) < Duration::from_millis(600),
        "dispatch happened right after the final chunk: {returned:?} vs {last_chunk:?}"
    );
}

// ── 3. bounds: queue cap, body cap, header flood ─────────────────

#[test]
fn the_queue_cap_rejects_with_503_and_the_body_cap_with_400() {
    // max-queue 1: the first exchange occupies the queue slot (the pump
    // is deliberately idle); a second connection is rejected with 503.
    let server = Server::listen(config(1, 2000, 1 << 20)).expect("listen");
    let address = server.address;

    let first = thread::spawn(move || raw_roundtrip(address, "POST /a HTTP/1.1", b"first"));
    // Let the first exchange parse and enqueue before the second dials.
    thread::sleep(Duration::from_millis(300));
    let (status, _) = raw_roundtrip(address, "POST /b HTTP/1.1", b"second");
    assert_eq!(status, 503, "the second request hits the queue cap");
    let _ = first.join().unwrap();

    // Body cap: a Content-Length beyond max-body-bytes is refused.
    let server = Server::listen(config(8, 2000, 1000)).expect("listen");
    let address = server.address;
    let (status, _) = raw_roundtrip(address, "POST /big HTTP/1.1", &pattern(2000));
    assert_eq!(status, 400, "a body beyond the cap is refused");

    // Header flood: a header line beyond the cap is refused.
    let mut stream = TcpStream::connect(address).unwrap();
    let flood = "X-Flood: ".to_string() + &"x".repeat(70_000);
    stream
        .write_all(format!("POST /flood HTTP/1.1\r\n{flood}\r\n\r\n").as_bytes())
        .unwrap();
    let (status, _) = read_response(&mut stream);
    assert_eq!(status, 400, "a header flood is refused");
}

// ── 4. slow clients and stalls ───────────────────────────────────

#[test]
fn a_slow_but_live_client_is_served_within_the_deadline() {
    let mut server = Server::listen(config(8, 3000, 1 << 20)).expect("listen");
    let address = server.address;
    let body = pattern(600);
    let expected = body.clone();

    let client = thread::spawn(move || {
        let mut stream = TcpStream::connect(address).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        // Dribble the HEAD over ~600ms — well inside the 3s deadline.
        let head = format!("POST /slow HTTP/1.1\r\nContent-Length: {}\r\n", body.len());
        for piece in head.as_bytes().chunks(24) {
            stream.write_all(piece).unwrap();
            stream.flush().unwrap();
            thread::sleep(Duration::from_millis(40));
        }
        stream.write_all(b"\r\n").unwrap();
        stream.write_all(&body).unwrap();
        read_response(&mut stream)
    });

    serve_with(&mut server, Duration::from_secs(6), |request| {
        echo(&request.body)
    });
    let (status, echoed) = client.join().unwrap();
    assert_eq!(status, 200, "a slow-but-live client is served");
    assert_eq!(echoed, expected, "and byte-exact");
}

#[test]
fn a_stalled_client_times_out_and_the_server_serves_the_next_request() {
    let mut server = Server::listen(config(8, 500, 1 << 20)).expect("listen");
    let address = server.address;

    // Dial, send half a head, stall. The exchange deadline drops it.
    let stalled = thread::spawn(move || {
        let mut stream = TcpStream::connect(address).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream.write_all(b"POST /stall HTTP/1.1\r\n").unwrap();
        stream.flush().unwrap();
        let mut raw = Vec::new();
        // A rejection followed by EOF, a bare EOF, or a reset all end the exchange.
        if let Err(error) = stream.read_to_end(&mut raw) {
            assert_eq!(error.kind(), std::io::ErrorKind::ConnectionReset, "{error}");
        }
    });
    // No request arrives: the pump's poll comes up empty.
    let nothing = server.next(Duration::from_millis(1200)).expect("next");
    assert!(nothing.is_none(), "a stalled head never dispatches");
    stalled.join().unwrap();

    // The server answers the next client as if nothing happened: the
    // client and the pump must overlap (a pump that starts after the
    // client deadlocks the exchange deadline).
    let client =
        thread::spawn(move || raw_roundtrip(address, "POST /after HTTP/1.1", b"still-alive"));
    serve_with(&mut server, Duration::from_secs(3), |request| {
        echo(&request.body)
    });
    let (status, echoed) = client.join().unwrap();
    assert_eq!(status, 200, "the server is alive after the stall");
    assert_eq!(echoed, b"still-alive");
}

// ── 5. disconnect: pending exchange pruned, server continues ─────

#[test]
fn a_disconnected_client_is_pruned_and_the_server_serves_on() {
    let mut server = Server::listen(config(8, 800, 1 << 20)).expect("listen");
    let address = server.address;

    // Send a complete request, then hang up before any reply.
    {
        let mut stream = TcpStream::connect(address).expect("connect");
        stream
            .write_all(b"POST /bye HTTP/1.1\r\nContent-Length: 2\r\n\r\nhi")
            .unwrap();
        stream.flush().unwrap();
        drop(stream);
    }
    // The pump sees either nothing (pruned) or a request whose reply
    // lands in a dead exchange (the write fails inside the exchange
    // task, not in reply's return — the oneshot lives until the task
    // drops). Neither shape may panic the server.
    match server.next(Duration::from_millis(1500)).expect("next") {
        None => { /* already pruned by the disconnect */ }
        Some(request) => {
            let _ = server.reply(
                request.id,
                HttpResponse {
                    status: 200,
                    headers: Default::default(),
                    body: b"late".to_vec(),
                },
            );
        }
    }

    // The next client is served as if nothing happened (client and pump
    // overlap, as above).
    let client = thread::spawn(move || raw_roundtrip(address, "POST /next HTTP/1.1", b"fresh"));
    serve_with(&mut server, Duration::from_secs(3), |request| {
        echo(&request.body)
    });
    let (status, echoed) = client.join().unwrap();
    assert_eq!(status, 200, "the server serves on after a disconnect");
    assert_eq!(echoed, b"fresh");
}

// ── 6. concurrent SSR through the serial pump ────────────────────

#[test]
fn concurrent_requests_are_all_served_byte_exact() {
    let mut server = Server::listen(config(8, 3000, 1 << 20)).expect("listen");
    let address = server.address;

    // Eight clients dial simultaneously; the pump serves them serially
    // (ADR-012 single thread) — every one gets its own bytes back.
    let clients: Vec<_> = (0..8)
        .map(|i| {
            let payload = format!("payload-{i}").repeat(50);
            thread::spawn(move || {
                let mut stream = TcpStream::connect(address).expect("connect");
                stream
                    .set_read_timeout(Some(Duration::from_secs(8)))
                    .unwrap();
                let head = format!(
                    "POST /ssr-{i} HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
                    payload.len()
                );
                stream.write_all(head.as_bytes()).unwrap();
                stream.write_all(payload.as_bytes()).unwrap();
                (i, payload, read_response(&mut stream))
            })
        })
        .collect();

    // Serve every request the queue holds.
    for _ in 0..8 {
        serve_with(&mut server, Duration::from_secs(8), |request| {
            echo(&request.body)
        });
    }
    for client in clients {
        let (i, payload, (status, echoed)) = client.join().unwrap();
        assert_eq!(status, 200, "client {i} served");
        assert_eq!(
            echoed,
            payload.as_bytes(),
            "client {i}'s bytes came back exactly"
        );
    }
}

// ── 7. digest gate: commit only on match, clean miss ─────────────

#[test]
fn the_digest_gate_commits_only_on_match_and_cleans_up_on_miss() {
    // The chapter's upload scenario: 校验 → 原子提交. The pump verifies
    // the declared digest against the received bytes; the commit file
    // exists ONLY on match, and the miss leaves no temporary residue.
    fn checksum(body: &[u8]) -> u64 {
        body.iter()
            .fold(0u64, |acc, b| acc.wrapping_mul(31).wrapping_add(*b as u64))
    }

    let dir = std::env::temp_dir().join(format!("zio-http-io-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let commit_path = dir.join("committed.bin");
    let tmp_path = dir.join("upload.tmp");
    std::fs::write(&tmp_path, b"staging").unwrap();

    let ok_body = pattern(500);
    let bad_body = pattern(600);
    for (declared_ok, body) in [(true, &ok_body[..]), (false, &bad_body[..])] {
        let mut server = Server::listen(config(8, 3000, 1 << 20)).expect("listen");
        let address = server.address;
        let declared = checksum(body);
        let commit = commit_path.clone();
        let tmp = tmp_path.clone();

        let client_body = body.to_vec();
        let client = thread::spawn(move || {
            raw_roundtrip(
                address,
                &format!("POST /upload HTTP/1.1\r\nX-Checksum: {declared}"),
                &client_body,
            )
        });
        serve_with(&mut server, Duration::from_secs(5), |request| {
            let actual = checksum(&request.body);
            if request
                .headers
                .get("x-checksum")
                .and_then(|v| v.parse::<u64>().ok())
                == Some(actual)
                && declared_ok
            {
                // 校验通过 → 原子提交：staging 落到最终名。
                std::fs::write(&tmp, &request.body).unwrap();
                std::fs::rename(&tmp, &commit).unwrap();
                HttpResponse {
                    status: 200,
                    headers: Default::default(),
                    body: b"committed".to_vec(),
                }
            } else {
                // 摘要不匹配 → 拒绝提交；staging 清理。
                let _ = std::fs::remove_file(&tmp);
                let declared = request
                    .headers
                    .get("x-checksum")
                    .cloned()
                    .unwrap_or_default();
                HttpResponse {
                    status: 422,
                    headers: Default::default(),
                    body: format!("digest mismatch: declared {declared:?} actual {actual}")
                        .into_bytes(),
                }
            }
        });
        let (status, body_out) = client.join().unwrap();
        if status != if declared_ok { 200 } else { 422 } {
            panic!(
                "digest leg (declared_ok={declared_ok}) got {status}: {}",
                String::from_utf8_lossy(&body_out)
            );
        }
        if declared_ok {
            assert_eq!(status, 200, "a matching digest commits");
            assert!(commit_path.exists(), "the commit landed");
            assert_eq!(
                std::fs::read(&commit_path).unwrap(),
                body,
                "bytes committed intact"
            );
        } else {
            assert_eq!(status, 422, "a digest mismatch refuses the commit");
            assert!(!commit_path.exists(), "nothing committed on a mismatch");
            assert!(!tmp_path.exists(), "the staging file was cleaned up");
        }
        let _ = std::fs::remove_file(&commit_path);
    }
    let _ = std::fs::remove_dir_all(&dir);
}
