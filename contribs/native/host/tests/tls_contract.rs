//! ADR-091 `upgrade-tls`: TLS as an UPGRADE of an already-authorized
//! TCP socket, over real loopback.
//!
//! The fixtures under `tests/fixtures/tls/` are TEST-ONLY: a local CA
//! and a leaf for `localhost` + `127.0.0.1`, valid for 100 years. No
//! test here reaches the network or trusts a public root.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use zio_core::io::{AsyncNetHost, NetOutcome, NetRequest, TlsMode};
use zio_host::transport::tcp::{NetLimits, NetPolicy, NetRule, TcpNet, TcpRead, TcpSocket};

const TIMEOUT: Duration = Duration::from_secs(10);

fn loopback() -> IpAddr {
    IpAddr::V4(Ipv4Addr::LOCALHOST)
}

fn net() -> Arc<TcpNet> {
    TcpNet::new(
        NetPolicy {
            connect: vec![NetRule::AnyPort(loopback())],
            listen: vec![NetRule::AnyPort(loopback())],
            accept: vec![NetRule::AnyPort(loopback())],
        },
        NetLimits::default(),
    )
}

fn pem(name: &str) -> Vec<u8> {
    let path = format!("{}/tests/fixtures/tls/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read(&path).unwrap_or_else(|error| panic!("fixture {path}: {error}"))
}

fn client_mode(roots: Vec<u8>, name: &str) -> TlsMode {
    TlsMode::Client {
        server_name: name.to_string(),
        roots: Some(roots),
    }
}

fn server_mode() -> TlsMode {
    TlsMode::Server {
        certificate: pem("leaf-cert.pem"),
        private_key: pem("leaf-key.pem"),
    }
}

/// One connected pair: a listener on an ephemeral loopback port and the
/// accepted server side.
fn pair(net: &Arc<TcpNet>) -> (TcpSocket, TcpSocket) {
    let listener = net
        .listen(SocketAddr::new(loopback(), 0))
        .expect("bind a loopback listener");
    let client = net.connect(listener.bound(), TIMEOUT).expect("connect");
    let server = listener.accept(TIMEOUT).expect("accept");
    listener.close().expect("close the listener");
    (client, server)
}

/// Submit one upgrade. Distinct owners keep the two sides independent.
fn submit(net: &Arc<TcpNet>, owner: u64, socket: u64, mode: TlsMode) {
    net.submit(
        owner,
        1,
        NetRequest::TlsUpgrade { socket, mode },
        Instant::now() + TIMEOUT,
    )
    .expect("submit a TLS upgrade");
}

fn wait_upgrade(net: &Arc<TcpNet>, owner: u64) -> NetOutcome {
    let deadline = Instant::now() + TIMEOUT + Duration::from_secs(5);
    loop {
        if let Some((_, outcome)) = net.poll(owner).into_iter().next() {
            return outcome;
        }
        assert!(Instant::now() < deadline, "the upgrade gave no outcome");
        net.wait(owner, Duration::from_millis(10));
    }
}

fn upgraded(outcome: NetOutcome) -> u64 {
    match outcome {
        NetOutcome::Upgraded { socket, .. } => socket,
        other => panic!("expected an upgrade, got {other:?}"),
    }
}

fn failure(outcome: NetOutcome) -> (String, String) {
    match outcome {
        NetOutcome::Failed(failure) => (failure.class.to_string(), failure.message),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

fn bytes(read: TcpRead) -> Vec<u8> {
    match read {
        TcpRead::Bytes(bytes) => bytes,
        other => panic!("expected bytes, got {other:?}"),
    }
}

fn assert_eof(read: TcpRead) {
    assert!(matches!(read, TcpRead::Eof), "expected EOF, got {read:?}");
}

fn assert_stream_closed(socket: &TcpSocket) {
    let error = socket
        .read(1, TIMEOUT)
        .err()
        .expect("a later operation is refused");
    let message = format!("{error}");
    assert!(message.starts_with("stream-closed:"), "{message}");
}

#[test]
fn a_client_and_a_server_upgrade_and_exchange_bytes() {
    let net = net();
    let (client, server) = pair(&net);
    submit(
        &net,
        1,
        client.id(),
        client_mode(pem("ca-cert.pem"), "localhost"),
    );
    submit(&net, 2, server.id(), server_mode());
    assert_eq!(upgraded(wait_upgrade(&net, 1)), client.id());
    assert_eq!(upgraded(wait_upgrade(&net, 2)), server.id());

    assert_eq!(client.write(b"ping", TIMEOUT).expect("client write"), 4);
    assert_eq!(
        bytes(server.read(64, TIMEOUT).expect("server read")),
        b"ping"
    );
    assert_eq!(server.write(b"pong", TIMEOUT).expect("server write"), 4);
    assert_eq!(
        bytes(client.read(64, TIMEOUT).expect("client read")),
        b"pong"
    );

    client.close().expect("close the client");
    assert_eof(server.read(64, TIMEOUT).expect("the close is EOF"));
    assert_stream_closed(&client);
}

#[test]
fn an_untrusted_root_is_a_verification_failure() {
    let net = net();
    let (client, server) = pair(&net);
    submit(
        &net,
        1,
        client.id(),
        client_mode(pem("other-ca-cert.pem"), "localhost"),
    );
    submit(&net, 2, server.id(), server_mode());
    let (class, message) = failure(wait_upgrade(&net, 1));
    assert_eq!(class, "tls-verification-failed", "{message}");
    // The peer's side is refused too; its own class is not the contract.
    let _ = wait_upgrade(&net, 2);
    assert_stream_closed(&client);
}

#[test]
fn a_wrong_host_name_is_a_verification_failure() {
    let net = net();
    let (client, server) = pair(&net);
    submit(
        &net,
        1,
        client.id(),
        client_mode(pem("ca-cert.pem"), "not-the-server.example"),
    );
    submit(&net, 2, server.id(), server_mode());
    let (class, message) = failure(wait_upgrade(&net, 1));
    assert_eq!(class, "tls-verification-failed", "{message}");
    let _ = wait_upgrade(&net, 2);
}

#[test]
fn an_ip_literal_server_name_is_verified() {
    let net = net();
    let (client, server) = pair(&net);
    submit(
        &net,
        1,
        client.id(),
        client_mode(pem("ca-cert.pem"), "127.0.0.1"),
    );
    submit(&net, 2, server.id(), server_mode());
    upgraded(wait_upgrade(&net, 1));
    upgraded(wait_upgrade(&net, 2));

    assert_eq!(client.write(b"ip", TIMEOUT).expect("client write"), 2);
    assert_eq!(bytes(server.read(64, TIMEOUT).expect("server read")), b"ip");
    client.close().expect("close the client");
    server.close().expect("close the server");
}

#[test]
fn upgrading_while_a_read_is_in_flight_is_resource_busy() {
    let net = net();
    let (client, server) = pair(&net);
    let socket = client.id();
    // A read that waits for the peer holds the read half. `EvalError` is
    // not `Send`, so only its text crosses the thread back.
    let reader = std::thread::spawn(move || match client.read(16, Duration::from_secs(5)) {
        Ok(read) => Ok(bytes(read)),
        Err(error) => Err(format!("{error}")),
    });
    std::thread::sleep(Duration::from_millis(200));

    submit(
        &net,
        1,
        socket,
        client_mode(pem("ca-cert.pem"), "localhost"),
    );
    let (class, message) = failure(wait_upgrade(&net, 1));
    assert_eq!(class, "resource-busy", "{message}");

    // The read was never disturbed: the peer's byte arrives normally.
    assert_eq!(server.write(b"x", TIMEOUT).expect("server write"), 1);
    assert_eq!(reader.join().expect("join the reader").expect("read"), b"x");
}

#[test]
fn an_invalid_pem_is_invalid_input() {
    let net = net();
    let (client, _server) = pair(&net);
    submit(
        &net,
        1,
        client.id(),
        TlsMode::Server {
            certificate: b"not a pem".to_vec(),
            private_key: b"not a pem".to_vec(),
        },
    );
    let (class, message) = failure(wait_upgrade(&net, 1));
    assert_eq!(class, "invalid-input", "{message}");
    assert_stream_closed(&client);
}
#[test]
fn cancelling_the_handshake_closes_the_socket() {
    let net = net();
    let (client, server) = pair(&net);
    let socket = client.id();
    let deadline = Instant::now() + Duration::from_secs(30);
    net.submit(
        3,
        1,
        NetRequest::TlsUpgrade {
            socket,
            mode: client_mode(pem("ca-cert.pem"), "localhost"),
        },
        deadline,
    )
    .expect("submit a TLS upgrade");
    // Let the client send its ClientHello into a peer that never answers.
    std::thread::sleep(Duration::from_millis(200));
    net.reconcile(3, &[]);

    // The abandoned handshake closed the TCP stream: the peer reads what
    // the client sent, then EOF, and the id is gone.
    let hello = bytes(server.read(4096, TIMEOUT).expect("read the ClientHello"));
    assert!(!hello.is_empty(), "the ClientHello never reached the peer");
    assert_eof(server.read(64, TIMEOUT).expect("end of stream"));
    assert_stream_closed(&client);
}
