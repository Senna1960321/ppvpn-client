use std::path::PathBuf;

use serde_json::{json, Value};

use super::*;
use crate::config::Platform;

fn golden(path: &str) -> Profile {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/golden")
        .join(path);
    let data = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    crate::profile::parse(&data).unwrap()
}

/// The contract golden's profile: VLESS+REALITY and SS2022 (EIH) behind a
/// failover group, AnyTLS alone; private bypass, a rule to a fixed node.
fn contract() -> Profile {
    golden("contract/profiles/base.json")
}

/// The routing golden's profile: SS2022 failover, AnyTLS, rejects, ports,
/// CIDRs, a baseline rule and a rule set.
fn routing() -> Profile {
    golden("routing/profiles/base.json")
}

const NODE_1: &str = "3f2c9a1e-0000-4000-8000-000000000001-128";
const NODE_2: &str = "3f2c9a1e-0000-4000-8000-000000000002-129";

fn local_proxy() -> LocalProxy {
    LocalProxy {
        listen: "127.0.0.1".into(),
        port: 7890,
        prefix: "abcd1234".into(),
        password: "secret".into(),
    }
}

fn value(t: &Translation) -> Value {
    serde_json::from_str(&t.json).unwrap()
}

fn outbound<'a>(config: &'a Value, tag: &str) -> &'a Value {
    config["outbounds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["tag"] == tag)
        .unwrap_or_else(|| panic!("no outbound {tag}"))
}

/// Every fixture: sail loads it with no error and no warning.
#[test]
fn every_fixture_passes_sail_check() {
    let mut rule_sets = HashMap::new();
    rule_sets.insert(
        "cn-site".to_owned(),
        RuleSetFile {
            path: "/nonexistent/cn-site.srs".into(),
            mirror_dns: true,
        },
    );
    let fixtures: Vec<(&str, Profile, Options)> = vec![
        ("contract", contract(), Options::default()),
        (
            "contract, local and system proxy",
            contract(),
            Options {
                local_proxy: Some(local_proxy()),
                system_proxy_port: Some(7891),
                log_level: "info".into(),
                ..Options::default()
            },
        ),
        (
            "contract, pinned and selected",
            contract(),
            Options {
                selected_node_id: Some(NODE_2.into()),
                pins: HashMap::from([(NODE_1.to_owned(), "9002".to_owned())]),
                ..Options::default()
            },
        ),
        (
            "routing, rule set unavailable",
            routing(),
            Options::default(),
        ),
        (
            "routing, global",
            routing(),
            Options {
                mode: RoutingMode::Global,
                ..Options::default()
            },
        ),
        (
            "routing, final reject",
            with_final(routing(), "reject"),
            Options::default(),
        ),
        (
            "routing, final direct",
            with_final(routing(), "direct"),
            Options::default(),
        ),
        (
            "contract, TUN desktop",
            contract(),
            Options {
                tun: Some(desktop_tun(LocalDns::System)),
                local_proxy: Some(local_proxy()),
                ..Options::default()
            },
        ),
        (
            "contract, TUN desktop without IPv6, host DNS servers",
            contract(),
            Options {
                tun: Some(Tun {
                    ipv6: false,
                    ..desktop_tun(LocalDns::Servers(vec![
                        "192.168.50.1:53".parse().unwrap(),
                        "[2001:db8::53]:5353".parse().unwrap(),
                    ]))
                }),
                ..Options::default()
            },
        ),
        (
            "contract, TUN desktop, dns-local listener, unnamed (macOS)",
            contract(),
            Options {
                tun: Some(Tun {
                    interface_name: interface_name(Platform::Macos).into(),
                    ..desktop_tun(listener())
                }),
                ..Options::default()
            },
        ),
        (
            "contract, TUN desktop, dns-local listener, Windows name",
            contract(),
            Options {
                tun: Some(Tun {
                    interface_name: interface_name(Platform::Windows).into(),
                    ..desktop_tun(listener())
                }),
                ..Options::default()
            },
        ),
        (
            "contract, TUN desktop without a host IPv6 path",
            contract(),
            Options {
                tun: Some(Tun {
                    no_host_ipv6_route: true,
                    ..desktop_tun(LocalDns::System)
                }),
                local_proxy: Some(local_proxy()),
                ..Options::default()
            },
        ),
        (
            "routing, TUN desktop, final direct",
            with_final(routing(), "direct"),
            Options {
                tun: Some(desktop_tun(LocalDns::System)),
                ..Options::default()
            },
        ),
    ];
    // All of them, so one run shows every failure.
    let mut failures = Vec::new();
    for (name, profile, options) in fixtures {
        match translate(&profile, &options) {
            Err(e) => failures.push(format!("{name}: {e:?}")),
            Ok(t) => {
                if let Err(e) = check(&t.json) {
                    failures.push(format!("{name}: {}\n{}", e.message, t.json));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
    // With its local copy (the file itself is read at start, not checked).
    let translation = translate(
        &routing(),
        &Options {
            rule_sets,
            ..Options::default()
        },
    )
    .unwrap();
    let config = value(&translation);
    assert_eq!(
        config["route"]["rule_set"],
        json!([{"type": "local", "tag": "rule-set-cn-site", "format": "binary", "path": "/nonexistent/cn-site.srs"}])
    );
}

fn with_final(mut profile: Profile, kind: &str) -> Profile {
    profile.routing.final_action = RoutingAction {
        kind: kind.into(),
        target: String::new(),
        node_id: String::new(),
    };
    profile
}

#[test]
fn tags_are_gos() {
    // Go: "node-" + hex(sha256(id)[:8]); member: + "-" + hex(sha256(key)[:4]).
    assert_eq!(
        node_tag("node-a"),
        format!("node-{}", hex_prefix("node-a", 8))
    );
    assert_eq!(node_tag("node-a").len(), "node-".len() + 16);
    assert_eq!(
        ingress_tag("node-a", "a-1").len(),
        "node-".len() + 16 + 1 + 8
    );
    assert_ne!(ingress_tag("node-a", "a-1"), ingress_tag("node-a", "a-2"));
}

#[test]
fn a_multi_ingress_node_is_a_selector_over_fallback_and_ingresses() {
    let t = translate(&contract(), &Options::default()).unwrap();
    let config = value(&t);
    let node = node_tag(NODE_1);
    let auto = format!("{node}{AUTO_SUFFIX}");
    let members = vec![ingress_tag(NODE_1, "9001"), ingress_tag(NODE_1, "9002")];

    let selector = outbound(&config, &node);
    assert_eq!(selector["type"], "selector");
    assert_eq!(selector["default"], auto.as_str());
    assert_eq!(selector["outbounds"], json!([auto, members[0], members[1]]));

    let fallback = outbound(&config, &auto);
    assert_eq!(fallback["type"], "fallback");
    assert_eq!(fallback["outbounds"], json!(members));
    // docs/backend-profile.md, 故障转移语义: two URLs, either passes on
    // 2xx/3xx; 2 failed rounds down, 3 passed up; 2 s per member's dial;
    // 60 s on a healthy member after a switch.
    assert_eq!(
        fallback["url"],
        json!([
            "http://www.gstatic.com/generate_204",
            "http://cp.cloudflare.com/generate_204"
        ])
    );
    assert_eq!(fallback["url_policy"], "any");
    assert_eq!(fallback["expected_status"], "200-399");
    assert_eq!(fallback["interval"], "15s");
    assert_eq!(fallback["timeout"], "5s");
    assert_eq!(fallback["dial_timeout"], "2s");
    assert_eq!(
        fallback["debounce"],
        json!({ "fail_after": 2, "recover_after": 3, "min_dwell": "60s" })
    );

    assert_eq!(t.groups[&node], auto);
    assert_eq!(t.members[&node], members);
    assert_eq!(t.ingress_keys[&members[1]], "9002");
    assert_eq!(t.outbound_nodes[&members[0]], NODE_1);

    // VLESS + REALITY, dialled at the IP, uTLS on.
    let vless = outbound(&config, &members[0]);
    assert_eq!(vless["type"], "vless");
    assert_eq!(vless["server"], "8.8.8.8");
    assert_eq!(vless["flow"], "xtls-rprx-vision");
    assert_eq!(vless["tls"]["server_name"], "tyo-01.edge.example.com");
    assert_eq!(vless["tls"]["reality"]["short_id"], "01");
    assert_eq!(
        vless["tls"]["utls"],
        json!({"enabled": true, "fingerprint": "chrome"})
    );

    // SS2022 EIH: iPSKs then the uPSK; no IP, so the domain.
    let ss = outbound(&config, &members[1]);
    assert_eq!(ss["type"], "shadowsocks");
    assert_eq!(ss["server"], "tyo-01-relay.edge.example.com");
    assert_eq!(
        ss["password"],
        "AQEBAQEBAQEBAQEBAQEBAQ==:AAAAAAAAAAAAAAAAAAAAAA=="
    );

    // A single ingress is the node itself.
    let anytls = outbound(&config, &node_tag(NODE_2));
    assert_eq!(anytls["type"], "anytls");
    assert_eq!(
        anytls["tls"],
        json!({"enabled": true, "server_name": "sjc-01.edge.example.com"})
    );
    assert_eq!(t.ingress_keys[&node_tag(NODE_2)], "9003");

    let selected = outbound(&config, SELECTED_TAG);
    assert_eq!(selected["outbounds"], json!([node, node_tag(NODE_2)]));
    assert_eq!(selected["default"], node.as_str());
}

#[test]
fn a_pin_is_the_node_selectors_default_and_the_host_selection_wins() {
    let options = Options {
        selected_node_id: Some(NODE_2.into()),
        pins: HashMap::from([(NODE_1.to_owned(), "9002".to_owned())]),
        ..Options::default()
    };
    let config = value(&translate(&contract(), &options).unwrap());
    assert_eq!(
        outbound(&config, &node_tag(NODE_1))["default"],
        ingress_tag(NODE_1, "9002").as_str()
    );
    assert_eq!(
        outbound(&config, SELECTED_TAG)["default"],
        node_tag(NODE_2).as_str()
    );

    let unknown = Options {
        selected_node_id: Some("nope".into()),
        ..Options::default()
    };
    assert_eq!(
        translate(&contract(), &unknown).unwrap_err().code,
        codes::CORE_OPERATION_FAILED
    );
}

#[test]
fn profile_rules_in_order_then_final() {
    let config = value(&translate(&routing(), &Options::default()).unwrap());
    let rules = config["route"]["rules"].as_array().unwrap();
    assert_eq!(
        rules.clone(),
        vec![
            json!({"ip_cidr": ["172.16.0.0/12"], "action": "route", "outbound": "direct"}),
            json!({"domain": ["blocked.example"], "domain_suffix": [".blocked.example"], "action": "reject", "method": "default"}),
            json!({"port": [25], "action": "reject", "method": "default"}),
            // D4: node-b carries no UDP.
            json!({"domain": ["video.example"], "domain_suffix": [".video.example"], "network": ["udp"], "action": "reject", "method": "default"}),
            json!({"domain": ["video.example"], "domain_suffix": [".video.example"], "action": "route", "outbound": node_tag("node-b")}),
            json!({"domain": ["direct.test"], "domain_suffix": [".direct.test"], "action": "route", "outbound": "direct"}),
            json!({"ip_cidr": ["203.0.113.0/24", "2001:db8:1::/48"], "action": "route", "outbound": "direct"}),
            // "cn" is gone: its only matcher is an unavailable rule set.
        ]
    );
    assert_eq!(config["route"]["final"], SELECTED_TAG);
    assert!(config["route"].get("rule_set").is_none());
    assert_eq!(outbound(&config, DIRECT_TAG)["type"], "direct");
}

#[test]
fn private_is_gos_list() {
    let config = value(&translate(&contract(), &Options::default()).unwrap());
    let rules = config["route"]["rules"].as_array().unwrap();
    assert_eq!(rules[0]["ip_cidr"], json!(PRIVATE_PREFIXES));
}

#[test]
fn global_keeps_baseline_rules_and_proxies_the_rest() {
    let options = Options {
        mode: RoutingMode::Global,
        ..Options::default()
    };
    let config = value(&translate(&routing(), &options).unwrap());
    assert_eq!(
        config["route"]["rules"],
        json!([{"ip_cidr": ["172.16.0.0/12"], "action": "route", "outbound": "direct"}])
    );
    assert_eq!(config["route"]["final"], SELECTED_TAG);
}

#[test]
fn final_reject_is_a_catch_all_rule() {
    let config = value(&translate(&with_final(routing(), "reject"), &Options::default()).unwrap());
    let rules = config["route"]["rules"].as_array().unwrap();
    assert_eq!(
        rules.last().unwrap(),
        &json!({"network": ["tcp", "udp"], "action": "reject", "method": "default"})
    );
    assert!(config["route"].get("final").is_none());
}

#[test]
fn local_proxy_users_go_to_their_node_and_strangers_are_rejected() {
    let options = Options {
        local_proxy: Some(local_proxy()),
        system_proxy_port: Some(7891),
        ..Options::default()
    };
    let config = value(&translate(&contract(), &options).unwrap());
    let inbounds = config["inbounds"].as_array().unwrap();
    assert_eq!(
        inbounds[0],
        json!({
            "type": "mixed",
            "tag": "local-proxy",
            "listen": "127.0.0.1",
            "listen_port": 7890,
            "users": [
                {"username": format!("abcd1234-{NODE_1}"), "password": "secret"},
                {"username": format!("abcd1234-{NODE_2}"), "password": "secret"},
                {"username": "abcd1234", "password": "secret"},
            ],
        })
    );
    assert_eq!(
        inbounds[1],
        json!({"type": "mixed", "tag": "system-proxy", "listen": "127.0.0.1", "listen_port": 7891})
    );
    let rules = config["route"]["rules"].as_array().unwrap();
    assert_eq!(
        rules[0],
        json!({"inbound": ["local-proxy"], "auth_user": [format!("abcd1234-{NODE_1}")], "action": "route", "outbound": node_tag(NODE_1)})
    );
    // D4: NODE_2's user carries no UDP.
    assert_eq!(
        rules[1],
        json!({"inbound": ["local-proxy"], "auth_user": [format!("abcd1234-{NODE_2}")], "network": ["udp"], "action": "reject", "method": "default"})
    );
    assert_eq!(rules[3]["type"], "logical");
    assert_eq!(
        rules[3]["rules"][1],
        json!({"auth_user": ["abcd1234"], "invert": true})
    );
    // Then the profile's own rules.
    assert_eq!(rules[4]["ip_cidr"], json!(PRIVATE_PREFIXES));
}

fn desktop_tun(local_dns: LocalDns) -> Tun {
    Tun {
        desktop: true,
        ipv6: true,
        no_host_ipv6_route: false,
        interface_name: interface_name(Platform::Linux).into(),
        local_dns,
    }
}

fn tun_options() -> Options {
    Options {
        tun: Some(desktop_tun(LocalDns::System)),
        ..Options::default()
    }
}

#[test]
fn tun_rules_lead_then_ingress_bypass_then_profile() {
    let config = value(&translate(&contract(), &tun_options()).unwrap());
    let rules = config["route"]["rules"].as_array().unwrap();
    assert_eq!(rules[0], json!({"inbound": ["tun"], "action": "sniff"}));
    assert_eq!(
        rules[1],
        json!({"inbound": ["tun"], "action": "route-options", "override_destination": true})
    );
    assert_eq!(rules[2]["action"], "hijack-dns");
    assert_eq!(
        rules[3],
        json!({"inbound": ["tun"], "port": [53], "action": "hijack-dns"})
    );
    assert_eq!(
        rules[4]["ip_cidr"],
        json!(["10.60.159.88/30", "fde2:ec40:9312:c7fd::/126"])
    );
    assert_eq!(rules[5]["type"], "logical");
    assert_eq!(rules[6]["ip_cidr"], json!(PRIVATE_PREFIXES));
    assert_eq!(rules[6]["outbound"], "direct");
    // Every ingress, primary and backup, by domain and by IP.
    assert_eq!(
        rules[7..12].to_vec(),
        vec![
            json!({"domain": ["tyo-01.edge.example.com"], "action": "route", "outbound": "direct"}),
            json!({"ip_cidr": ["8.8.8.8"], "action": "route", "outbound": "direct"}),
            json!({"domain": ["tyo-01-relay.edge.example.com"], "action": "route", "outbound": "direct"}),
            json!({"domain": ["sjc-01.edge.example.com"], "action": "route", "outbound": "direct"}),
            json!({"ip_cidr": ["1.1.1.1"], "action": "route", "outbound": "direct"}),
        ]
    );
    // The profile's bypass-private rule follows.
    assert_eq!(rules[12]["ip_cidr"], json!(PRIVATE_PREFIXES));
    assert_eq!(config["route"]["auto_detect_interface"], true);
    assert_eq!(
        config["route"]["default_domain_resolver"],
        json!({"server": "dns-local"})
    );
}

#[test]
fn desktop_tun_routes_ipv6_and_keeps_ingresses_out() {
    let config = value(&translate(&contract(), &tun_options()).unwrap());
    let tun = &config["inbounds"][0];
    assert_eq!(tun["type"], "tun");
    assert_eq!(
        tun["address"],
        json!(["10.60.159.89/30", "fde2:ec40:9312:c7fd::1/126"])
    );
    assert_eq!(tun["auto_route"], true);
    assert_eq!(tun["strict_route"], true);
    assert_eq!(tun["iproute2_table_index"], 2091);
    assert_eq!(tun["iproute2_rule_index"], 9091);
    let excluded: Vec<&str> = tun["route_exclude_address"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap())
        .collect();
    for prefix in [
        "8.8.8.8/32",
        "1.1.1.1/32",
        "224.0.0.0/4",
        "255.255.255.255/32",
        "169.254.0.0/16",
        "fe80::/10",
        "ff00::/8",
    ] {
        assert!(excluded.contains(&prefix), "{prefix}: {excluded:?}");
    }
    assert!(
        excluded.windows(2).all(|pair| pair[0] < pair[1]),
        "canonical set: {excluded:?}"
    );
    // The private networks are included too, less the TUN's own (#317).
    for private in ["172.16.0.0/12", "192.168.0.0/16", "100.64.0.0/10"] {
        assert!(excluded.contains(&private), "{private}: {excluded:?}");
    }
    assert!(
        !excluded.contains(&"10.0.0.0/8"),
        "the TUN's /30 is in 10/8"
    );
    assert!(excluded
        .iter()
        .any(|p| p.contains(':') && p.starts_with("fc")));
    assert!(tun.get("stack").is_none(), "sail warns on stack");

    let no_ipv6 = Options {
        tun: Some(Tun {
            ipv6: false,
            ..desktop_tun(LocalDns::System)
        }),
        ..Options::default()
    };
    let config = value(&translate(&contract(), &no_ipv6).unwrap());
    let tun = &config["inbounds"][0];
    assert_eq!(tun["address"], json!(["10.60.159.89/30"]));
    let excluded = tun["route_exclude_address"].as_array().unwrap();
    for prefix in [
        "8.8.8.8/32",
        "1.1.1.1/32",
        "224.0.0.0/4",
        "255.255.255.255/32",
        "169.254.0.0/16",
    ] {
        assert!(excluded.contains(&json!(prefix)), "{prefix}: {excluded:?}");
    }
    assert!(
        excluded.iter().all(|p| !p.as_str().unwrap().contains(':')),
        "no IPv6 without the TUN's IPv6: {excluded:?}"
    );
    assert!(excluded.contains(&json!("192.168.0.0/16")));

    // Mobile: the host built the tunnel, with IPv6 (#511).
    let mobile = Options {
        tun: Some(mobile_tun(false)),
        ..Options::default()
    };
    let config = value(&translate(&contract(), &mobile).unwrap());
    assert_eq!(
        config["inbounds"][0],
        json!({"type": "tun", "tag": "tun", "address": ["10.60.159.89/30", "fde2:ec40:9312:c7fd::1/126"], "mtu": 9000})
    );
    assert!(config["route"].get("auto_detect_interface").is_none());
}

fn mobile_tun(no_host_ipv6_route: bool) -> Tun {
    Tun {
        desktop: false,
        ipv6: true,
        no_host_ipv6_route,
        interface_name: String::new(),
        local_dns: LocalDns::System,
    }
}

#[test]
fn dns_mirrors_domain_rules_in_order() {
    let mut options = tun_options();
    options.rule_sets.insert(
        "cn-site".into(),
        RuleSetFile {
            path: "/x/cn-site.srs".into(),
            mirror_dns: true,
        },
    );
    let config = value(&translate(&routing(), &options).unwrap());
    let dns = &config["dns"];
    assert_eq!(dns["final"], "dns-remote");
    assert_eq!(dns["reverse_mapping"], true);
    assert_eq!(dns["timeout"], "10s");
    let local = |d: &str| json!({"domain": [d], "action": "route", "server": "dns-local"});
    assert_eq!(
        dns["rules"].as_array().unwrap().clone(),
        vec![
            // The ingress bypass.
            local("a1.edge.example.com"),
            local("a2.edge.example.com"),
            local("b1.edge.example.com"),
            json!({"domain": ["blocked.example"], "domain_suffix": [".blocked.example"], "action": "reject"}),
            // The D4 reject before it is not mirrored: the name resolves.
            json!({"domain": ["video.example"], "domain_suffix": [".video.example"], "action": "route", "server": "dns-remote"}),
            json!({"domain": ["direct.test"], "domain_suffix": [".direct.test"], "action": "route", "server": "dns-local"}),
            json!({"rule_set": ["rule-set-cn-site"], "action": "route", "server": "dns-local"}),
        ]
    );

    options.rule_sets.get_mut("cn-site").unwrap().mirror_dns = false;
    let config = value(&translate(&routing(), &options).unwrap());
    let rules = config["dns"]["rules"].as_array().unwrap();
    assert!(
        rules.iter().all(|r| r.get("rule_set").is_none()),
        "a set with CIDRs never affects DNS"
    );
}

#[test]
fn dns_servers_local_then_remote_in_order() {
    let options = Options {
        tun: Some(desktop_tun(LocalDns::Servers(vec!["192.168.50.1:53"
            .parse()
            .unwrap()]))),
        ..Options::default()
    };
    let config = value(&translate(&with_final(contract(), "direct"), &options).unwrap());
    let dns = &config["dns"];
    assert_eq!(dns["final"], "dns-local");
    assert_eq!(
        dns["servers"],
        json!([
            {"type": "udp", "tag": "dns-local", "server": "192.168.50.1", "server_port": 53},
            {"type": "tls", "tag": "dns-remote-1.1.1.1", "server": "1.1.1.1", "detour": "selected"},
            {"type": "tls", "tag": "dns-remote-8.8.8.8", "server": "8.8.8.8", "detour": "selected"},
            {"type": "tls", "tag": "dns-remote-9.9.9.9", "server": "9.9.9.9", "detour": "selected"},
            {"type": "sequential", "tag": "dns-remote", "servers": ["dns-remote-1.1.1.1", "dns-remote-8.8.8.8", "dns-remote-9.9.9.9"], "attempt_timeout": "3s", "budget": "8s", "prefer_for": "10m"},
        ])
    );
    let empty = Options {
        tun: Some(desktop_tun(LocalDns::Servers(vec![]))),
        ..Options::default()
    };
    assert!(translate(&contract(), &empty).is_err());
}

#[test]
fn no_tun_no_dns() {
    let config = value(&translate(&contract(), &Options::default()).unwrap());
    assert!(config.get("dns").is_none());
    assert!(config["route"].get("default_domain_resolver").is_none());
}

#[test]
fn d4_rejects_udp_to_a_fixed_udp_less_node() {
    // A final to a fixed node without UDP: UDP is rejected before it.
    let mut profile = routing();
    profile.routing.final_action = RoutingAction {
        kind: "proxy".into(),
        target: "node".into(),
        node_id: "node-b".into(),
    };
    let config = value(&translate(&profile, &Options::default()).unwrap());
    let rules = config["route"]["rules"].as_array().unwrap();
    assert_eq!(
        rules.last().unwrap(),
        &json!({"network": ["udp"], "action": "reject", "method": "default"})
    );
    assert_eq!(config["route"]["final"], node_tag("node-b").as_str());

    // A TCP-only rule to it needs none.
    let mut profile = routing();
    profile.routing.rules[3].matcher.protocols = vec!["tcp".into()];
    let config = value(&translate(&profile, &Options::default()).unwrap());
    let rules = config["route"]["rules"].as_array().unwrap();
    assert!(rules.iter().all(|r| r["network"] != json!(["udp"])));

    // The selected node is the Engine's: nothing here.
    let mut profile = routing();
    profile.selection.default_node_id = "node-b".into();
    profile.routing.rules.clear();
    let config = value(&translate(&profile, &Options::default()).unwrap());
    assert!(config["route"].get("rules").is_none());
}

#[test]
fn local_dns_servers_as_go_reads_them() {
    use crate::localdns::Server;
    let read = |v: &[&str]| local_dns_servers(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    let server = |ip: &str, zone: Option<&str>, port| Server {
        ip: ip.parse().unwrap(),
        zone: zone.map(str::to_owned),
        port,
    };
    assert_eq!(
        read(&[
            " 192.168.50.1 ",
            "192.168.50.2:5353",
            "[2001:db8::1]:53",
            "2001:db8::2",
            "::ffff:192.168.50.3",
            // Link-local with its zone, by interface name or index, with
            // and without a port (Go: TestLocalDNSServers).
            "[fe80::1%en0]:53",
            "fe80::2%en0",
            "[fe80::3%6]:5353",
            "fe80::4%6",
        ])
        .unwrap(),
        vec![
            server("192.168.50.1", None, 53),
            server("192.168.50.2", None, 5353),
            server("2001:db8::1", None, 53),
            server("2001:db8::2", None, 53),
            server("192.168.50.3", None, 53),
            server("fe80::1", Some("en0"), 53),
            server("fe80::2", Some("en0"), 53),
            server("fe80::3", Some("6"), 5353),
            server("fe80::4", Some("6"), 53),
        ]
    );
    // Inside the tunnel: left out, the rest in order.
    assert_eq!(
        read(&[
            "10.60.159.90",
            "fe80::1%en0",
            "fde2:ec40:9312:c7fd::2",
            "192.168.1.1:5353",
        ])
        .unwrap(),
        vec![
            server("fe80::1", Some("en0"), 53),
            server("192.168.1.1", None, 5353),
        ]
    );
    for bad in [
        "dns.example",
        "0.0.0.0",
        "192.168.50.1:0",
        "[::]:53",
        "[::1]:abc",
        "",
        "[fe80::1%en0]",
        "[fe80::1%en0]:0",
        "fe80::1%",
        "[fe80::1%]:53",
        "192.168.50.1%en0",
        "[192.168.50.1%en0]:53",
        "dns.example%en0",
    ] {
        assert!(read(&[bad]).is_err(), "{bad}");
    }
}

#[test]
fn cidrs_are_masked_as_go_does() {
    assert_eq!(masked_prefix("10.1.2.3/8").as_deref(), Some("10.0.0.0/8"));
    assert_eq!(
        masked_prefix("2001:db8:1::5/48").as_deref(),
        Some("2001:db8:1::/48")
    );
    assert_eq!(masked_prefix("0.0.0.0/0").as_deref(), Some("0.0.0.0/0"));
    assert_eq!(masked_prefix("10.0.0.0/33"), None);
    assert_eq!(masked_prefix("10.0.0.0/08"), None);
    assert_eq!(masked_prefix("10.0.0.0"), None);
}

#[test]
fn without_a_host_ipv6_path_direct_hands_global_ipv6_its_domain() {
    let options = Options {
        tun: Some(Tun {
            no_host_ipv6_route: true,
            ..desktop_tun(LocalDns::System)
        }),
        ..Options::default()
    };
    let t = translate(&contract(), &options).unwrap();
    assert!(t.direct_ipv6_hand_off);
    let config = value(&t);
    let rules = config["route"]["rules"].as_array().unwrap();
    // After the TUN's own override, so it goes before for global IPv6.
    assert_eq!(
        rules[1],
        json!({"inbound": ["tun"], "action": "route-options", "override_destination": true})
    );
    assert_eq!(
        rules[2],
        json!({"inbound": ["tun"], "ip_cidr": ["2000::/3"], "action": "route-options", "override_destination": "proxy_and_direct"})
    );
    assert_eq!(
        outbound(&config, DIRECT_TAG),
        &json!({"type": "direct", "tag": "direct", "domain_resolver": {"server": "dns-local", "strategy": "ipv4_only"}})
    );
    // The TUN itself is the same as on a host with an IPv6 path.
    let with_path = value(&translate(&contract(), &tun_options()).unwrap());
    assert_eq!(config["inbounds"], with_path["inbounds"]);

    // On mobile the same, on a network without IPv6 (#511).
    let mobile = |no_host_ipv6_route| Options {
        tun: Some(mobile_tun(no_host_ipv6_route)),
        ..Options::default()
    };
    let t = translate(&contract(), &mobile(true)).unwrap();
    assert!(t.direct_ipv6_hand_off);
    let mobile_config = value(&t);
    assert_eq!(mobile_config["route"]["rules"][2], rules[2]);
    assert_eq!(
        outbound(&mobile_config, DIRECT_TAG),
        outbound(&config, DIRECT_TAG)
    );
    let with_path = value(&translate(&contract(), &mobile(false)).unwrap());
    assert_eq!(mobile_config["inbounds"], with_path["inbounds"]);

    // It needs the TUN's IPv6, and a host without an IPv6 path.
    for tun in [
        Tun {
            ipv6: false,
            no_host_ipv6_route: true,
            ..desktop_tun(LocalDns::System)
        },
        mobile_tun(false),
    ] {
        let options = Options {
            tun: Some(tun),
            ..Options::default()
        };
        let t = translate(&contract(), &options).unwrap();
        assert!(!t.direct_ipv6_hand_off);
        let config = value(&t);
        assert!(outbound(&config, DIRECT_TAG)
            .get("domain_resolver")
            .is_none());
        assert!(config["route"]["rules"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["override_destination"] != "proxy_and_direct"));
    }
}

fn listener() -> LocalDns {
    LocalDns::Listener("127.0.0.1:53053".parse().unwrap())
}

#[test]
fn dns_local_listener_is_asked_over_tcp() {
    let options = Options {
        tun: Some(desktop_tun(listener())),
        ..Options::default()
    };
    let config = value(&translate(&contract(), &options).unwrap());
    assert_eq!(
        config["dns"]["servers"][0],
        json!({"type": "tcp", "tag": "dns-local", "server": "127.0.0.1", "server_port": 53053})
    );
    assert_eq!(
        config["route"]["default_domain_resolver"],
        json!({"server": "dns-local"})
    );
}

#[test]
fn the_tun_is_named_per_platform() {
    assert_eq!(interface_name(Platform::Linux), "ppvpn0");
    assert_eq!(interface_name(Platform::Windows), "PPVPN");
    // The kernel numbers a utun; sail reports the one it got.
    assert_eq!(interface_name(Platform::Macos), "");
    assert_eq!(interface_name(Platform::Ios), "");
    let config = value(&translate(&contract(), &tun_options()).unwrap());
    assert_eq!(config["inbounds"][0]["interface_name"], "ppvpn0");
    let macos = Options {
        tun: Some(Tun {
            interface_name: interface_name(Platform::Macos).into(),
            ..desktop_tun(LocalDns::System)
        }),
        ..Options::default()
    };
    let config = value(&translate(&contract(), &macos).unwrap());
    assert!(config["inbounds"][0].get("interface_name").is_none());
}

#[test]
fn local_proxy_listens_where_configured() {
    let options = Options {
        local_proxy: Some(LocalProxy {
            listen: "::1".into(),
            ..local_proxy()
        }),
        ..Options::default()
    };
    let config = value(&translate(&contract(), &options).unwrap());
    assert_eq!(config["inbounds"][0]["listen"], "::1");
    let bad = Options {
        local_proxy: Some(LocalProxy {
            listen: "localhost".into(),
            ..local_proxy()
        }),
        ..Options::default()
    };
    assert!(
        translate(&contract(), &bad).is_err(),
        "listen must be an address"
    );
}

#[test]
fn debug_leaves_credentials_out() {
    // A value no field name or default could contain by chance.
    let secret = format!("redact-{:x}", std::process::id() as u64 * 7919 + 11);
    let local_proxy = LocalProxy {
        listen: "127.0.0.1".into(),
        port: 7890,
        prefix: "p".into(),
        password: secret.clone(),
    };
    let shown = format!("{local_proxy:?}");
    assert!(!shown.contains(&secret), "{shown}");
    assert!(shown.contains("7890"), "{shown}");

    let translation = Translation {
        json: format!(r#"{{"inbounds":[{{"password":"{secret}"}}]}}"#),
        node_tags: Default::default(),
        outbound_nodes: Default::default(),
        ingress_keys: Default::default(),
        groups: Default::default(),
        members: Default::default(),
        direct_ipv6_hand_off: false,
        rule_ids: Vec::new(),
        dns_members: Default::default(),
        dns_local_listener: false,
        check_interval: Default::default(),
    };
    let shown = format!("{translation:?}");
    assert!(!shown.contains(&secret), "{shown}");
    assert!(shown.contains("bytes"), "{shown}");
}

/// sail names a connection's rule by its index in `route.rules`: each
/// index maps back to the profile rule that made it (its D4 rejection
/// included) or to the engine's own rules.
#[test]
fn every_route_rule_maps_back_to_what_made_it() {
    let t = translate(&routing(), &Options::default()).unwrap();
    let config = value(&t);
    let rules = config["route"]["rules"].as_array().unwrap();
    assert_eq!(t.rule_ids.len(), rules.len());
    let video: Vec<usize> = (0..rules.len())
        .filter(|&i| rules[i]["domain"] == json!(["video.example"]))
        .collect();
    assert_eq!(video.len(), 2, "the rule and its D4 rejection");
    let id = &t.rule_ids[video[0]];
    assert!(video.iter().all(|&i| &t.rule_ids[i] == id));
    assert_ne!(id, "engine");

    let t = translate(&contract(), &tun_options()).unwrap();
    assert_eq!(t.rule_ids[0], "tun", "the TUN's sniff rule");
    assert_eq!(
        t.rule_ids.len(),
        value(&t)["route"]["rules"].as_array().unwrap().len()
    );
}

/// sail names a sequential DNS server's member; the translation records
/// which server it belongs to and the resolver it asks.
#[test]
fn dns_members_map_back_to_their_server() {
    let t = translate(&contract(), &tun_options()).unwrap();
    assert_eq!(
        t.dns_members.get("dns-remote-1.1.1.1"),
        Some(&("dns-remote".to_owned(), "1.1.1.1".to_owned()))
    );
    assert!(!t.dns_local_listener, "dns-local is sail's own here");
    let listener = Options {
        tun: Some(desktop_tun(LocalDns::Listener(
            "127.0.0.1:5353".parse().unwrap(),
        ))),
        ..Options::default()
    };
    assert!(
        translate(&contract(), &listener)
            .unwrap()
            .dns_local_listener
    );
}

/// The credentials a translation carries are what leftovers redact.
#[test]
fn secrets_are_the_translations_credentials() {
    let local = LocalProxy {
        listen: "127.0.0.1".into(),
        port: 7890,
        prefix: "pp".into(),
        password: format!("lp{:x}", std::process::id() as u64 * 7919 + 13),
    };
    let options = Options {
        local_proxy: Some(local.clone()),
        ..Options::default()
    };
    let t = translate(&contract(), &options).unwrap();
    let secrets = secrets(&t.json);
    assert!(secrets.contains(&local.password));
    assert!(secrets.iter().all(|s| s.len() >= 6));
}

/// sail takes a reload inbounds-only when the configuration differs from
/// the running one in its inbounds alone, compared field by field: the
/// translation is the same for the same inputs, and turning a listener on
/// changes the inbounds and nothing else (#221).
#[test]
fn a_translation_is_deterministic_and_a_listener_changes_only_the_inbounds() {
    let local = LocalProxy {
        listen: "127.0.0.1".into(),
        port: 7890,
        prefix: "pp".into(),
        password: format!("lp{:x}", std::process::id() as u64 * 7919 + 17),
    };
    let without = Options {
        local_proxy: Some(local.clone()),
        ..Options::default()
    };
    let with = Options {
        system_proxy_port: Some(7891),
        ..without.clone()
    };
    let a = translate(&contract(), &without).unwrap().json;
    let b = translate(&contract(), &without).unwrap().json;
    assert_eq!(a, b, "the same inputs, the same configuration");

    let mut a = value(&translate(&contract(), &without).unwrap());
    let mut b = value(&translate(&contract(), &with).unwrap());
    assert_ne!(a["inbounds"], b["inbounds"]);
    a.as_object_mut().unwrap().remove("inbounds");
    b.as_object_mut().unwrap().remove("inbounds");
    assert_eq!(a, b, "the system proxy listener changes the inbounds alone");
}

/// A local proxy listener left out of the run keeps its routing rules
/// (they name its inbound alone and match nothing without it): opening it
/// again changes the inbounds alone.
#[test]
fn a_left_out_local_proxy_keeps_its_rules() {
    let local = LocalProxy {
        listen: "127.0.0.1".into(),
        port: 7890,
        prefix: "pp".into(),
        password: format!("lp{:x}", std::process::id() as u64 * 7919 + 19),
    };
    let open = Options {
        local_proxy: Some(local),
        ..Options::default()
    };
    let left_out = Options {
        local_proxy_left_out: true,
        ..open.clone()
    };
    let mut open = value(&translate(&contract(), &open).unwrap());
    let mut left_out = value(&translate(&contract(), &left_out).unwrap());
    let has_listener = |config: &Value| {
        config["inbounds"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|i| i["tag"] == LOCAL_PROXY_INBOUND_TAG)
    };
    assert!(has_listener(&open));
    assert!(!has_listener(&left_out));
    open.as_object_mut().unwrap().remove("inbounds");
    left_out.as_object_mut().unwrap().remove("inbounds");
    assert_eq!(open, left_out, "the rest, rules included, is the same");
}

/// Go: internal/config TestRuleMappingAndFixedPriority. A profile rule's
/// matchers reach the engine normalised (an IDN to its A-label and the
/// trailing dot dropped, a suffix lowercased and also matching the domain
/// itself, a CIDR masked, a port range as start:end), and the local proxy's
/// rules always come before it.
#[test]
fn a_rule_maps_its_matchers_and_comes_after_the_local_proxy_rules() {
    let mut profile = contract();
    profile.routing.rules = vec![crate::profile::RoutingRule {
        id: "ordered".into(),
        matcher: RoutingMatch {
            domains: vec!["例子.测试.".into()],
            domain_suffixes: vec!["Example.COM".into()],
            ip_cidrs: vec!["2001:db8:1::5/32".into()],
            protocols: vec!["tcp".into()],
            ports: vec![443],
            port_ranges: vec!["8000-9000".into()],
            ..RoutingMatch::default()
        },
        action: RoutingAction {
            kind: "reject".into(),
            target: String::new(),
            node_id: String::new(),
        },
        baseline: false,
    }];
    let options = Options {
        local_proxy: Some(local_proxy()),
        ..Options::default()
    };
    let config = value(&translate(&profile, &options).unwrap());
    let rules = config["route"]["rules"].as_array().unwrap();
    let (mapped, before) = rules.split_last().unwrap();
    assert_eq!(
        mapped,
        &json!({
            "domain": ["xn--fsqu00a.xn--0zwm56d", "example.com"],
            "domain_suffix": [".example.com"],
            "ip_cidr": ["2001:db8::/32"],
            "network": ["tcp"],
            "port": [443],
            "port_range": ["8000:9000"],
            "action": "reject",
            "method": "default",
        })
    );
    // Every rule before it is the local proxy's: its users' routes and the
    // catch-all for any other user.
    assert!(!before.is_empty());
    for rule in before {
        assert!(
            rule.get("inbound").is_some() || rule["type"] == "logical",
            "{rule}"
        );
    }
}

/// #317: the desktop TUN keeps the private networks, the LAN among them,
/// out of its routes (a LAN host's connection to this one gets its replies
/// on the LAN), all but its own addresses.
#[test]
fn the_desktop_tun_routes_no_private_network_but_its_own() {
    let config = value(&translate(&contract(), &tun_options()).unwrap());
    let excluded: Vec<String> = config["inbounds"][0]["route_exclude_address"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap().to_owned())
        .collect();
    let covered = |ip: &str| {
        let ip: std::net::IpAddr = ip.parse().unwrap();
        excluded.iter().any(|p| super::tun::prefix_contains(p, ip))
    };
    for lan in [
        "10.1.2.3",
        "10.60.159.87",
        "10.60.159.92",
        "172.20.0.1",
        "192.168.1.1",
        "100.64.0.1",
        "fd00::1",
        "fde2:ec40:9312:c7fd::4",
    ] {
        assert!(covered(lan), "{lan} goes into the TUN");
    }
    for own in ["10.60.159.89", "10.60.159.90", "fde2:ec40:9312:c7fd::1"] {
        assert!(!covered(own), "the TUN's own {own} is excluded");
    }
    for public in ["8.8.4.4", "2001:db8::1"] {
        assert!(!covered(public), "{public} is excluded");
    }
}

#[test]
fn sail_outbound_translates_token_and_tls_fields() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine as _;

    use crate::profile::{Credentials, SailCredentials, Utls};

    let token = URL_SAFE_NO_PAD.encode([0x42u8; 32]);
    let spki_pin = "47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    let cert_pin = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    let mut profile = contract();
    let ingress = &mut profile.nodes[1].ingresses[0];
    ingress.protocol = "sail".into();
    ingress.endpoint.domain = "sail-01.edge.example.com".into();
    ingress.endpoint.ip = "1.1.1.1".into();
    ingress.endpoint.port = 8443;
    ingress.credentials = Credentials {
        sail: Some(SailCredentials {
            token: token.clone(),
        }),
        ..Credentials::default()
    };
    ingress.tls = Some(Tls {
        server_name: "sail-01.edge.example.com".into(),
        alpn: vec!["http/1.1".into()],
        insecure: true,
        utls: Some(Utls {
            enabled: true,
            fingerprint: "firefox".into(),
        }),
        record_fragment: true,
        certificate_public_key_sha256: vec![spki_pin.into()],
        certificate_sha256: vec![cert_pin.into()],
        reality: None,
    });

    crate::profile::validate(&profile, chrono::Utc::now()).expect("sail profile validates");
    let translated = translate(&profile, &Options::default()).unwrap();
    check(&translated.json).expect("sail v0.26+ accepts full sail outbound");
    let config = value(&translated);
    let sail = outbound(&config, &node_tag(NODE_2));
    assert_eq!(
        sail,
        &json!({
            "type": "sail",
            "tag": node_tag(NODE_2),
            "server": "1.1.1.1",
            "server_port": 8443,
            "token": token,
            "tls": {
                "enabled": true,
                "server_name": "sail-01.edge.example.com",
                "insecure": true,
                "alpn": ["http/1.1"],
                "record_fragment": true,
                "certificate_public_key_sha256": [spki_pin],
                "certificate_sha256": [cert_pin],
                "utls": {
                    "enabled": true,
                    "fingerprint": "firefox",
                },
            },
        })
    );

    // Explicit utls.enabled = false is preserved.
    let ingress = &mut profile.nodes[1].ingresses[0];
    ingress.tls.as_mut().unwrap().utls = Some(Utls {
        enabled: false,
        fingerprint: String::new(),
    });
    let config = value(&translate(&profile, &Options::default()).unwrap());
    let disabled_utls = outbound(&config, &node_tag(NODE_2));
    assert_eq!(disabled_utls["tls"]["utls"], json!({ "enabled": false }));

    // Minimal Sail TLS omits optional fields (utls, record_fragment, pins, insecure).
    let ingress = &mut profile.nodes[1].ingresses[0];
    ingress.endpoint.ip.clear();
    ingress.tls = Some(Tls {
        server_name: "sail-01.edge.example.com".into(),
        ..Tls::default()
    });
    crate::profile::validate(&profile, chrono::Utc::now()).expect("minimal sail profile validates");
    let translated = translate(&profile, &Options::default()).unwrap();
    check(&translated.json).expect("sail v0.26+ accepts minimal sail outbound");
    let config = value(&translated);
    let minimal = outbound(&config, &node_tag(NODE_2));
    assert_eq!(
        minimal,
        &json!({
            "type": "sail",
            "tag": node_tag(NODE_2),
            "server": "sail-01.edge.example.com",
            "server_port": 8443,
            "token": token,
            "tls": {
                "enabled": true,
                "server_name": "sail-01.edge.example.com",
            },
        })
    );
}

#[test]
fn ingress_order_reorders_fallback_group_appends_unlisted_and_keeps_manual_pin_priority() {
    let profile = contract();
    let tag_node1 = node_tag(NODE_1);
    let tag_auto = format!("{tag_node1}{AUTO_SUFFIX}");
    let tag_9001 = ingress_tag(NODE_1, "9001");
    let tag_9002 = ingress_tag(NODE_1, "9002");

    // Empty ingress_order preserves the profile's natural order.
    let baseline = translate(&profile, &Options::default()).unwrap();
    check(&baseline.json).unwrap();
    let base_cfg = value(&baseline);
    assert_eq!(
        outbound(&base_cfg, &tag_auto)["outbounds"],
        json!([tag_9001, tag_9002])
    );
    assert_eq!(
        outbound(&base_cfg, &tag_auto)["interrupt_exist_connections"],
        json!(false)
    );
    assert_eq!(
        outbound(&base_cfg, &tag_node1)["interrupt_exist_connections"],
        json!(false)
    );
    assert_eq!(outbound(&base_cfg, &tag_node1)["default"], json!(tag_auto));
    assert_eq!(
        baseline.members.get(&tag_node1),
        Some(&vec![tag_9001.clone(), tag_9002.clone()])
    );

    // Custom ingress_order puts listed known ingresses first, deduplicates,
    // ignores unknown keys, and appends unlisted ingresses in profile order.
    let reordered = translate(
        &profile,
        &Options {
            ingress_order: HashMap::from([(
                NODE_1.to_owned(),
                vec!["unknown-ep".into(), "9002".into(), "9002".into()],
            )]),
            ..Options::default()
        },
    )
    .unwrap();
    check(&reordered.json).unwrap();
    let reordered_cfg = value(&reordered);
    assert_eq!(
        outbound(&reordered_cfg, &tag_auto)["outbounds"],
        json!([tag_9002, tag_9001])
    );
    assert_eq!(
        outbound(&reordered_cfg, &tag_node1)["default"],
        json!(tag_auto)
    );
    assert_eq!(
        reordered.members.get(&tag_node1),
        Some(&vec![tag_9002.clone(), tag_9001.clone()])
    );

    // Manual pins keep highest priority even when ingress_order puts another
    // ingress first.
    let pinned = translate(
        &profile,
        &Options {
            pins: HashMap::from([(NODE_1.to_owned(), "9001".to_owned())]),
            ingress_order: HashMap::from([(NODE_1.to_owned(), vec!["9002".into(), "9001".into()])]),
            ..Options::default()
        },
    )
    .unwrap();
    check(&pinned.json).unwrap();
    let pinned_cfg = value(&pinned);
    assert_eq!(
        outbound(&pinned_cfg, &tag_auto)["outbounds"],
        json!([tag_9002, tag_9001])
    );
    assert_eq!(
        outbound(&pinned_cfg, &tag_node1)["default"],
        json!(tag_9001)
    );
}
