//! M1.5: the named TCP endpoint path.
//!
//! A connect may name a host instead of writing an IP. The host
//! resolves the name ONCE, under the SAME absolute deadline the dial
//! gets, checks every resolved address against the endpoint allowlist
//! ON ITS OWN, and dials a granted address by its EXACT address. The
//! contract pins exactly that:
//!
//! - a real name (`localhost`) reaches a real loopback listener;
//! - a name whose RESOLVED address is not granted is refused, and the
//!   refusal names the address the name really reached — so the lookup
//!   really happened and the refusal is about the endpoint, not about
//!   the name;
//! - a port no grant could permit is refused BEFORE the lookup, so the
//!   name never reaches the resolver;
//! - the numeric path is untouched: it still resolves to the same
//!   address it was written as.
//!
//! Everything here runs on the loopback interface; no public network
//! is used.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use zio_host::transport::tcp::{NetLimits, NetPolicy, NetRule, TcpNet};

fn loopback() -> IpAddr {
    IpAddr::V4(Ipv4Addr::LOCALHOST)
}

fn net(policy: NetPolicy) -> Arc<TcpNet> {
    TcpNet::new(policy, NetLimits::default())
}

const TIMEOUT: Duration = Duration::from_secs(5);

/// A listener on an ephemeral loopback port, granted in every
/// direction on the loopback address.
fn listener() -> (Arc<TcpNet>, SocketAddr) {
    let net = net(NetPolicy {
        connect: vec![NetRule::AnyPort(loopback())],
        listen: vec![NetRule::AnyPort(loopback())],
        accept: vec![NetRule::AnyPort(loopback())],
    });
    let listener = net
        .listen(SocketAddr::new(loopback(), 0))
        .expect("bind a loopback listener");
    let bound = listener.bound();
    (net, bound)
}

#[test]
fn a_real_name_reaches_a_real_loopback_listener() {
    let net = net(NetPolicy {
        connect: vec![NetRule::AnyPort(loopback())],
        listen: vec![NetRule::AnyPort(loopback())],
        accept: vec![NetRule::AnyPort(loopback())],
    });
    let listener = net
        .listen(SocketAddr::new(loopback(), 0))
        .expect("bind a loopback listener");
    let bound = listener.bound();

    // The NAME, not the address: the host resolves it and dials a
    // granted address it found.
    let client = net
        .connect_host("localhost", bound.port(), TIMEOUT)
        .expect("connect through the name");
    let server = listener.accept(TIMEOUT).expect("accept");
    assert_eq!(client.peer().port(), bound.port());
    assert!(client.peer().ip().is_loopback(), "the peer is loopback");
    client.write(b"ping", TIMEOUT).expect("write");
    match server.read(16, TIMEOUT).expect("read") {
        zio_host::transport::tcp::TcpRead::Bytes(bytes) => assert_eq!(bytes, b"ping"),
        other => panic!("expected bytes, got {other:?}"),
    }
    client.close().expect("close");
    server.close().expect("close");
    listener.close().expect("close");
}

#[test]
fn a_resolved_but_ungranted_port_is_denied() {
    // The CONNECT allowlist grants a port on a DIFFERENT address, so
    // the port itself could be granted but the resolved loopback
    // address is not: the connect is refused even though the name
    // resolved fine.
    let (_net, bound) = listener();
    let net = net(NetPolicy {
        connect: vec![NetRule::AnyPort(IpAddr::V4(Ipv4Addr::UNSPECIFIED))],
        listen: vec![NetRule::AnyPort(loopback())],
        accept: vec![NetRule::AnyPort(loopback())],
    });
    let error = net
        .connect_host("localhost", bound.port(), TIMEOUT)
        .err()
        .expect("a resolved but ungranted port is denied");
    let message = format!("{error}");
    assert!(
        message.starts_with("capability-denied:"),
        "unexpected refusal: {message}"
    );
    // The refusal names the address the name REALLY reached: the
    // lookup happened, and the denial is about the endpoint.
    assert!(
        message.contains(&format!("127.0.0.1:{}", bound.port()))
            || message.contains(&format!("[::1]:{}", bound.port())),
        "the refusal does not name the resolved address: {message}"
    );
}

#[test]
fn each_candidate_is_checked_on_its_own_and_the_granted_one_is_dialed() {
    // `localhost` resolves to BOTH the IPv4 and the IPv6 loopback
    // address. Only the IPv6 one is granted, so the IPv4 candidate is
    // skipped and the IPv6 candidate — that exact address — is
    // dialed. A name dialed as a name would have landed on either.
    let ipv6 = IpAddr::V6(std::net::Ipv6Addr::LOCALHOST);
    let net = net(NetPolicy {
        connect: vec![NetRule::AnyPort(ipv6)],
        listen: vec![NetRule::AnyPort(ipv6)],
        accept: vec![NetRule::AnyPort(ipv6)],
    });
    let listener = net
        .listen(SocketAddr::new(ipv6, 0))
        .expect("bind an IPv6 loopback listener");
    let bound = listener.bound();
    let client = net
        .connect_host("localhost", bound.port(), TIMEOUT)
        .expect("connect through the granted candidate");
    assert_eq!(client.peer().ip(), ipv6, "the granted candidate was dialed");
    let _server = listener.accept(TIMEOUT).expect("accept");
    client.close().expect("close");
    listener.close().expect("close");
}

#[test]
fn a_port_no_grant_could_permit_is_denied_before_the_lookup() {
    // The allowlist grants one port only. A connect on ANOTHER port
    // can never be granted, so it is refused without the name ever
    // reaching the resolver.
    let net = net(NetPolicy {
        connect: vec![NetRule::Exact(SocketAddr::new(loopback(), 8080))],
        listen: vec![NetRule::AnyPort(loopback())],
        accept: vec![NetRule::AnyPort(loopback())],
    });
    let error = net
        .connect_host("localhost", 9, TIMEOUT)
        .err()
        .expect("an ungranted port is refused");
    let message = format!("{error}");
    assert!(
        message.starts_with("capability-denied:"),
        "unexpected refusal: {message}"
    );
    // The refusal is the pre-lookup one: it names the endpoint, not a
    // resolved address.
    assert!(
        !message.contains("resolved to"),
        "the refusal came after a lookup: {message}"
    );
}

#[test]
fn repeated_named_connects_stay_within_a_small_resolver_ceiling() {
    // The permit is released when a lookup RETURNS, so a small ceiling
    // must not refuse connects that each finish before the next starts.
    // (The abandoned-job case is pinned by the tcp.rs resolver test.)
    let limits = NetLimits {
        max_resolvers: 2,
        ..NetLimits::default()
    };
    let net = TcpNet::new(
        NetPolicy {
            connect: vec![NetRule::AnyPort(loopback())],
            listen: vec![NetRule::AnyPort(loopback())],
            accept: vec![NetRule::AnyPort(loopback())],
        },
        limits,
    );
    let listener = net
        .listen(SocketAddr::new(loopback(), 0))
        .expect("bind a loopback listener");
    let bound = listener.bound();

    for _ in 0..8 {
        let client = net
            .connect_host("localhost", bound.port(), TIMEOUT)
            .expect("a named connect still succeeds");
        let _server = listener.accept(TIMEOUT).expect("accept");
        client.close().expect("close");
    }
    listener.close().expect("close");
}

#[test]
fn abandoned_named_requests_leave_the_host_usable() {
    use std::time::Instant;
    use zio_core::io::{AsyncNetHost, NetRequest};

    let limits = NetLimits {
        max_resolvers: 1,
        ..NetLimits::default()
    };
    let net = TcpNet::new(
        NetPolicy {
            connect: vec![NetRule::AnyPort(loopback())],
            listen: vec![NetRule::AnyPort(loopback())],
            accept: vec![NetRule::AnyPort(loopback())],
        },
        limits,
    );
    let listener = net
        .listen(SocketAddr::new(loopback(), 0))
        .expect("bind a loopback listener");
    let bound = listener.bound();

    // The VM cancel path: submit a named connect, then reconcile the
    // owner with nothing live. The booking must disappear at once.
    for request in 1..=8 {
        net.submit(
            9,
            request,
            NetRequest::ConnectHost {
                host: "localhost".to_string(),
                port: bound.port(),
            },
            Instant::now() + TIMEOUT,
        )
        .expect("submit a named connect");
        net.reconcile(9, &[]);
        assert!(
            !net.has_pending(9),
            "an abandoned request left a booking behind"
        );
    }

    // A later named connect is still served, bytes included.
    let client = net
        .connect_host("localhost", bound.port(), TIMEOUT)
        .expect("the host still serves a named connect");
    let server = listener.accept(TIMEOUT).expect("accept");
    client.write(b"after", TIMEOUT).expect("write");
    match server.read(16, TIMEOUT).expect("read") {
        zio_host::transport::tcp::TcpRead::Bytes(bytes) => assert_eq!(bytes, b"after"),
        other => panic!("expected bytes, got {other:?}"),
    }
    client.close().expect("close");
    server.close().expect("close");
    listener.close().expect("close");
}

#[test]
fn a_host_name_outside_the_bound_is_invalid_input() {
    let net = net(NetPolicy {
        connect: vec![NetRule::AnyPort(loopback())],
        ..NetPolicy::default()
    });
    let long = "a".repeat(254);
    for host in ["", long.as_str()] {
        let error = net
            .connect_host(host, 9, TIMEOUT)
            .err()
            .expect("the host name is refused");
        let message = format!("{error}");
        assert!(
            message.starts_with("invalid-input:"),
            "unexpected refusal for {host:?}: {message}"
        );
    }
}

#[test]
fn the_numeric_path_still_dials_the_address_it_was_written_as() {
    let net = net(NetPolicy {
        connect: vec![NetRule::AnyPort(loopback())],
        listen: vec![NetRule::AnyPort(loopback())],
        accept: vec![NetRule::AnyPort(loopback())],
    });
    let listener = net
        .listen(SocketAddr::new(loopback(), 0))
        .expect("bind a loopback listener");
    let bound = listener.bound();
    let client = net
        .connect(bound, TIMEOUT)
        .expect("connect to the numeric address");
    assert_eq!(client.peer(), bound);
    let _server = listener.accept(TIMEOUT).expect("accept");
    client.close().expect("close");
}
