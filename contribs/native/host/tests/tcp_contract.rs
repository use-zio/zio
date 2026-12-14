//! ADR-091 §3.2 `NetEffect`: the native TCP substrate, over real loopback.
//!
//! Every test here drives a real socket pair on 127.0.0.1 through the
//! same `TcpNet` the effect layer uses. The substrate's contract is
//! narrow and these tests pin exactly it:
//!
//! - bytes go both ways, and a read returns what the peer ALREADY sent
//!   (a short read) instead of blocking for a full buffer;
//! - a peer close is EOF, distinct from a deadline;
//! - a close is immediate, idempotent, and every later use is a typed
//!   refusal;
//! - a read waiting on one direction never blocks a write on the other
//!   (the two halves have independent locks);
//! - the launcher's endpoint allowlist is checked before a socket is
//!   opened, on the ACTUAL endpoint a connection reached, and on the
//!   peer a listener accepted — so an ungranted endpoint is refused
//!   without touching the network.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use zio_host::transport::tcp::{
    NetLimits, NetPolicy, NetRule, TcpListener, TcpNet, TcpRead, TcpSocket,
};

fn loopback() -> IpAddr {
    IpAddr::V4(Ipv4Addr::LOCALHOST)
}

/// A policy that grants one loopback address in every direction, on any
/// port. Ephemeral ports cannot be named ahead of time, so the grant
/// covers the address and the whole port range.
fn loopback_policy() -> NetPolicy {
    NetPolicy {
        connect: vec![NetRule::AnyPort(loopback())],
        listen: vec![NetRule::AnyPort(loopback())],
        accept: vec![NetRule::AnyPort(loopback())],
    }
}

fn net(policy: NetPolicy) -> Arc<TcpNet> {
    TcpNet::new(policy, NetLimits::default())
}

/// One connected pair: a listener on an ephemeral loopback port, and the
/// accepted server side.
fn pair() -> (Arc<TcpNet>, TcpSocket, TcpSocket) {
    let net = net(loopback_policy());
    let listener = net
        .listen(SocketAddr::new(loopback(), 0))
        .expect("bind a loopback listener");
    let bound = listener.bound();
    assert_eq!(bound.ip(), loopback());
    let client = net
        .connect(bound, Duration::from_secs(5))
        .expect("connect to the listener");
    let server = listener.accept(Duration::from_secs(5)).expect("accept");
    (net, client, server)
}

const TIMEOUT: Duration = Duration::from_secs(5);

/// The bytes a read returned, failing the test on EOF or a deadline.
fn bytes(read: TcpRead) -> Vec<u8> {
    match read {
        TcpRead::Bytes(bytes) => bytes,
        other => panic!("expected bytes, got {other:?}"),
    }
}

#[test]
fn bytes_flow_both_ways_over_loopback() {
    let (_net, client, server) = pair();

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
}

#[test]
fn a_short_read_returns_what_the_peer_already_sent() {
    // The peer sends one byte and waits for an answer. A read that
    // insisted on filling the buffer would block here forever.
    let (_net, client, server) = pair();
    assert_eq!(client.write(b"x", TIMEOUT).expect("write one byte"), 1);

    let read = server.read(4096, TIMEOUT).expect("short read");
    assert_eq!(bytes(read), b"x");
}

#[test]
fn a_zero_length_read_consumes_nothing() {
    let (_net, client, server) = pair();
    assert_eq!(client.write(b"kept", TIMEOUT).expect("write four bytes"), 4);

    assert!(bytes(server.read(0, TIMEOUT).expect("zero-length read")).is_empty());
    // The bytes are still there: the zero-length read touched nothing.
    assert_eq!(
        bytes(server.read(64, TIMEOUT).expect("read after")),
        b"kept"
    );
}

#[test]
fn a_peer_close_reads_as_eof() {
    let (_net, client, server) = pair();
    assert_eq!(client.write(b"bye", TIMEOUT).expect("write"), 3);
    client.close().expect("close the client");

    assert_eq!(
        bytes(server.read(64, TIMEOUT).expect("read the bytes")),
        b"bye"
    );
    // The next read sees the close.
    assert!(matches!(
        server.read(64, TIMEOUT).expect("read EOF"),
        TcpRead::Eof
    ));
}

#[test]
fn a_close_is_immediate_idempotent_and_final() {
    let (_net, _client, server) = pair();

    server.close().expect("first close");
    server.close().expect("second close is not an error");

    let error = server
        .read(1, TIMEOUT)
        .err()
        .expect("a closed socket refuses");
    assert!(
        format!("{error}").starts_with("stream-closed:"),
        "unexpected refusal: {error}"
    );
    let error = server
        .write(b"x", TIMEOUT)
        .err()
        .expect("a closed socket refuses writes");
    assert!(
        format!("{error}").starts_with("stream-closed:"),
        "unexpected refusal: {error}"
    );
}

#[test]
fn a_deadline_is_deterministic_and_distinct_from_eof() {
    let (_net, _client, server) = pair();
    let started = Instant::now();
    let read = server
        .read(16, Duration::from_millis(150))
        .expect("a deadline is not an error");
    let elapsed = started.elapsed();

    assert!(matches!(read, TcpRead::Timeout), "got {read:?}");
    assert!(
        elapsed >= Duration::from_millis(100),
        "returned before its deadline: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "the deadline was not honoured: {elapsed:?}"
    );
}

#[test]
fn a_read_waiting_on_one_direction_does_not_block_a_write_on_the_other() {
    // One side blocks in a read on its own half; the SAME side's write
    // must still proceed on the other half, and the far side must
    // receive it.
    let (_net, client, server) = pair();
    let client = std::sync::Arc::new(client);
    let blocked = {
        let client = Arc::clone(&client);
        // `EvalError` is not `Send`, so the thread hands back plain data.
        std::thread::spawn(move || match client.read(64, Duration::from_secs(3)) {
            Ok(TcpRead::Bytes(bytes)) => Ok(bytes),
            Ok(other) => Err(format!("{other:?}")),
            Err(error) => Err(format!("{error}")),
        })
    };
    let written = client
        .write(b"duplex", Duration::from_secs(2))
        .expect("a write proceeds while a read waits");
    assert_eq!(written, 6);
    assert_eq!(
        bytes(server.read(64, Duration::from_secs(2)).expect("peer read")),
        b"duplex"
    );

    server
        .write(b"reply", Duration::from_secs(2))
        .expect("peer write");
    let reply = blocked.join().expect("reader thread").expect("reader");
    assert_eq!(reply, b"reply");
}

#[test]
fn an_ungranted_connect_is_refused_without_touching_the_network() {
    let net = net(NetPolicy::default());
    let error = net
        .connect(SocketAddr::new(loopback(), 9), Duration::from_secs(1))
        .err()
        .expect("an empty allowlist refuses every connect");
    assert!(
        format!("{error}").starts_with("capability-denied:"),
        "unexpected refusal: {error}"
    );
}

#[test]
fn an_ungranted_bind_is_refused_before_binding() {
    let net = net(NetPolicy::default());
    let error = net
        .listen(SocketAddr::new(loopback(), 0))
        .err()
        .expect("an empty allowlist refuses every bind");
    assert!(
        format!("{error}").starts_with("capability-denied:"),
        "unexpected refusal: {error}"
    );
}

#[test]
fn a_wildcard_bind_needs_an_explicit_wildcard_grant() {
    // The grant names 127.0.0.1 only; binding every interface is not
    // what it authorized, even though the port range is open.
    let restricted = net(NetPolicy {
        listen: vec![NetRule::AnyPort(loopback())],
        ..Default::default()
    });
    let error = restricted
        .listen(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0))
        .err()
        .expect("0.0.0.0 is not 127.0.0.1");
    assert!(
        format!("{error}").starts_with("capability-denied:"),
        "unexpected refusal: {error}"
    );

    // An explicit wildcard grant does authorize it.
    let permissive = net(NetPolicy {
        listen: vec![NetRule::Anywhere],
        ..Default::default()
    });
    let listener: TcpListener = permissive
        .listen(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0))
        .expect("an explicit wildcard grant authorizes a wildcard bind");
    listener.close().expect("close the wildcard listener");
}

#[test]
fn an_ephemeral_bind_needs_an_any_port_grant() {
    // `127.0.0.1:8080` grants exactly that port; it does not authorize
    // whatever port the operating system happens to pick.
    let net = net(NetPolicy {
        listen: vec![NetRule::Exact(SocketAddr::new(loopback(), 8080))],
        ..Default::default()
    });
    let error = net
        .listen(SocketAddr::new(loopback(), 0))
        .err()
        .expect("an exact-port grant refuses an ephemeral bind");
    assert!(
        format!("{error}").starts_with("capability-denied:"),
        "unexpected refusal: {error}"
    );
}

#[test]
fn an_accept_from_an_ungranted_peer_is_refused() {
    // The listener is granted, so the bind and the connect both work;
    // the ACCEPT allowlist is empty, so the accepted peer is refused and
    // its socket is closed before the program ever sees it.
    let net = net(NetPolicy {
        connect: vec![NetRule::AnyPort(loopback())],
        listen: vec![NetRule::AnyPort(loopback())],
        accept: Vec::new(),
    });
    let listener = net.listen(SocketAddr::new(loopback(), 0)).expect("bind");
    let bound = listener.bound();
    let client = net.connect(bound, Duration::from_secs(5)).expect("connect");
    let error = listener
        .accept(Duration::from_secs(2))
        .err()
        .expect("the peer is not granted");
    assert!(
        format!("{error}").starts_with("capability-denied:"),
        "unexpected refusal: {error}"
    );
    // The dialing side observes the closed socket as EOF.
    assert!(matches!(
        client
            .read(16, Duration::from_secs(2))
            .expect("read after a refused accept"),
        TcpRead::Eof
    ));
}

#[test]
fn an_accept_deadline_is_distinct_from_a_closed_listener() {
    let net = net(loopback_policy());
    let listener = net.listen(SocketAddr::new(loopback(), 0)).expect("bind");
    let error = listener
        .accept(Duration::from_millis(120))
        .err()
        .expect("no peer is coming");
    assert!(
        format!("{error}").starts_with("timeout:"),
        "unexpected refusal: {error}"
    );

    listener.close().expect("close");
    let error = listener
        .accept(Duration::from_secs(1))
        .err()
        .expect("a closed listener refuses");
    assert!(
        format!("{error}").starts_with("stream-closed:"),
        "unexpected refusal: {error}"
    );
}

#[test]
fn a_write_to_a_full_peer_reports_a_partial_count() {
    // A peer that never reads: the send buffer fills and the write
    // returns how far it actually got rather than pretending success.
    let (_net, client, _server) = pair();
    let payload = vec![0u8; 4 << 20];
    let written = client
        .write(&payload, Duration::from_millis(200))
        .expect("a short write is a count, not an error");
    assert!(
        written < payload.len(),
        "a non-reading peer accepted everything: {written}"
    );
}
