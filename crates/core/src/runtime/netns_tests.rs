//! The runtime against real interfaces, as root in test/netns/run.sh's
//! namespaces (ppvpn-t, this test's, with pt0 to ppvpn-w's pw0):
//!
//!   sudo test/netns/run.sh --libtest <ppvpn_core test binary> runtime::netns_tests::
//!
//! Ignored by default and SKIP elsewhere, as tunrules::linux_tests.

use std::process::{Child, Command};
use std::time::Duration;

use sail::embed::Options;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::sail::SailRuntime;
use super::{Runtime, Target};
use crate::tunrules::linux_tests::skip_reason;

const UPLINK: &str = "ppvpn-w";
/// The far end, on the uplink namespace's loopback: reachable through
/// either link, by a route per link in this namespace.
const FAR: &str = "10.243.9.9";
const ECHO_PORT: u16 = 7000;
/// What each connection moves both ways: enough to stand out of the
/// links' background (neighbour discovery and the like).
const LOAD: usize = 2 << 20;

fn ip(args: &[&str]) {
    let status = Command::new("ip").args(args).status().expect("ip");
    assert!(status.success(), "ip {}", args.join(" "));
}

/// Turns IPv6 off on `link`, here or in `netns`.
fn no_ipv6(netns: Option<&str>, link: &str) {
    let setting = format!("net.ipv6.conf.{link}.disable_ipv6=1");
    let status = match netns {
        Some(netns) => Command::new("ip")
            .args(["netns", "exec", netns, "sysctl", "-qw", &setting])
            .status(),
        None => Command::new("sysctl").args(["-qw", &setting]).status(),
    }
    .expect("sysctl");
    assert!(status.success(), "sysctl {setting}");
}

fn tx_bytes(link: &str) -> u64 {
    std::fs::read_to_string(format!("/sys/class/net/{link}/statistics/tx_bytes"))
        .expect("tx_bytes")
        .trim()
        .parse()
        .expect("a count")
}

/// A second link, pt1 to the uplink's pw1, beside run.sh's pt0; FAR on the
/// uplink's loopback with a route through each link here; and the echo
/// there. Dropped: the echo ends and pt1 goes (its peer with it).
struct Links {
    echo: Child,
}

impl Links {
    fn up() -> Links {
        ip(&[
            "link", "add", "pt1", "type", "veth", "peer", "name", "pw1", "netns", UPLINK,
        ]);
        // As run.sh's pt0: no IPv6, whose routes the kernel adds late.
        no_ipv6(None, "pt1");
        no_ipv6(Some(UPLINK), "pw1");
        ip(&["addr", "add", "10.243.1.1/24", "dev", "pt1"]);
        ip(&["link", "set", "pt1", "up"]);
        ip(&["-n", UPLINK, "addr", "add", "10.243.1.2/24", "dev", "pw1"]);
        ip(&["-n", UPLINK, "link", "set", "pw1", "up"]);
        ip(&[
            "-n",
            UPLINK,
            "addr",
            "add",
            &format!("{FAR}/32"),
            "dev",
            "lo",
        ]);
        ip(&[
            "route",
            "add",
            &format!("{FAR}/32"),
            "via",
            "10.243.0.2",
            "dev",
            "pt0",
            "metric",
            "10",
        ]);
        ip(&[
            "route",
            "add",
            &format!("{FAR}/32"),
            "via",
            "10.243.1.2",
            "dev",
            "pt1",
            "metric",
            "20",
        ]);
        let echo = Command::new("ip")
            .args(["netns", "exec", UPLINK])
            .arg(std::env::current_exe().expect("this binary"))
            .args([
                "--exact",
                "runtime::netns_helper::echo",
                "--ignored",
                "--nocapture",
            ])
            .env("PPVPN_NETNS_ECHO", format!("0.0.0.0:{ECHO_PORT}"))
            .spawn()
            .expect("the echo");
        Links { echo }
    }
}

impl Drop for Links {
    fn drop(&mut self) {
        let _ = self.echo.kill();
        let _ = self.echo.wait();
        let _ = Command::new("ip").args(["link", "del", "pt1"]).status();
        let _ = Command::new("ip")
            .args([
                "-n",
                UPLINK,
                "addr",
                "del",
                &format!("{FAR}/32"),
                "dev",
                "lo",
            ])
            .status();
    }
}

fn config(interface: &str) -> String {
    serde_json::json!({
        "log": { "level": "info" },
        "outbounds": [{ "type": "direct", "tag": "direct" }],
        "route": { "final": "direct", "default_interface": interface }
    })
    .to_string()
}

/// Moves LOAD each way over a direct dial's connection and says which link
/// carried it: the one whose sent bytes grew by at least LOAD.
async fn carried_by(stream: &mut (impl AsyncReadExt + AsyncWriteExt + Unpin)) -> &'static str {
    let (a, b) = (tx_bytes("pt0"), tx_bytes("pt1"));
    let block = vec![7u8; 64 << 10];
    let mut back = vec![0u8; 64 << 10];
    let mut moved = 0;
    while moved < LOAD {
        stream.write_all(&block).await.expect("write");
        stream.read_exact(&mut back).await.expect("echo");
        moved += block.len();
    }
    let (da, db) = (tx_bytes("pt0") - a, tx_bytes("pt1") - b);
    match (da >= LOAD as u64, db >= LOAD as u64) {
        (true, false) => "pt0",
        (false, true) => "pt1",
        _ => panic!("pt0 sent {da} bytes, pt1 {db}: not one link"),
    }
}

/// sail's route.default_interface, changed by a reload, is what new direct
/// connections leave by; one already open stays on the link it has.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs root in a network namespace of its own: test/netns/run.sh"]
async fn a_reload_moves_new_connections_to_the_new_default_interface() {
    if let Some(why) = skip_reason() {
        eprintln!("SKIP: {why}");
        return;
    }
    let _links = Links::up();
    let dir = std::env::temp_dir().join(format!("ppvpn-netns-reload-{}", std::process::id()));
    let runtime = SailRuntime::new(Options::new().data_dir(&dir)).unwrap();
    runtime.start(&config("pt0")).await.unwrap();
    let far = Target::Addr(format!("{FAR}:{ECHO_PORT}").parse().unwrap());
    let wait = Duration::from_secs(5);

    // The echo comes up in the uplink namespace: retry the first dial.
    let mut before = None;
    for _ in 0..50 {
        if let Ok(stream) = runtime.dial_tcp("direct", far.clone(), wait).await {
            before = Some(stream);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let mut before = before.expect("a direct dial to the echo");
    assert_eq!(carried_by(&mut before).await, "pt0", "before the reload");

    runtime
        .reload(&config("pt1"))
        .await
        .expect("a reload of the route's interface");
    let mut after = runtime
        .dial_tcp("direct", far, wait)
        .await
        .expect("a dial after the reload");
    assert_eq!(
        carried_by(&mut after).await,
        "pt1",
        "a new connection after the reload"
    );
    assert_eq!(
        carried_by(&mut before).await,
        "pt0",
        "the connection opened before stays"
    );

    drop((before, after));
    runtime.stop().await.unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

fn expect_inbound_echo(address: &str) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind(address).expect("listen on the uplink");
    let addr = listener.local_addr().unwrap();
    let echo = std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().expect("accept");
        let mut buf = [0u8; 4];
        conn.read_exact(&mut buf).expect("read");
        conn.write_all(&buf).expect("echo");
    });
    let client = Command::new("ip")
        .args(["netns", "exec", UPLINK])
        .arg(std::env::current_exe().expect("this binary"))
        .args([
            "--exact",
            "runtime::netns_helper::connect",
            "--ignored",
            "--nocapture",
        ])
        .env("PPVPN_NETNS_CONNECT", addr.to_string())
        .output()
        .expect("the client");
    assert!(
        client.status.success(),
        "inbound to {address}: {} {}",
        String::from_utf8_lossy(&client.stdout),
        String::from_utf8_lossy(&client.stderr)
    );
    echo.join().expect("echo");
}

fn nft(command: &str) -> String {
    let out = Command::new("nft").arg(command).output().expect("nft");
    assert!(
        out.status.success(),
        "nft {command}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// Count actual locally generated datagrams after the route hook, so a
/// regression that tags active traffic as well as replies fails this test.
fn check_active_opens() {
    use std::net::{IpAddr, UdpSocket};
    nft("add table inet ppvpn_test_out");
    nft("add chain inet ppvpn_test_out count { type filter hook postrouting priority 0; }");
    for (peer, source) in [
        ("192.0.2.2", "192.0.2.1"),
        ("198.51.100.2", "198.51.100.1"),
        ("2001:db8:243::2", "2001:db8:243::1"),
    ] {
        let peer: IpAddr = peer.parse().unwrap();
        let source: IpAddr = source.parse().unwrap();
        let family = if peer.is_ipv4() { "ip" } else { "ip6" };
        nft("flush chain inet ppvpn_test_out count");
        nft(&format!("add rule inet ppvpn_test_out count oifname ppvpn0 {family} saddr {source} {family} daddr {peer} udp dport 18765 counter"));
        UdpSocket::bind((source, 0))
            .unwrap()
            .send_to(b"active", (peer, 18765))
            .unwrap();
        let counts = nft("list chain inet ppvpn_test_out count");
        assert!(
            counts.contains("counter packets 1 "),
            "active datagram from {source} to {peer}: {counts}"
        );
    }
    nft("delete table inet ppvpn_test_out");
}

/// A private LAN connection (#317) and public IPv4 / global IPv6 connections
/// (#320) receive their replies over the uplink. Active traffic to those same
/// public peers still belongs in the TUN.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs root in a network namespace of its own: test/netns/run.sh"]
async fn an_inbound_connection_from_the_lan_completes_while_the_tun_runs() {
    use crate::config::{EngineConfig, Platform, Role};
    use crate::engine::Engine;
    use crate::request::ApplyRequest;

    if let Some(why) = skip_reason() {
        eprintln!("SKIP: {why}");
        return;
    }
    let dir = std::env::temp_dir().join(format!("ppvpn-netns-inbound-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let _v6 = Pt0Ipv6Guard::enable("0");
    let rp = "/proc/sys/net/ipv4/conf/pt0/rp_filter";
    let previous_rp_filter = std::fs::read_to_string(rp).unwrap();
    // Strict reverse-path filtering rejects the incoming SYN before INPUT.
    std::fs::write(rp, "2").unwrap();
    ip(&["addr", "add", "192.0.2.1/24", "dev", "pt0"]);
    ip(&["-n", UPLINK, "addr", "add", "192.0.2.2/24", "dev", "pw0"]);
    ip(&["addr", "add", "198.51.100.1/32", "dev", "lo"]);
    ip(&["-n", UPLINK, "addr", "add", "198.51.100.2/32", "dev", "lo"]);
    ip(&[
        "-n",
        UPLINK,
        "route",
        "add",
        "198.51.100.1/32",
        "via",
        "10.243.0.1",
        "src",
        "198.51.100.2",
    ]);
    // An unrelated administrator rule at the reply rule's priority survives
    // both startup sweep and shutdown.
    ip(&[
        "rule", "add", "pref", "9090", "fwmark", "17", "lookup", "main",
    ]);
    let engine = Engine::new(EngineConfig::new(Role::Tun, Platform::Linux, &dir))
        .await
        .expect("an engine");
    engine.enable_routing_for_test();
    let profile = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../testdata/golden/contract/profiles/base.json"
    ))
    .unwrap();
    engine.apply(ApplyRequest::new(profile)).await.unwrap();
    engine.start().await.unwrap();

    for address in [
        "10.243.0.1:0",
        "192.0.2.1:0",
        "198.51.100.1:0",
        "[2001:db8:243::1]:0",
    ] {
        expect_inbound_echo(address);
    }
    check_active_opens();
    let report = engine.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    for family in ["-4", "-6"] {
        let out = Command::new("ip")
            .args([family, "rule", "show", "pref", "9090"])
            .output()
            .unwrap();
        assert!(out.status.success());
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(
            !text.contains("0x50505250"),
            "reply rule left after shutdown: {text}"
        );
        if family == "-4" {
            assert!(text.contains("fwmark 0x11"), "foreign rule lost: {text}");
        }
    }
    assert!(!nft("list tables inet").contains("ppvpn_replies_ppvpn0"));
    ip(&[
        "rule", "del", "pref", "9090", "fwmark", "17", "lookup", "main",
    ]);
    ip(&["-n", UPLINK, "route", "del", "198.51.100.1/32"]);
    ip(&["-n", UPLINK, "addr", "del", "198.51.100.2/32", "dev", "lo"]);
    ip(&["addr", "del", "198.51.100.1/32", "dev", "lo"]);
    std::fs::write(rp, previous_rp_filter).unwrap();
    ip(&["addr", "del", "192.0.2.1/24", "dev", "pt0"]);
    ip(&["-n", UPLINK, "addr", "del", "192.0.2.2/24", "dev", "pw0"]);
    assert!(report.leftovers.is_empty(), "{report:?}");
}

/// Restores IPv6 sysctls on `pt0`, `pw0` and `default` to `test/netns/run.sh`'s
/// baseline when dropped so subsequent tests in `ppvpn-t` see no leftover IPv6
/// addresses or routes.
struct Pt0Ipv6Guard {
    default_disable: &'static str,
}

impl Pt0Ipv6Guard {
    fn enable(default_disable: &'static str) -> Self {
        let set = |ns: Option<&str>, key: &str, val: &str| {
            let kv = format!("{key}={val}");
            let status = match ns {
                Some(ns) => Command::new("ip")
                    .args(["netns", "exec", ns, "sysctl", "-qw", &kv])
                    .status(),
                None => Command::new("sysctl").args(["-qw", &kv]).status(),
            }
            .expect("sysctl");
            assert!(status.success(), "sysctl {kv}");
        };
        set(None, "net.ipv6.conf.all.disable_ipv6", "0");
        set(None, "net.ipv6.conf.default.disable_ipv6", default_disable);
        set(None, "net.ipv6.conf.pt0.accept_dad", "0");
        set(Some(UPLINK), "net.ipv6.conf.pw0.accept_dad", "0");
        set(None, "net.ipv6.conf.pt0.disable_ipv6", "0");
        set(Some(UPLINK), "net.ipv6.conf.pw0.disable_ipv6", "0");
        ip(&["-6", "addr", "add", "2001:db8:243::1/64", "dev", "pt0"]);
        ip(&["-6", "addr", "add", "fd00:243::1/64", "dev", "pt0"]);
        ip(&[
            "-n",
            UPLINK,
            "-6",
            "addr",
            "add",
            "2001:db8:243::2/64",
            "dev",
            "pw0",
        ]);
        ip(&[
            "-n",
            UPLINK,
            "-6",
            "addr",
            "add",
            "fd00:243::2/64",
            "dev",
            "pw0",
        ]);
        ip(&[
            "-6",
            "route",
            "replace",
            "default",
            "via",
            "2001:db8:243::2",
            "dev",
            "pt0",
        ]);
        Self { default_disable }
    }
}

impl Drop for Pt0Ipv6Guard {
    fn drop(&mut self) {
        let _ = self.default_disable;
        let _ = Command::new("sysctl")
            .args(["-qw", "net.ipv6.conf.default.disable_ipv6=0"])
            .status();
        no_ipv6(None, "pt0");
        no_ipv6(Some(UPLINK), "pw0");
    }
}

struct DnsTrap {
    child: Child,
    log_path: std::path::PathBuf,
}

impl DnsTrap {
    fn start(addrs: &str, tag: &str) -> Self {
        use std::io::BufRead;
        use std::process::Stdio;

        let log_path =
            std::env::temp_dir().join(format!("ppvpn-netns-dns-{tag}-{}.log", std::process::id()));
        let _ = std::fs::remove_file(&log_path);
        std::fs::write(&log_path, b"").expect("create dns trap log");
        let mut child = Command::new("ip")
            .args(["netns", "exec", UPLINK])
            .arg(std::env::current_exe().expect("this binary"))
            .args([
                "--exact",
                "runtime::netns_helper::dns_trap",
                "--ignored",
                "--nocapture",
            ])
            .env("PPVPN_NETNS_DNS_ADDRS", addrs)
            .env("PPVPN_NETNS_DNS_LOG", &log_path)
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn dns_trap");
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stdout).lines() {
                let Ok(line) = line else { return };
                if line.contains("dns_trap ready") {
                    let _ = tx.send(());
                }
            }
        });
        rx.recv_timeout(Duration::from_secs(10))
            .expect("dns_trap ready within 10 s");
        Self { child, log_path }
    }

    fn logged(&self) -> String {
        std::fs::read_to_string(&self.log_path).unwrap_or_default()
    }
}

impl Drop for DnsTrap {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.log_path);
    }
}

fn dns_query_bytes(id: u16, qname: &str, qtype: hickory_proto::rr::RecordType) -> Vec<u8> {
    use hickory_proto::op::{Message, MessageType, OpCode, Query};
    let mut msg = Message::new(id, MessageType::Query, OpCode::Query);
    msg.metadata.recursion_desired = true;
    msg.add_query(Query::query(qname.parse().unwrap(), qtype));
    msg.to_vec().unwrap()
}

async fn query_udp_dns(
    server: std::net::SocketAddr,
    id: u16,
    qname: &str,
    qtype: hickory_proto::rr::RecordType,
) -> hickory_proto::op::Message {
    let bind: std::net::SocketAddr = if server.is_ipv4() {
        "0.0.0.0:0".parse().unwrap()
    } else {
        "[::]:0".parse().unwrap()
    };
    let sock = tokio::net::UdpSocket::bind(bind).await.expect("bind udp");
    let wire = dns_query_bytes(id, qname, qtype);
    sock.send_to(&wire, server).await.expect("send udp dns");
    let mut buf = [0u8; 4096];
    let (n, _) = tokio::time::timeout(Duration::from_secs(5), sock.recv_from(&mut buf))
        .await
        .unwrap_or_else(|_| panic!("udp dns timeout to {server} for {qname}"))
        .expect("recv udp dns");
    hickory_proto::op::Message::from_vec(&buf[..n]).expect("parse udp dns")
}

async fn query_tcp_dns(
    server: std::net::SocketAddr,
    id: u16,
    qname: &str,
    qtype: hickory_proto::rr::RecordType,
) -> hickory_proto::op::Message {
    let mut stream = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::net::TcpStream::connect(server),
    )
    .await
    .unwrap_or_else(|_| panic!("tcp dns connect timeout to {server} for {qname}"))
    .expect("connect tcp dns");
    let wire = dns_query_bytes(id, qname, qtype);
    let len = u16::try_from(wire.len()).unwrap().to_be_bytes();
    stream.write_all(&len).await.expect("write tcp dns len");
    stream.write_all(&wire).await.expect("write tcp dns body");
    let mut reply_len = [0u8; 2];
    tokio::time::timeout(Duration::from_secs(5), stream.read_exact(&mut reply_len))
        .await
        .unwrap_or_else(|_| panic!("tcp dns read timeout from {server} for {qname}"))
        .expect("read tcp dns len");
    let mut reply = vec![0u8; u16::from_be_bytes(reply_len) as usize];
    stream
        .read_exact(&mut reply)
        .await
        .expect("read tcp dns body");
    hickory_proto::op::Message::from_vec(&reply).expect("parse tcp dns")
}

fn dns_test_profile() -> Vec<u8> {
    let raw = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../testdata/golden/contract/profiles/base.json"
    ))
    .unwrap();
    let mut profile: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    let rules = profile["routing"]["rules"].as_array_mut().unwrap();
    rules.insert(
        0,
        serde_json::json!({
            "id": "reject-blocked",
            "match": { "domain_suffixes": ["blocked.test"] },
            "action": { "type": "reject" }
        }),
    );
    rules.insert(
        0,
        serde_json::json!({
            "id": "direct-lan-dns",
            "match": { "domain_suffixes": ["direct.test"] },
            "action": { "type": "direct" }
        }),
    );
    serde_json::to_vec(&profile).unwrap()
}

fn assert_no_tun_leftovers() {
    assert!(
        !std::path::Path::new("/sys/class/net/ppvpn0").exists(),
        "ppvpn0 still exists after teardown"
    );
    for family in ["-4", "-6"] {
        let out = Command::new("ip")
            .args([family, "rule", "show"])
            .output()
            .expect("ip rule show");
        let rules = String::from_utf8_lossy(&out.stdout);
        for line in rules.lines() {
            if let Some((prio, _)) = line.split_once(':') {
                if let Ok(p) = prio.trim().parse::<u32>() {
                    assert!(
                        !(9091..=9101).contains(&p),
                        "leftover {family} rule: {line}"
                    );
                }
            }
        }
        for table in ["2091", "2092"] {
            let out = Command::new("ip")
                .args([family, "route", "show", "table", table])
                .output()
                .expect("ip route show");
            let routes = String::from_utf8_lossy(&out.stdout);
            assert!(
                routes.trim().is_empty(),
                "leftover {family} routes in table {table}: {routes}"
            );
        }
    }
}

/// Port 53 traffic to private/LAN IPv4 and ULA IPv6 resolvers enters the TUN's
/// `hijack-dns` over both UDP and TCP instead of leaking via `#317`'s private
/// exclusions, while `localdns` (`SO_BINDTOIFINDEX`) resolves direct domains
/// through those same resolvers without looping, `127.0.0.53:53` loopback DNS
/// stays on `lo`, and non-53 LAN traffic still bypasses the TUN.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs root in a network namespace of its own: test/netns/run.sh"]
async fn lan_dns_queries_enter_the_tun_without_leaking_or_looping() {
    use hickory_proto::op::{Message, MessageType, ResponseCode};
    use hickory_proto::rr::{RData, Record, RecordType};

    use crate::config::{EngineConfig, Platform, Role, TunConfig};
    use crate::engine::Engine;
    use crate::request::ApplyRequest;

    if let Some(why) = skip_reason() {
        eprintln!("SKIP: {why}");
        return;
    }
    let _ipv6 = Pt0Ipv6Guard::enable("0");
    let trap = DnsTrap::start("10.243.0.2:53,[fd00:243::2]:53", "lan");
    let lan_echo = Command::new("ip")
        .args(["netns", "exec", UPLINK])
        .arg(std::env::current_exe().expect("this binary"))
        .args([
            "--exact",
            "runtime::netns_helper::echo",
            "--ignored",
            "--nocapture",
        ])
        .env("PPVPN_NETNS_ECHO", "10.243.0.2:7053")
        .spawn()
        .expect("lan echo");

    // Simulate systemd-resolved's loopback stub (127.0.0.53:53) inside ppvpn-t.
    let stub_sock = std::net::UdpSocket::bind("127.0.0.53:53").expect("bind 127.0.0.53:53");
    stub_sock.set_nonblocking(true).unwrap();
    let stub = tokio::net::UdpSocket::from_std(stub_sock).unwrap();
    let stub_task = tokio::spawn(async move {
        let mut buf = [0u8; 2048];
        while let Ok((n, peer)) = stub.recv_from(&mut buf).await {
            let Ok(req) = Message::from_vec(&buf[..n]) else {
                continue;
            };
            let Some(q) = req.queries.first().cloned() else {
                continue;
            };
            let mut resp = Message::new(req.id, MessageType::Response, req.op_code);
            resp.metadata.response_code = ResponseCode::NoError;
            resp.add_query(q.clone());
            resp.add_answer(Record::from_rdata(
                q.name.clone(),
                60,
                RData::A(std::net::Ipv4Addr::new(127, 0, 0, 88).into()),
            ));
            let _ = stub.send_to(&resp.to_vec().unwrap(), peer).await;
        }
    });

    let dir = std::env::temp_dir().join(format!("ppvpn-netns-landns-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let config = EngineConfig::new(Role::Tun, Platform::Linux, &dir).with_tun(
        TunConfig::new()
            .with_local_dns_servers(vec!["10.243.0.2:53".into(), "[fd00:243::2]:53".into()]),
    );
    let engine = Engine::new(config).await.expect("engine");
    engine
        .apply(ApplyRequest::new(dns_test_profile()))
        .await
        .expect("apply");
    engine.start().await.expect("start");

    let v4_lan: std::net::SocketAddr = "10.243.0.2:53".parse().unwrap();
    let v6_ula: std::net::SocketAddr = "[fd00:243::2]:53".parse().unwrap();

    // 1. Rejected domain queried directly against LAN IPv4 & ULA IPv6 resolvers
    // (UDP and TCP): intercepted by hijack-dns (REFUSED), 0 plaintext leaks.
    for (id, resp) in [
        (
            10,
            query_udp_dns(v4_lan, 10, "leak.blocked.test.", RecordType::A).await,
        ),
        (
            11,
            query_tcp_dns(v4_lan, 11, "leak.blocked.test.", RecordType::A).await,
        ),
        (
            12,
            query_udp_dns(v6_ula, 12, "leak.blocked.test.", RecordType::AAAA).await,
        ),
        (
            13,
            query_tcp_dns(v6_ula, 13, "leak.blocked.test.", RecordType::AAAA).await,
        ),
    ] {
        assert_eq!(
            resp.metadata.response_code,
            ResponseCode::Refused,
            "query {id} bypassed hijack-dns: {resp:?}"
        );
    }
    assert!(
        !trap.logged().contains("blocked.test"),
        "LAN resolver saw plaintext blocked.test query:\n{}",
        trap.logged()
    );

    // 2. Direct-routed domain queried against LAN IPv4 & ULA IPv6 resolvers
    // (UDP and TCP): intercepted by hijack-dns -> localdns -> SO_BINDTOIFINDEX
    // -> physical link without looping back into table 2092.
    for (id, resp) in [
        (
            20,
            query_udp_dns(v4_lan, 20, "ok.direct.test.", RecordType::A).await,
        ),
        (
            21,
            query_tcp_dns(v4_lan, 21, "ok.direct.test.", RecordType::A).await,
        ),
        (
            22,
            query_udp_dns(v6_ula, 22, "ok.direct.test.", RecordType::AAAA).await,
        ),
        (
            23,
            query_tcp_dns(v6_ula, 23, "ok.direct.test.", RecordType::AAAA).await,
        ),
    ] {
        assert_eq!(
            resp.metadata.response_code,
            ResponseCode::NoError,
            "direct query {id} failed: {resp:?}"
        );
        assert!(!resp.answers.is_empty(), "direct query {id} had no answers");
    }
    assert!(
        trap.logged().contains("ok.direct.test."),
        "localdns did not reach upstream LAN resolver:\n{}",
        trap.logged()
    );

    // 3. Loopback 127.0.0.53:53 (systemd-resolved) stays on `lo` (`lookup local`).
    let stub_resp = query_udp_dns(
        "127.0.0.53:53".parse().unwrap(),
        30,
        "stub.blocked.test.",
        RecordType::A,
    )
    .await;
    assert_eq!(stub_resp.metadata.response_code, ResponseCode::NoError);
    assert_eq!(
        stub_resp.answers[0].data,
        RData::A(std::net::Ipv4Addr::new(127, 0, 0, 88).into())
    );

    // 4. Non-53 LAN traffic (#317) still bypasses the TUN directly.
    let mut lan_conn = None;
    for _ in 0..30 {
        if let Ok(s) = tokio::net::TcpStream::connect("10.243.0.2:7053").await {
            lan_conn = Some(s);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let mut lan_conn = lan_conn.expect("connect non-53 LAN TCP");
    lan_conn.write_all(b"ping").await.unwrap();
    let mut echoed = [0u8; 4];
    lan_conn.read_exact(&mut echoed).await.unwrap();
    assert_eq!(&echoed, b"ping");
    drop(lan_conn);

    stub_task.abort();
    let mut lan_echo = lan_echo;
    let _ = lan_echo.kill();
    let _ = lan_echo.wait();

    let report = engine.shutdown().await.unwrap();
    assert!(report.leftovers.is_empty(), "{report:?}");
    assert_no_tun_leftovers();
    let _ = std::fs::remove_dir_all(&dir);
}

/// When `net.ipv6.conf.all.disable_ipv6=0` and `net.ipv6.conf.default.disable_ipv6=1`
/// while an active interface has IPv6 enabled per-link, `hostipv6::available()`
/// detects IPv6, `prepare_tun_ipv6` pre-enables IPv6 on `ppvpn0` so address
/// assignment succeeds and IPv6 traffic/DNS cannot bypass the TUN, direct
/// `engine.shutdown()` reaps the persistent `ppvpn0` and tables cleanly, and a
/// `SIGKILL`ed instance's persistent `ppvpn0` is reaped by the next `Engine::new`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs root in a network namespace of its own: test/netns/run.sh"]
async fn default_disable_ipv6_with_active_interface_routes_ipv6_into_the_tun() {
    use std::io::BufRead;
    use std::process::Stdio;

    use hickory_proto::op::ResponseCode;
    use hickory_proto::rr::RecordType;

    use crate::config::{EngineConfig, Platform, Role, TunConfig};
    use crate::engine::Engine;
    use crate::request::ApplyRequest;

    if let Some(why) = skip_reason() {
        eprintln!("SKIP: {why}");
        return;
    }
    let _ipv6 = Pt0Ipv6Guard::enable("1");
    assert!(crate::hostipv6::linux::default_disabled());
    assert!(
        crate::hostipv6::available(),
        "active IPv6 on pt0 must be detected"
    );
    assert_eq!(crate::hostipv6::route(), Ok(true));

    let trap = DnsTrap::start("[fd00:243::2]:53,[2001:db8:243::2]:53", "v6def");
    let mut gua_echo = Command::new("ip")
        .args(["netns", "exec", UPLINK])
        .arg(std::env::current_exe().expect("this binary"))
        .args([
            "--exact",
            "runtime::netns_helper::echo",
            "--ignored",
            "--nocapture",
        ])
        .env("PPVPN_NETNS_ECHO", "[2001:db8:243::2]:8443")
        .spawn()
        .expect("gua echo");

    let dir = std::env::temp_dir().join(format!("ppvpn-netns-defv6-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let config = EngineConfig::new(Role::Tun, Platform::Linux, &dir).with_tun(
        TunConfig::new()
            .with_local_dns_servers(vec!["[fd00:243::2]:53".into(), "10.243.0.2:53".into()]),
    );
    let engine = Engine::new(config).await.expect("engine");
    engine
        .apply(ApplyRequest::new(dns_test_profile()))
        .await
        .expect("apply");
    engine
        .start()
        .await
        .expect("start with default.disable_ipv6=1");

    let tun_addrs = Command::new("ip")
        .args(["-6", "addr", "show", "dev", "ppvpn0"])
        .output()
        .expect("ip -6 addr show dev ppvpn0");
    let tun_addrs = String::from_utf8_lossy(&tun_addrs.stdout);
    assert!(
        tun_addrs.contains("fde2:ec40:9312:c7fd::1/126"),
        "ppvpn0 missing IPv6 address: {tun_addrs}"
    );

    // Both ULA and GUA IPv6 DNS (UDP + TCP) enter hijack-dns, zero leak.
    for (id, addr) in [
        (40, "[fd00:243::2]:53".parse().unwrap()),
        (41, "[2001:db8:243::2]:53".parse().unwrap()),
    ] {
        let udp = query_udp_dns(addr, id, "v6.blocked.test.", RecordType::AAAA).await;
        let tcp = query_tcp_dns(addr, id + 10, "v6.blocked.test.", RecordType::AAAA).await;
        assert_eq!(udp.metadata.response_code, ResponseCode::Refused);
        assert_eq!(tcp.metadata.response_code, ResponseCode::Refused);
    }
    assert!(
        !trap.logged().contains("blocked.test"),
        "IPv6 DNS leaked under default.disable_ipv6=1:\n{}",
        trap.logged()
    );

    // Global IPv6 TCP must enter the TUN (whose proxy node is unreachable in
    // isolated netns) rather than leaking directly to pw0's `[2001:db8:243::2]:8443`.
    let leaked = tokio::time::timeout(Duration::from_millis(600), async {
        let mut s = tokio::net::TcpStream::connect("[2001:db8:243::2]:8443")
            .await
            .ok()?;
        s.write_all(b"ping").await.ok()?;
        let mut buf = [0u8; 4];
        s.read_exact(&mut buf).await.ok()?;
        Some(buf)
    })
    .await;
    assert!(
        !matches!(leaked, Ok(Some(b)) if &b == b"ping"),
        "global IPv6 TCP bypassed ppvpn0 and reached uplink directly!"
    );

    let _ = gua_echo.kill();
    let _ = gua_echo.wait();

    // Direct `shutdown()` (without `stop()`, matching `ppvpn-service`) must
    // reap the persistent `ppvpn0` and remove all rules and routes.
    let report = engine.shutdown().await.unwrap();
    assert!(report.leftovers.is_empty(), "{report:?}");
    assert_no_tun_leftovers();
    let _ = std::fs::remove_dir_all(&dir);

    // Crash recovery under `default.disable_ipv6=1`: a `SIGKILL`ed instance
    // leaves persistent `ppvpn0` up, and the next `Engine::new` sweeps both
    // `ppvpn0` and sail's ledger.
    let killed_dir =
        std::env::temp_dir().join(format!("ppvpn-netns-defv6-kill-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&killed_dir);
    std::fs::create_dir_all(&killed_dir).unwrap();
    let mut child = Command::new(std::env::current_exe().expect("this binary"))
        .args([
            "--exact",
            "runtime::netns_helper::engine",
            "--ignored",
            "--nocapture",
        ])
        .env("PPVPN_NETNS_ENGINE_DIR", &killed_dir)
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn helper engine");
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(stdout).lines() {
            let Ok(line) = line else { return };
            if line.contains("engine running") {
                let _ = tx.send(());
            }
        }
    });
    if rx.recv_timeout(Duration::from_secs(30)).is_err() {
        let _ = child.kill();
        panic!("helper engine did not start: {:?}", child.wait());
    }
    child.kill().expect("SIGKILL");
    child.wait().expect("wait killed child");
    assert!(
        std::path::Path::new("/sys/class/net/ppvpn0").exists(),
        "persistent ppvpn0 expected after SIGKILL before sweep"
    );

    let next = Engine::new(EngineConfig::new(Role::Tun, Platform::Linux, &killed_dir))
        .await
        .expect("next engine sweeps persistent ppvpn0");
    assert_no_tun_leftovers();
    let next_report = next.shutdown().await.unwrap();
    assert!(next_report.leftovers.is_empty(), "{next_report:?}");
    assert_no_tun_leftovers();
    let _ = std::fs::remove_dir_all(&killed_dir);
}

#[cfg(feature = "fault-injection")]
mod failures {
    use std::time::{Duration, Instant};

    use sail::embed::Options;
    use sail::fault::{self, Point};

    use super::super::sail::SailRuntime;
    use super::super::{Runtime, RuntimeState};
    use crate::tunrules::linux_tests::skip_reason;
    use crate::types::LeftoverKind;

    /// sail names its nftables table after the TUN (auto_redirect).
    const TUN: &str = "ppvpnft0";
    const TABLE: &str = "sail_ppvpnft0";

    fn run(program: &str, args: &str) -> String {
        let out = std::process::Command::new(program)
            .args(args.split_whitespace())
            .output()
            .expect(program);
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// What an instance could leave in this namespace (as sail's own
    /// teardown test): rules, routes of every table, nftables tables, links.
    fn system() -> String {
        [
            ("ip", "-4 rule"),
            ("ip", "-6 rule"),
            ("ip", "-4 route show table all"),
            ("ip", "-6 route show table all"),
            ("nft", "list tables"),
            ("ip", "-o link"),
        ]
        .iter()
        .map(|(p, a)| format!("$ {p} {a}\n{}", run(p, a)))
        .collect()
    }

    /// The system once it is still: an earlier test's teardown may still
    /// be going. (Nothing appears late by itself: run.sh's pt0 and the
    /// links here have IPv6 off, whose routes the kernel would add late.)
    fn settled() -> String {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut last = system();
        loop {
            std::thread::sleep(Duration::from_millis(300));
            let now = system();
            if now == last || Instant::now() >= deadline {
                return now;
            }
            last = now;
        }
    }

    fn config(redirect: bool) -> String {
        serde_json::json!({
            "log": { "level": "info" },
            "inbounds": [{
                "type": "tun", "tag": "tun", "interface_name": TUN,
                "address": ["172.31.235.1/30", "fdfe:235::1/126"],
                "auto_route": true, "auto_redirect": redirect
            }],
            "outbounds": [{ "type": "direct", "tag": "direct" }]
        })
        .to_string()
    }

    fn runtime(name: &str) -> SailRuntime {
        let dir = std::env::temp_dir().join(format!("ppvpn-netns-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        SailRuntime::new(Options::new().data_dir(dir)).unwrap()
    }

    /// Calls `stop` twice on an instance that no longer runs: each returns
    /// at once (no second teardown), with the same report.
    async fn stopped_twice_at_once(runtime: &SailRuntime) {
        let mut reports = Vec::new();
        for attempt in 1..=2 {
            let started = Instant::now();
            runtime.stop().await.unwrap();
            assert!(
                started.elapsed() < Duration::from_secs(1),
                "stop {attempt} took {:?}",
                started.elapsed()
            );
            reports.push(runtime.stop_leftovers());
        }
        assert_eq!(reports[0], reports[1], "the same report twice");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "needs root in a network namespace of its own: test/netns/run.sh"]
    async fn a_failed_instance_leaves_the_system_as_it_was() {
        if let Some(why) = skip_reason() {
            eprintln!("SKIP: {why}");
            return;
        }
        fault::disarm();
        let before = settled();
        let runtime = runtime("failed");
        runtime.start(&config(false)).await.unwrap();
        assert_ne!(system(), before, "routed once started");
        fault::arm(Point::EssentialTask);
        let mut states = runtime.states();
        let failed = tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                if let RuntimeState::Failed { message, .. } = states.borrow_and_update().clone() {
                    return message;
                }
                states.changed().await.unwrap();
            }
        })
        .await
        .expect("failed within 15 s");
        assert!(failed.contains("fault injected"), "{failed}");
        stopped_twice_at_once(&runtime).await;
        assert!(
            runtime.stop_leftovers().is_empty(),
            "{:?}",
            runtime.stop_leftovers()
        );
        assert_eq!(settled(), before, "the failure left the system changed");
        fault::disarm();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "needs root in a network namespace of its own: test/netns/run.sh"]
    async fn a_start_that_fails_once_routed_leaves_the_system_as_it_was() {
        if let Some(why) = skip_reason() {
            eprintln!("SKIP: {why}");
            return;
        }
        fault::disarm();
        let before = settled();
        let runtime = runtime("start-fails");
        fault::arm(Point::StartFails);
        let error = runtime.start(&config(false)).await.unwrap_err();
        assert!(error.message.contains("fault injected"), "{error}");
        stopped_twice_at_once(&runtime).await;
        assert_eq!(
            settled(),
            before,
            "the failed start left the system changed"
        );
        fault::disarm();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "needs root in a network namespace of its own: test/netns/run.sh"]
    async fn a_step_that_panics_is_left_with_its_kind_and_how_to_clear_it() {
        if let Some(why) = skip_reason() {
            eprintln!("SKIP: {why}");
            return;
        }
        fault::disarm();
        let before = settled();
        let runtime = runtime("step-panics");
        runtime.start(&config(true)).await.unwrap();
        fault::arm(Point::TeardownStep(format!("nft table inet {TABLE}")));
        runtime.stop().await.unwrap();
        let left = runtime.stop_leftovers();
        let table = left
            .iter()
            .find(|l| l.name.contains(TABLE))
            .unwrap_or_else(|| panic!("the table is reported: {left:?}"));
        assert_eq!(table.kind, LeftoverKind::Rule, "{table:?}");
        let clear = table
            .detail
            .split("clear it with `")
            .nth(1)
            .and_then(|rest| rest.split('`').next())
            .unwrap_or_else(|| panic!("how to clear it: {table:?}"));
        let status = std::process::Command::new("sh")
            .args(["-c", clear])
            .status()
            .unwrap();
        assert!(status.success(), "{clear}");
        assert_eq!(settled(), before, "more than the table was left");
        fault::disarm();
    }

    /// G7: an Engine with a TUN, its process killed with SIGKILL (no stop,
    /// no drop), leaves its rules and routes; the next `Engine::new` on the
    /// same state_dir sweeps them (sail's ledger and tunrules), and the
    /// system is as before the killed one started.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "needs root in a network namespace of its own: test/netns/run.sh"]
    async fn the_next_engine_sweeps_what_a_killed_one_left() {
        use std::io::BufRead;
        use std::process::{Command, Stdio};

        use crate::config::{EngineConfig, Platform, Role};
        use crate::engine::Engine;

        if let Some(why) = skip_reason() {
            eprintln!("SKIP: {why}");
            return;
        }
        fault::disarm();
        let before = settled();
        let dir = std::env::temp_dir().join(format!("ppvpn-netns-killed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut child = Command::new(std::env::current_exe().expect("this binary"))
            .args([
                "--exact",
                "runtime::netns_helper::engine",
                "--ignored",
                "--nocapture",
            ])
            .env("PPVPN_NETNS_ENGINE_DIR", &dir)
            .stdout(Stdio::piped())
            .spawn()
            .expect("the engine");
        let stdout = child.stdout.take().unwrap();
        let (running, ran) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stdout).lines() {
                let Ok(line) = line else { return };
                if line.contains("engine running") {
                    let _ = running.send(());
                }
            }
        });
        if ran.recv_timeout(Duration::from_secs(30)).is_err() {
            let _ = child.kill();
            panic!("the engine did not start within 30 s: {:?}", child.wait());
        }
        assert_ne!(system(), before, "routed once started");

        child.kill().expect("SIGKILL");
        child.wait().expect("reaped");
        let left = settled();
        assert_ne!(
            left, before,
            "a killed engine leaves its rules (nothing to sweep otherwise)"
        );

        let engine = Engine::new(EngineConfig::new(Role::Tun, Platform::Linux, &dir))
            .await
            .expect("the next engine");
        assert_eq!(
            settled(),
            before,
            "the next engine's sweep left the system changed"
        );
        let report = engine.shutdown().await.unwrap();
        assert!(report.leftovers.is_empty(), "{report:?}");
        assert_eq!(settled(), before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The engine's side of #208: a TUN instance whose runtime fails goes
    /// Fatal, and the system is as before it started without the host's
    /// shutdown; the later shutdown has nothing left to report.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "needs root in a network namespace of its own: test/netns/run.sh"]
    async fn the_engine_undoes_a_failed_runtime_without_the_host() {
        use std::sync::Arc;

        use crate::config::{EngineConfig, Platform, Role};
        use crate::engine::Engine;
        use crate::request::ApplyRequest;
        use crate::status::EngineState;

        if let Some(why) = skip_reason() {
            eprintln!("SKIP: {why}");
            return;
        }
        fault::disarm();
        let before = settled();
        let dir = std::env::temp_dir().join(format!("ppvpn-netns-engine-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let engine = Engine::with_runtime(
            EngineConfig::new(Role::Tun, Platform::Linux, &dir),
            Arc::new(runtime("engine")),
        );
        engine.enable_routing_for_test();
        let profile = std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../testdata/golden/contract/profiles/base.json"
        ))
        .unwrap();
        engine.apply(ApplyRequest::new(profile)).await.unwrap();
        engine.start().await.unwrap();
        assert_ne!(system(), before, "routed once started");

        fault::arm(Point::EssentialTask);
        tokio::time::timeout(Duration::from_secs(15), async {
            while !matches!(engine.status().state, EngineState::Fatal { .. }) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("Fatal within 15 s");
        fault::disarm();
        // No shutdown yet: the engine stopped the runtime itself.
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut now = settled();
        while now != before && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(300)).await;
            now = settled();
        }
        assert_eq!(now, before, "the failed runtime left the system changed");

        let report = engine.shutdown().await.unwrap();
        assert!(report.leftovers.is_empty(), "{report:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
