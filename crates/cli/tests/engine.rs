//! The commands against an applied profile: a daemon in this process on
//! ppvpn-core's in-memory runtime (nothing runs, nothing touches the
//! network), driven through the same control channel as the real one. What
//! is checked is the CLI's side: what it asks core, what it prints, and
//! what it writes back to `settings.json`.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ppvpn_cli::buildinfo::{BuildConfig, Profile};
use ppvpn_cli::client::Client;
use ppvpn_cli::control::Call;
use ppvpn_cli::daemon::Daemon;
use ppvpn_cli::env::{Env, Os};
use ppvpn_cli::paths::Paths;
use ppvpn_cli::Hooks;
use serde_json::{json, Value};

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../testdata/profiles/multi-ingress.json"
);
const TOKYO: &str = "3f2c9a1e-0000-4000-8000-000000000001-128";
const SAN_JOSE: &str = "3f2c9a1e-0000-4000-8000-000000000002-129";

fn fixture() -> Value {
    serde_json::from_slice(&std::fs::read(FIXTURE).unwrap()).unwrap()
}

/// Seconds since the epoch as RFC 3339 (UTC).
fn rfc3339(unix: u64) -> String {
    let (days, rest) = (unix / 86_400, unix % 86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3_600,
        rest % 3_600 / 60,
        rest % 60
    )
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// A daemon in this process and a CLI that talks to it.
struct Session {
    home: tempfile::TempDir,
    runtime: tokio::runtime::Runtime,
    serve: Option<tokio::task::JoinHandle<ppvpn_cli::error::Result<()>>>,
    hooks: Hooks,
}

impl Session {
    fn new() -> Session {
        // A short home under /tmp: the control socket lives under it.
        let home = tempfile::Builder::new()
            .prefix("ppe-")
            .tempdir_in("/tmp")
            .unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut session = Session {
            home,
            runtime,
            serve: None,
            hooks: Hooks {
                // A dev build reads the profile from PPVPN_PROFILE_FILE, so
                // no backend and no login are involved.
                build: Some(BuildConfig {
                    profile: Profile::Dev,
                    api_base: "https://api.example.com".to_string(),
                }),
                store: None,
            },
        };
        let paths = session.paths();
        paths.ensure().unwrap();
        let engine = {
            let _guard = session.runtime.enter();
            // The local proxy's state (its credentials) is real; nothing
            // listens on the in-memory runtime.
            ppvpn_core::internal::engine_on_fake_runtime(
                ppvpn_core::EngineConfig::new(
                    ppvpn_core::Role::Standard,
                    ppvpn_core::Platform::Linux,
                    &paths.state_dir,
                )
                .with_local_proxy(ppvpn_core::LocalProxyConfig::new().with_preferred_port(0)),
            )
        };
        let (daemon, listener) = {
            let _guard = session.runtime.enter();
            Daemon::bind_engine(&paths, engine).unwrap()
        };
        session.serve = Some(session.runtime.spawn(daemon.serve(listener)));
        session
    }

    fn profile_file(&self) -> PathBuf {
        self.home.path().join("profile.json")
    }

    fn write_profile(&self, profile: &Value) {
        std::fs::write(self.profile_file(), profile.to_string()).unwrap();
    }

    fn env(&self) -> Env {
        let home = self.home.path().to_str().unwrap();
        let state = format!("{home}/state");
        let config = format!("{home}/config");
        let profile = self.profile_file();
        Env::with_vars(
            Os::current(),
            &[
                ("HOME", home),
                ("XDG_STATE_HOME", &state),
                ("XDG_CONFIG_HOME", &config),
                ("PPVPN_PROFILE_FILE", profile.to_str().unwrap()),
            ],
        )
    }

    fn paths(&self) -> Paths {
        Paths::resolve(&self.env()).unwrap()
    }

    /// Runs `ppvpn --json <args>`: the exit code and the one JSON value.
    fn run(&self, args: &[&str]) -> (i32, Value) {
        let argv: Vec<std::ffi::OsString> = ["ppvpn", "--json"]
            .iter()
            .chain(args)
            .map(|arg| (*arg).into())
            .collect();
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let code = ppvpn_cli::run_with(&argv, &self.env(), &self.hooks, &mut stdout, &mut stderr);
        let text = String::from_utf8(stdout).unwrap();
        let value = serde_json::from_str(&text).unwrap_or_else(|_| {
            panic!(
                "{args:?} printed {text:?}; stderr: {}",
                String::from_utf8_lossy(&stderr)
            )
        });
        (code, value)
    }

    fn ok(&self, args: &[&str]) -> Value {
        let (code, value) = self.run(args);
        assert_eq!(code, 0, "{args:?}: {value}");
        assert_eq!(value["ok"], true, "{args:?}: {value}");
        value
    }

    fn settings(&self) -> Value {
        read_json(&self.paths().settings)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let paths = self.paths();
        if let Some(serve) = self.serve.take() {
            self.runtime.block_on(async {
                if let Ok(client) = Client::new(&paths) {
                    let _ = client.call(Call::Shutdown).await;
                }
                let _ = tokio::time::timeout(Duration::from_secs(15), serve).await;
            });
        }
    }
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

#[test]
fn rfc3339_matches_known_instants() {
    assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
    assert_eq!(rfc3339(951_782_400), "2000-02-29T00:00:00Z");
    assert_eq!(rfc3339(4_102_444_799), "2099-12-31T23:59:59Z");
}

#[test]
fn start_applies_the_profile_and_selections_are_saved_once_core_took_them() {
    let session = Session::new();
    session.write_profile(&fixture());

    let started = session.ok(&["start"]);
    assert_eq!(started["state"], "running", "{started}");
    assert_eq!(started["routing_mode"], "rules", "{started}");
    assert_eq!(started["selected_node_id"], TOKYO, "{started}");

    let nodes = session.ok(&["nodes"]);
    assert_eq!(nodes["selected_node_id"], TOKYO, "{nodes}");
    let ids: Vec<&str> = nodes["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|node| node["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [TOKYO, SAN_JOSE]);

    // Select: core takes it, then the CLI saves it.
    assert_eq!(
        session.ok(&["use", SAN_JOSE]),
        json!({"ok": true, "selected_node_id": SAN_JOSE})
    );
    assert_eq!(session.settings()["selected_node_id"], SAN_JOSE);
    assert_eq!(session.ok(&["nodes"])["selected_node_id"], SAN_JOSE);
    assert_eq!(session.ok(&["status"])["selected_node_id"], SAN_JOSE);

    // A node core does not know is an argument error and changes nothing.
    let before = std::fs::read(session.paths().settings).unwrap();
    let (code, refused) = session.run(&["use", "no-such-node"]);
    assert_eq!(
        (code, refused["code"].as_str()),
        (2, Some("NODE_NOT_FOUND")),
        "{refused}"
    );
    assert_eq!(std::fs::read(session.paths().settings).unwrap(), before);
    assert_eq!(session.ok(&["status"])["selected_node_id"], SAN_JOSE);
}

#[test]
fn ingress_pins_follow_core_and_are_saved() {
    let session = Session::new();
    session.write_profile(&fixture());
    session.ok(&["start"]);

    let pinned = |session: &Session| {
        let shown = session.ok(&["ingress", TOKYO]);
        let nodes = shown["nodes"].as_array().unwrap();
        assert_eq!(nodes.len(), 1, "{shown}");
        assert_eq!(
            nodes[0]["ingresses"].as_array().unwrap().len(),
            2,
            "{shown}"
        );
        nodes[0]["pinned_endpoint_key"].clone()
    };
    assert_eq!(pinned(&session), Value::Null);

    assert_eq!(
        session.ok(&["ingress", "--no-color", "pin", TOKYO, "9002"]),
        json!({"ok": true, "node_id": TOKYO, "pinned_endpoint_key": "9002"})
    );
    assert_eq!(pinned(&session), "9002");
    assert_eq!(session.settings()["ingress_pins"], json!({TOKYO: "9002"}));

    // An ingress the node does not have: refused, and the pin stays.
    let before = std::fs::read(session.paths().settings).unwrap();
    let (code, refused) = session.run(&["ingress", "pin", TOKYO, "9003"]);
    assert_eq!(
        (code, refused["code"].as_str()),
        (2, Some("INGRESS_NOT_FOUND")),
        "{refused}"
    );
    assert_eq!(pinned(&session), "9002");
    assert_eq!(std::fs::read(session.paths().settings).unwrap(), before);

    assert_eq!(
        session.ok(&["ingress", "--no-color", "auto", TOKYO]),
        json!({"ok": true, "node_id": TOKYO, "pinned_endpoint_key": null})
    );
    assert_eq!(pinned(&session), Value::Null);
    assert!(session.settings().get("ingress_pins").is_none());
}

fn profile_with_pins(first_key_len: usize) -> (Value, ppvpn_cli::settings::Settings) {
    let mut profile = fixture();
    let mut settings = ppvpn_cli::settings::Settings::default();
    // Keep the two original nodes free for edits. Pin 250 additional nodes
    // with valid 128-byte IDs and keys, shortening one key to leave the requested space.
    for i in 0..250 {
        let mut node = profile["nodes"][1].clone();
        let id = format!("n{i:0127}");
        let key = if i == 0 {
            "k".repeat(first_key_len)
        } else {
            format!("k{i:0127}")
        };
        node["id"] = json!(id);
        node["ingresses"][0]["endpoint_key"] = json!(key);
        profile["nodes"].as_array_mut().unwrap().push(node);
        settings.ingress_pins.insert(id, key);
    }
    (profile, settings)
}

#[test]
fn a_removed_node_near_the_settings_limit_still_allows_startup() {
    let session = Session::new();
    let (profile, mut settings) = profile_with_pins(95);
    settings.selected_node_id = Some("gone".into());
    session.write_profile(&profile);
    let path = session.paths().settings;
    settings.save(&path).unwrap();
    assert!(std::fs::metadata(&path).unwrap().len() > 65_500);
    for _ in 0..2 {
        let started = session.ok(&["start"]);
        assert_eq!(started["selected_node_id"], TOKYO);
        assert_eq!(started["state"], "running");
    }
    let saved = ppvpn_cli::settings::Settings::load(&path).unwrap();
    assert_eq!(saved.selected_node_id, None);
    assert_eq!(saved.ingress_pins, settings.ingress_pins);
}

#[test]
fn oversized_choices_leave_the_live_instance_and_saved_settings_unchanged() {
    let session = Session::new();
    let (profile, settings) = profile_with_pins(123);
    session.write_profile(&profile);
    let path = session.paths().settings;
    settings.save(&path).unwrap();
    let saved = std::fs::read(&path).unwrap();
    assert_eq!(saved.len(), 64 * 1024);
    session.ok(&["start"]);

    let edits = [
        &["mode", "global"][..],
        &["use", SAN_JOSE],
        &["ingress", "pin", TOKYO, "9002"],
    ];
    for args in edits {
        let (code, error) = session.run(args);
        assert_eq!(code, 8, "{args:?}: {error}");
        assert_eq!(error["code"], "SETTINGS_UNAVAILABLE");
        assert_eq!(std::fs::read(&path).unwrap(), saved);
    }
    let status = session.ok(&["status"]);
    assert_eq!(status["routing_mode"], "rules");
    assert_eq!(status["selected_node_id"], TOKYO);
    assert_eq!(status["nodes"][0]["node_id"], TOKYO);
    assert!(status["nodes"][0]["pinned_endpoint_key"].is_null());

    // An edit that frees space still works at the limit. The three choices
    // now fit and survive a fresh apply from disk.
    let first = settings.ingress_pins.keys().next().unwrap();
    session.ok(&["ingress", "auto", first]);
    for args in edits {
        session.ok(args);
    }
    let status = session.ok(&["start"]);
    assert_eq!(status["routing_mode"], "global");
    assert_eq!(status["selected_node_id"], SAN_JOSE);
    assert_eq!(status["nodes"][0]["pinned_endpoint_key"], "9002");
}

#[test]
fn a_mode_change_reapplies_what_is_live() {
    let session = Session::new();
    session.write_profile(&fixture());
    session.ok(&["start"]);
    session.ok(&["use", SAN_JOSE]);
    session.ok(&["ingress", "pin", TOKYO, "9002"]);
    // The daemon holds the profile: the mode change must not need the file.
    std::fs::remove_file(session.profile_file()).unwrap();

    assert_eq!(
        session.ok(&["mode", "global"]),
        json!({"ok": true, "routing_mode": "global", "applied": true})
    );
    let status = session.ok(&["status"]);
    assert_eq!(status["state"], "running", "{status}");
    assert_eq!(status["routing_mode"], "global", "{status}");
    // The selection and the pin made after the first apply are kept.
    assert_eq!(status["selected_node_id"], SAN_JOSE, "{status}");
    let tokyo = status["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["node_id"] == TOKYO)
        .unwrap_or_else(|| panic!("{status}"));
    assert_eq!(tokyo["pinned_endpoint_key"], "9002", "{status}");
    assert_eq!(
        session.settings(),
        json!({
            "routing_mode": "global",
            "selected_node_id": SAN_JOSE,
            "ingress_pins": {TOKYO: "9002"},
        })
    );

    assert_eq!(session.ok(&["mode", "rules"])["applied"], true);
    assert_eq!(session.ok(&["status"])["routing_mode"], "rules");
}

#[test]
fn a_mode_change_on_an_expired_profile_fetches_a_new_one() {
    let session = Session::new();
    let mut short_lived = fixture();
    short_lived["generated_at"] = json!(rfc3339(now() - 60));
    let expires = now() + 4;
    short_lived["expires_at"] = json!(rfc3339(expires));
    session.write_profile(&short_lived);
    let started = session.ok(&["start"]);
    assert_eq!(started["revision"], short_lived["revision"], "{started}");
    session.ok(&["ingress", "pin", TOKYO, "9002"]);

    // The renewed profile no longer offers the pinned ingress.
    let mut renewed = fixture();
    renewed["revision"] = json!("2026-09-29T00:00:00Z#2");
    renewed["nodes"][0]["ingresses"]
        .as_array_mut()
        .unwrap()
        .truncate(1);
    session.write_profile(&renewed);
    while now() <= expires {
        std::thread::sleep(Duration::from_millis(200));
    }

    assert_eq!(
        session.ok(&["mode", "global"]),
        json!({"ok": true, "routing_mode": "global", "applied": true})
    );
    let status = session.ok(&["status"]);
    assert_eq!(status["revision"], renewed["revision"], "{status}");
    assert_eq!(status["routing_mode"], "global", "{status}");
    assert_eq!(session.settings()["routing_mode"], "global");
    assert!(session.settings().get("ingress_pins").is_none());
}

#[test]
fn proxy_credentials_come_from_core() {
    let session = Session::new();
    let refused = |args: &[&str]| {
        let (code, value) = session.run(args);
        (code, value["code"].as_str().map(str::to_string))
    };

    // The routed credential does not depend on a profile; a node's does.
    let routed = session.ok(&["proxy", "credential"]);
    assert_eq!(routed["kind"], "routed");
    assert_eq!(routed["node_id"], "");
    for field in ["username", "password", "listen"] {
        assert!(
            routed[field].as_str().is_some_and(|v| !v.is_empty()),
            "{field} is missing"
        );
    }
    // Both URLs carry the same credential and address.
    let http = routed["http_url"].as_str().unwrap();
    let socks = routed["socks5_url"].as_str().unwrap();
    let address = format!(
        "@{}:{}",
        routed["listen"].as_str().unwrap(),
        routed["port"].as_u64().unwrap()
    );
    assert!(http.starts_with("http://") && http.ends_with(&address));
    assert!(socks.starts_with("socks5h://") && socks.ends_with(&address));
    assert!(http["http://".len()..] == socks["socks5h://".len()..]);
    assert_eq!(
        refused(&["proxy", "credential", TOKYO]),
        (2, Some("NODE_NOT_FOUND".to_string()))
    );

    session.write_profile(&fixture());
    session.ok(&["start"]);

    let node = session.ok(&["proxy", "credential", TOKYO]);
    assert_eq!(node["kind"], "node");
    assert_eq!(node["node_id"], TOKYO);
    assert!(node["username"] != routed["username"]);
    assert!(node["port"] == routed["port"]);
    assert_eq!(
        refused(&["proxy", "credential", "no-such-node"]),
        (2, Some("NODE_NOT_FOUND".to_string()))
    );

    // The endpoint list has no secrets: one entry per node, then routed.
    let listed = session.ok(&["proxy"]);
    let endpoints = listed["endpoints"].as_array().unwrap();
    let who: Vec<(&str, &str)> = endpoints
        .iter()
        .map(|e| (e["kind"].as_str().unwrap(), e["node_id"].as_str().unwrap()))
        .collect();
    assert_eq!(who, [("node", TOKYO), ("node", SAN_JOSE), ("routed", "")]);
    assert!(endpoints
        .iter()
        .all(|e| e.get("password").is_none() && e.get("username").is_none()));

    // The credential is the instance's: asking again gives the same one.
    let again = session.ok(&["proxy", "credential"]);
    assert!(again["username"] == routed["username"] && again["password"] == routed["password"]);
}

#[test]
fn probes_keep_core_s_preconditions_and_a_failed_probe_is_a_result() {
    let session = Session::new();
    let refused = |args: &[&str]| {
        let (code, value) = session.run(args);
        (code, value["code"].as_str().map(str::to_string))
    };
    let availability = |node: &'static str| {
        [
            "probe",
            node,
            "--type",
            "availability",
            "--target",
            "http://probe.example/",
            "--timeout",
            "2s",
        ]
    };

    let not_applied = (5, Some("PROFILE_NOT_APPLIED".to_string()));
    assert_eq!(refused(&["probe", "--all"]), not_applied);
    assert_eq!(refused(&availability(TOKYO)), not_applied);

    session.write_profile(&fixture());
    session.ok(&["start"]);

    // Unknown nodes are refused before anything is dialled.
    let not_found = (2, Some("NODE_NOT_FOUND".to_string()));
    assert_eq!(refused(&["probe", "no-such-node"]), not_found);
    assert_eq!(refused(&availability("no-such-node")), not_found);

    // The in-memory runtime's connection ends at once: the probe ran and
    // failed, which is a result, not a command error.
    let probed = session.ok(&availability(TOKYO));
    assert_eq!(probed["type"], "availability", "{probed}");
    assert_eq!(probed["result"]["node_id"], TOKYO, "{probed}");
    assert_eq!(probed["result"]["success"], false, "{probed}");
    assert!(
        probed["result"]["error_code"]
            .as_str()
            .is_some_and(|code| !code.is_empty()),
        "{probed}"
    );
}

/// Milliseconds since the epoch of an RFC 3339 UTC time
/// (`YYYY-MM-DDTHH:MM:SS[.fraction]Z`).
fn unix_millis(rfc3339: &str) -> i64 {
    let num = |range: std::ops::Range<usize>| rfc3339[range].parse::<i64>().unwrap();
    let (year, month, day) = (num(0..4), num(5..7), num(8..10));
    // Days since 1970-01-01 from a civil date (Howard Hinnant's algorithm).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let seconds = days * 86_400 + num(11..13) * 3_600 + num(14..16) * 60 + num(17..19);
    let fraction = rfc3339[19..].trim_start_matches('.').trim_end_matches('Z');
    let millis = format!("{fraction:0<3}")[..3].parse::<i64>().unwrap();
    seconds * 1_000 + millis
}

#[test]
fn unix_millis_reads_rfc3339() {
    assert_eq!(unix_millis("1970-01-01T00:00:00Z"), 0);
    assert_eq!(unix_millis("2000-02-29T00:00:00.5Z"), 951_782_400_500);
    assert_eq!(unix_millis("2026-10-06T04:36:44.942912422Z") % 1_000, 942);
    assert_eq!(unix_millis(&rfc3339(4_102_444_799)), 4_102_444_799_000);
}

#[test]
fn traffic_answers_with_a_reading_taken_after_the_question() {
    let session = Session::new();
    session.write_profile(&fixture());
    session.ok(&["start"]);

    // The first question starts core's readings. Each later one, a moment
    // after the last, must not be answered with a reading from before it:
    // a transfer that ended just before would be missing.
    session.ok(&["traffic"]);
    for _ in 0..3 {
        std::thread::sleep(Duration::from_millis(300));
        let asked = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        let traffic = session.ok(&["traffic"]);
        let measured = unix_millis(traffic["measured_at"].as_str().unwrap());
        assert!(measured >= asked, "{traffic} predates {asked} ms");
    }
}

#[test]
fn saved_choices_release_the_lock_before_writing_warnings_and_results() {
    // A slow pipe can block Write indefinitely. Check inside the writer
    // instead of racing a second process against a timeout.
    struct Output(PathBuf, Vec<u8>);
    impl std::io::Write for Output {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            let lock = std::fs::File::options()
                .read(true)
                .write(true)
                .open(&self.0)?;
            lock.try_lock()
                .expect("settings lock still held during output");
            self.1.write(bytes)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let session = Session::new();
    session.write_profile(&fixture());
    // Start will warn about both the obsolete pin and the missing node.
    let mut settings = ppvpn_cli::settings::Settings {
        selected_node_id: Some("removed-node".into()),
        ..Default::default()
    };
    settings.ingress_pins.insert(TOKYO.into(), "absent".into());
    settings.save(&session.paths().settings).unwrap();
    for args in [
        &["start"][..],
        &["mode", "global"],
        &["use", SAN_JOSE],
        &["ingress", "pin", TOKYO, "9002"],
        &["ingress", "auto", TOKYO],
    ] {
        let output = || Output(session.paths().config_dir.join("settings.lock"), Vec::new());
        let mut out = output();
        let mut warnings = output();
        let argv: Vec<_> = ["ppvpn", "--json"]
            .iter()
            .chain(args)
            .map(|s| (*s).into())
            .collect();
        let code = ppvpn_cli::run_with(
            &argv,
            &session.env(),
            &session.hooks,
            &mut out,
            &mut warnings,
        );
        assert_eq!(code, 0, "{args:?}");
        assert_eq!(serde_json::from_slice::<Value>(&out.1).unwrap()["ok"], true);
        if args == ["start"] {
            let text = String::from_utf8(warnings.1).unwrap();
            let mut lines = text.lines();
            assert!(lines.next().unwrap().contains("ingress absent"));
            assert!(lines.next().unwrap().contains("selected node"));
            assert_eq!(session.settings()["selected_node_id"], TOKYO);
            assert!(session.settings().get("ingress_pins").is_none());
        }
    }
}

#[test]
fn concurrent_choices_survive_the_next_start() {
    let session = Session::new();
    session.write_profile(&fixture());
    session.ok(&["start"]);
    let choices: &[&[&str]] = &[
        &["use", SAN_JOSE],
        &["ingress", "pin", TOKYO, "9002"],
        &["ingress", "pin", SAN_JOSE, "9003"],
    ];
    let barrier = std::sync::Barrier::new(choices.len());
    std::thread::scope(|scope| {
        for &args in choices {
            let barrier = &barrier;
            let home = session.home.path();
            scope.spawn(move || {
                barrier.wait();
                let output = std::process::Command::new(env!("CARGO_BIN_EXE_ppvpn"))
                    .arg("--json")
                    .args(args)
                    .env_clear()
                    .env("HOME", home)
                    .env("XDG_STATE_HOME", home.join("state"))
                    .env("XDG_CONFIG_HOME", home.join("config"))
                    .env("TOKIO_WORKER_THREADS", "2")
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "{args:?}: {}",
                    String::from_utf8_lossy(&output.stdout)
                );
            });
        }
    });
    assert_eq!(session.settings()["selected_node_id"], SAN_JOSE);
    assert_eq!(
        session.settings()["ingress_pins"],
        json!({TOKYO: "9002", SAN_JOSE: "9003"})
    );
    let started = session.ok(&["start"]);
    assert_eq!(started["selected_node_id"], SAN_JOSE);
    for (id, pin) in [(TOKYO, "9002"), (SAN_JOSE, "9003")] {
        let state = session.ok(&["ingress", id]);
        assert_eq!(state["nodes"][0]["pinned_endpoint_key"], pin);
    }
}

#[test]
fn unavailable_temporary_storage_leaves_live_and_saved_choices_unchanged() {
    let session = Session::new();
    session.write_profile(&fixture());
    session.ok(&["start"]);
    session.ok(&["mode", "rules"]);
    let paths = session.paths();
    let before = session.settings();
    // Simulate a directory that cannot accept another temporary file.
    for attempt in 0..16 {
        let name = format!(".tmp-{}-{attempt}", std::process::id());
        std::fs::write(paths.config_dir.join(name), b"busy").unwrap();
    }
    for args in [
        &["mode", "global"][..],
        &["use", SAN_JOSE],
        &["ingress", "pin", TOKYO, "9002"],
    ] {
        let (code, error) = session.run(args);
        assert_eq!(code, 8);
        assert_eq!(error["code"], "SETTINGS_UNAVAILABLE");
        assert_eq!(session.settings(), before);
    }
    let status = session.ok(&["status"]);
    assert_eq!(status["routing_mode"], "rules");
    assert_eq!(status["selected_node_id"], TOKYO);
    assert!(status["nodes"][0]["pinned_endpoint_key"].is_null());
}

#[test]
fn expired_mode_change_reserves_room_for_the_new_mode_when_selection_resets() {
    check_expired_reset("rules", "global", None);
}

#[test]
fn expired_mode_change_preserves_a_default_that_fits_with_the_new_mode() {
    check_expired_reset("global", "rules", Some(TOKYO));
}

fn check_expired_reset(previous: &str, requested: &str, expected: Option<&str>) {
    let session = Session::new();
    // Compact JSON is exactly 64 KiB with the default ID and "rules".
    // The same replacement would exceed the limit by one byte with requested.
    let (profile, mut settings) = profile_with_pins(61);
    settings.selected_node_id = Some(TOKYO.to_owned());
    assert_eq!(serde_json::to_vec(&settings).unwrap().len(), 64 * 1024);
    settings.routing_mode = ppvpn_cli::settings::RoutingMode::parse(previous).unwrap();
    settings.selected_node_id = Some("old".into());
    let mut initial = profile.clone();
    let mut retired = initial["nodes"][1].clone();
    retired["id"] = json!("old");
    retired["ingresses"][0]["endpoint_key"] = json!("old-key");
    initial["nodes"].as_array_mut().unwrap().push(retired);
    initial["generated_at"] = json!(rfc3339(now() - 60));
    let expires = now() + 4;
    initial["expires_at"] = json!(rfc3339(expires));
    session.write_profile(&initial);
    let path = session.paths().settings;
    settings.save(&path).unwrap();
    assert_eq!(session.ok(&["start"])["selected_node_id"], "old");

    let mut renewed = profile;
    renewed["revision"] = json!("2026-09-29T00:00:00Z#2");
    session.write_profile(&renewed);
    while now() <= expires {
        std::thread::sleep(Duration::from_millis(200));
    }
    let (code, report) = session.run(&["mode", requested]);
    let status = session.ok(&["status"]);
    let saved = ppvpn_cli::settings::Settings::load(&path).unwrap();
    assert_eq!(
        code,
        0,
        "{report}, live {}, saved {}",
        status["routing_mode"],
        saved.routing_mode.as_str()
    );
    assert_eq!(report["applied"], true);
    assert_eq!(status["routing_mode"], requested);
    assert_eq!(status["selected_node_id"], TOKYO);
    assert_eq!(saved.routing_mode.as_str(), requested);
    assert_eq!(saved.selected_node_id.as_deref(), expected);
    assert_eq!(saved.ingress_pins, settings.ingress_pins);
    let restarted = session.ok(&["start"]);
    assert_eq!(restarted["routing_mode"], requested);
    assert_eq!(restarted["selected_node_id"], TOKYO);
}
