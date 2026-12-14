//! Processes the netns tests start from this test binary: a TCP echo in the
//! uplink namespace (`ip netns exec ppvpn-w <this test binary> --exact
//! runtime::netns_helper::echo --ignored`, the address in PPVPN_NETNS_ECHO),
//! a client that connects from there (`runtime::netns_helper::connect`, the
//! address in PPVPN_NETNS_CONNECT), and an Engine to kill
//! (`runtime::netns_helper::engine`). Outside that
//! each returns at once. Kept apart from runtime::netns_tests so that their
//! filter does not run them.

use std::io::{Read, Write};
use std::net::TcpListener;

#[test]
#[ignore = "started by runtime::netns_tests in the uplink namespace"]
fn echo() {
    let Ok(addr) = std::env::var("PPVPN_NETNS_ECHO") else {
        return;
    };
    let listener = TcpListener::bind(&addr).expect("echo: bind");
    println!("echo listening on {addr}");
    for conn in listener.incoming() {
        let Ok(mut conn) = conn else { continue };
        std::thread::spawn(move || {
            let mut buf = [0u8; 64 << 10];
            while let Ok(n) = conn.read(&mut buf) {
                if n == 0 || conn.write_all(&buf[..n]).is_err() {
                    return;
                }
            }
        });
    }
}

/// Connects to PPVPN_NETNS_CONNECT, sends four bytes and reads them back,
/// all within 10 s; panics (a failed exit) otherwise. Outside that it
/// returns at once.
#[test]
#[ignore = "started by runtime::netns_tests in the uplink namespace"]
fn connect() {
    use std::net::{SocketAddr, TcpStream};
    use std::time::Duration;

    let Ok(addr) = std::env::var("PPVPN_NETNS_CONNECT") else {
        return;
    };
    let addr: SocketAddr = addr.parse().expect("connect: an address");
    let timeout = Duration::from_secs(10);
    let mut conn = TcpStream::connect_timeout(&addr, timeout).expect("connect: connected");
    conn.set_read_timeout(Some(timeout)).unwrap();
    conn.write_all(b"ping").expect("connect: sent");
    let mut back = [0u8; 4];
    conn.read_exact(&mut back).expect("connect: echoed");
    assert_eq!(&back, b"ping");
    println!("connect: done");
}

/// An Engine with a TUN, started on the contract golden's profile with its
/// state in PPVPN_NETNS_ENGINE_DIR, that says "engine running" and waits to
/// be killed (runtime::netns_tests' kill -9 test starts it as a child).
/// Outside that it returns at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "started by runtime::netns_tests as the process it kills"]
async fn engine() {
    use crate::config::{EngineConfig, Platform, Role};
    use crate::engine::Engine;
    use crate::request::ApplyRequest;

    let Ok(dir) = std::env::var("PPVPN_NETNS_ENGINE_DIR") else {
        return;
    };
    let engine = Engine::new(EngineConfig::new(Role::Tun, Platform::Linux, &dir))
        .await
        .expect("engine: new");
    let profile = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../testdata/golden/contract/profiles/base.json"
    ))
    .expect("engine: profile");
    engine
        .apply(ApplyRequest::new(profile))
        .await
        .expect("engine: apply");
    engine.start().await.expect("engine: start");
    println!("engine running");
    std::future::pending::<()>().await;
}

/// A minimal UDP + TCP DNS server in the uplink namespace (`PPVPN_NETNS_DNS_ADDRS`,
/// comma-separated `SocketAddr`s) that logs each received query name to
/// `PPVPN_NETNS_DNS_LOG` and answers `A 198.51.100.42` / `AAAA 2001:db8:100::42`.
#[test]
#[ignore = "started by runtime::netns_tests in the uplink namespace"]
fn dns_trap() {
    use std::fs::OpenOptions;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
    use std::sync::{Arc, Mutex};

    use hickory_proto::op::{Message, MessageType, ResponseCode};
    use hickory_proto::rr::{RData, Record, RecordType};

    let Ok(addrs) = std::env::var("PPVPN_NETNS_DNS_ADDRS") else {
        return;
    };
    let log_path = std::env::var("PPVPN_NETNS_DNS_LOG").expect("dns_trap: log path");
    let log_file = Arc::new(Mutex::new(
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_path)
            .expect("dns_trap: open log"),
    ));

    let answer_packet =
        move |proto: &'static str, local: SocketAddr, raw: &[u8]| -> Option<Vec<u8>> {
            let req = Message::from_vec(raw).ok()?;
            let q = req.queries.first()?.clone();
            if let Ok(mut f) = log_file.lock() {
                let _ = writeln!(f, "{proto}:{local}:{}", q.name);
                let _ = f.flush();
            }
            let mut resp = Message::new(req.id, MessageType::Response, req.op_code);
            resp.metadata.recursion_desired = req.recursion_desired;
            resp.metadata.recursion_available = true;
            resp.metadata.response_code = ResponseCode::NoError;
            resp.add_query(q.clone());
            match q.query_type {
                RecordType::A => {
                    resp.add_answer(Record::from_rdata(
                        q.name.clone(),
                        60,
                        RData::A(Ipv4Addr::new(198, 51, 100, 42).into()),
                    ));
                }
                RecordType::AAAA => {
                    let v6: Ipv6Addr = "2001:db8:100::42".parse().unwrap();
                    resp.add_answer(Record::from_rdata(
                        q.name.clone(),
                        60,
                        RData::AAAA(v6.into()),
                    ));
                }
                _ => {
                    let _ = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
                }
            }
            resp.to_vec().ok()
        };

    for item in addrs.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let addr: SocketAddr = item.parse().expect("dns_trap: socket addr");
        let udp = UdpSocket::bind(addr).unwrap_or_else(|e| panic!("dns_trap udp {addr}: {e}"));
        let tcp = TcpListener::bind(addr).unwrap_or_else(|e| panic!("dns_trap tcp {addr}: {e}"));
        let answer_udp = answer_packet.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok((n, peer)) = udp.recv_from(&mut buf) {
                if let Some(reply) = answer_udp("udp", addr, &buf[..n]) {
                    let _ = udp.send_to(&reply, peer);
                }
            }
        });
        let answer_tcp = answer_packet.clone();
        std::thread::spawn(move || {
            for conn in tcp.incoming() {
                let Ok(mut conn) = conn else { continue };
                let answer_conn = answer_tcp.clone();
                std::thread::spawn(move || {
                    let mut len_buf = [0u8; 2];
                    while conn.read_exact(&mut len_buf).is_ok() {
                        let len = u16::from_be_bytes(len_buf) as usize;
                        let mut body = vec![0u8; len];
                        if conn.read_exact(&mut body).is_err() {
                            break;
                        }
                        if let Some(reply) = answer_conn("tcp", addr, &body) {
                            let Ok(reply_len) = u16::try_from(reply.len()) else {
                                break;
                            };
                            if conn.write_all(&reply_len.to_be_bytes()).is_err()
                                || conn.write_all(&reply).is_err()
                            {
                                break;
                            }
                        }
                    }
                });
            }
        });
    }
    println!("dns_trap ready");
    loop {
        std::thread::park();
    }
}
