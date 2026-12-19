//! Golden tests for the command-line contract: text and `--json` output,
//! where each goes, and exit codes. Every invocation runs with its own
//! temporary home, so tests run in parallel and never touch the real one.

use ppvpn_cli::buildinfo;
use ppvpn_cli::env::{Env, Os};
use serde_json::Value;

struct Outcome {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Outcome {
    fn json(&self) -> Value {
        assert_eq!(
            self.stdout.lines().count(),
            1,
            "--json must print exactly one line: {:?}",
            self.stdout
        );
        serde_json::from_str(&self.stdout).expect("stdout is one JSON value")
    }
}

struct Home {
    dir: tempfile::TempDir,
}

impl Home {
    fn new() -> Home {
        Home {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn env(&self) -> Env {
        let home = self.dir.path().to_str().unwrap();
        let config = format!("{home}/config");
        let state = format!("{home}/state");
        Env::with_vars(
            Os::current(),
            &[
                ("HOME", home),
                ("XDG_CONFIG_HOME", &config),
                ("XDG_STATE_HOME", &state),
                // A test build has no backend compiled in (#517).
                ("PPVPN_API_BASE", "https://api.example.test"),
            ],
        )
    }

    fn run(&self, args: &[&str]) -> Outcome {
        let argv: Vec<std::ffi::OsString> = std::iter::once("ppvpn")
            .chain(args.iter().copied())
            .map(Into::into)
            .collect();
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let code = ppvpn_cli::run(&argv, &self.env(), &mut stdout, &mut stderr);
        Outcome {
            code,
            stdout: String::from_utf8(stdout).unwrap(),
            stderr: String::from_utf8(stderr).unwrap(),
        }
    }
}

fn run(args: &[&str]) -> Outcome {
    Home::new().run(args)
}

#[test]
fn the_binary_only_requires_unicode_for_environment_values_it_uses() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::process::Command;

    let home = tempfile::tempdir().unwrap();
    let binary = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ppvpn"));
        command.env_clear().env("HOME", home.path()).arg("--json");
        command
    };
    let invalid = OsStr::from_bytes(b"demo-\xff");
    for (name, value) in [
        (OsStr::new("LABEL"), invalid),
        (invalid, OsStr::new("value")),
    ] {
        let out = binary().env(name, value).arg("version").output().unwrap();
        assert!(out.status.success(), "{out:?}");
        assert!(out.stderr.is_empty());
        let json: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(json["cli_version"], buildinfo::version());
    }

    // A path that is actually needed must not silently select a fallback.
    let out = binary().env("HOME", invalid).arg("mode").output().unwrap();
    assert_eq!(out.status.code(), Some(8), "{out:?}");
    assert!(out.stderr.is_empty());
    let json: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["ok"], false);
    assert_eq!(json["code"], "ENVIRONMENT_INVALID");
    assert!(json["message"].as_str().unwrap().contains("HOME"));
    assert!(!json["message"].as_str().unwrap().contains("demo"));
}

#[test]
fn version_text_and_json() {
    let out = run(&["version"]);
    assert_eq!(
        (out.code, out.stdout.as_str(), out.stderr.as_str()),
        (0, format!("ppvpn {}\n", buildinfo::version()).as_str(), "")
    );
    let out = run(&["--json", "version"]);
    assert_eq!(out.code, 0);
    assert_eq!(
        out.json(),
        serde_json::json!({"ok": true, "cli_version": buildinfo::version()})
    );
    // The global flag may follow the subcommand too.
    assert_eq!(run(&["version", "--json"]).json()["ok"], true);
}

#[test]
fn errors_go_to_stderr_in_text_mode_and_stdout_in_json_mode() {
    let out = run(&["--bogus"]);
    assert_eq!(out.code, 2);
    assert!(out.stdout.is_empty(), "{:?}", out.stdout);
    assert!(out.stderr.starts_with("Error: "), "{:?}", out.stderr);

    let out = run(&["--json", "mode", "direct"]);
    assert_eq!(out.code, 2);
    assert!(out.stderr.is_empty(), "{:?}", out.stderr);
    assert_eq!(
        out.json(),
        serde_json::json!({"ok": false, "code": "INVALID_ARGUMENT", "message": "mode must be rules or global", "retryable": false})
    );
}

#[test]
fn unknown_commands_and_missing_subcommands_are_argument_errors() {
    for args in [&["frobnicate"][..], &[], &["--json", "frobnicate"]] {
        let out = run(args);
        assert_eq!(out.code, 2, "{args:?}");
        if args.first() == Some(&"--json") {
            assert_eq!(out.json()["code"], "INVALID_ARGUMENT");
        }
    }
}

#[test]
fn help_exits_zero_on_stdout() {
    let out = run(&["--help"]);
    assert_eq!(out.code, 0);
    assert!(
        out.stdout.contains("PeakPass VPN terminal client"),
        "{}",
        out.stdout
    );
}

#[test]
fn json_help_preserves_the_requested_command_and_output_contract() {
    // A literal argument after the end-of-options marker is not a flag.
    assert_eq!(
        run(&["--help", "--", "--json"]).stdout,
        run(&["--help"]).stdout
    );
    for (args, plain) in [
        (&["--json", "--help"][..], &["--help"][..]),
        (&["mode", "--json", "-h"], &["mode", "-h"]),
        (
            &["--json", "team", "use", "--help"],
            &["team", "use", "--help"],
        ),
        (&["team", "use", "-h", "--json"], &["team", "use", "-h"]),
    ] {
        let text = run(plain);
        assert_eq!(text.code, 0);
        assert!(text.stdout.contains("Usage:"));
        let response = run(args);
        assert_eq!(response.code, 0, "{args:?}");
        assert!(response.stderr.is_empty());
        assert_eq!(
            response.json(),
            serde_json::json!({"ok": true, "help": text.stdout}),
            "{args:?}"
        );
    }
}

#[test]
fn ingress_commands_accept_global_options_after_the_parent() {
    for command in ["pin", "auto"] {
        let help = run(&["ingress", "--json", command, "-h"]);
        assert_eq!(help.code, 0);
        assert_eq!(help.json()["help"], run(&["ingress", command, "-h"]).stdout);
        let missing = run(&["ingress", "--json", command]);
        assert_eq!(missing.code, 2);
        assert_eq!(missing.json()["code"], "INVALID_ARGUMENT");

        // The end-of-options marker still allows a literal node ID.
        let query = run(&["ingress", "--json", "--", command]);
        assert_eq!(query.json()["code"], "CORE_NOT_RUNNING");
    }
    for args in [
        &["ingress", "node", "pin", "other", "9001"][..],
        &["ingress", "--json", "node", "auto", "other"],
    ] {
        assert_eq!(run(args).code, 2, "{args:?}");
    }
}

#[test]
fn arguments_are_checked_before_anything_else() {
    let cases: &[&[&str]] = &[
        &["use"],
        &["use", "a", "b"],
        &["use", " "],
        &["proxy", "credential", "a", "b"],
        &["proxy", "credential", " "],
        &["probe"],
        &["--json", "probe", ""],
        &["--json", "probe", "  ", "--type", "availability"],
        &["probe", "a", "b"],
        &["probe", "node", "--all"],
        &["probe", "--all", "--type", "availability"],
        &["probe", "node", "--type", "ping"],
        &["probe", "--all", "--timeout", "3m"],
        &["probe", "--all", "--timeout", "0s"],
        &["probe", "--all", "--timeout", "0.5ms"],
        &["probe", "--all", "--timeout", "soon"],
        &[
            "--json",
            "probe",
            "--all",
            "--timeout",
            "10000000000000000000s10000000000000000000s",
        ],
        &["probe", "--all", "--concurrency", "0"],
        &["probe", "--all", "--concurrency", "33"],
        &["mode", "rules", "global"],
        &["ingress", "a", "b"],
        &["ingress", "pin", "node"],
        &["ingress", "pin", " ", "9001"],
        &["ingress", "auto"],
        &["team", "use"],
        &["team", "use", " "],
        &["team", "use", "a", "b"],
        &["team", "a"],
        &["completion"],
        &["completion", "powershell"],
        &["--json", "completion", "bash"],
        &["status", "extra"],
        &["start", "--background"],
    ];
    for args in cases {
        let out = run(args);
        assert_eq!(out.code, 2, "{args:?}: {} {}", out.stdout, out.stderr);
        if args.first() == Some(&"--json") {
            assert_eq!(out.json()["code"], "INVALID_ARGUMENT", "{args:?}");
            assert!(out.stderr.is_empty(), "{args:?}: {}", out.stderr);
        } else {
            assert!(
                out.stdout.is_empty(),
                "{args:?} wrote to stdout: {:?}",
                out.stdout
            );
        }
    }
}

#[test]
fn completion_scripts_for_each_shell() {
    for shell in ["bash", "zsh", "fish"] {
        let out = run(&["completion", shell]);
        assert_eq!(out.code, 0, "{shell}: {}", out.stderr);
        assert!(!out.stdout.contains("daemon"), "{shell}: hidden command");
        assert!(out.stdout.contains("start"), "{shell}: public command");
        assert!(out.stdout.contains("pin"), "{shell}: nested command");
        assert!(out.stdout.contains("json"), "{shell}: global flag");
        assert!(out.stdout.contains("ppvpn"), "{shell}");
        assert!(
            out.stdout.contains("ingress"),
            "{shell}: subcommands complete"
        );
    }
}

#[test]
fn commands_report_a_closed_output_stream() {
    struct ClosedPipe(usize);
    impl std::io::Write for ClosedPipe {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            self.0 += 1;
            Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "output closed",
            ))
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    for args in [
        &["ppvpn", "version"][..],
        &["ppvpn", "--json", "version"],
        &["ppvpn", "completion", "bash"],
        &["ppvpn", "completion", "zsh"],
        &["ppvpn", "completion", "fish"],
        &["ppvpn", "--help"],
        &["ppvpn", "team", "use", "-h"],
        &["ppvpn", "--json", "-h"],
        &["ppvpn", "team", "use", "--help", "--json"],
    ] {
        let argv: Vec<std::ffi::OsString> = args.iter().map(Into::into).collect();
        let mut pipe = ClosedPipe(0);
        let mut stderr = Vec::new();
        let code = ppvpn_cli::run(&argv, &Home::new().env(), &mut pipe, &mut stderr);
        assert_eq!(code, 1, "{args:?}");
        // Do not try to append a JSON error to a failed JSON write.
        assert_eq!(pipe.0, 1, "{args:?}");
        if args.contains(&"--json") {
            assert!(stderr.is_empty(), "{args:?}");
        } else {
            assert_eq!(stderr, b"Error: output closed\n", "{args:?}");
        }
    }
}

#[test]
fn a_partial_json_result_is_not_followed_by_a_second_document() {
    #[derive(Default)]
    struct ShortWrite {
        bytes: Vec<u8>,
        failed: bool,
    }
    impl std::io::Write for ShortWrite {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if buf.is_empty() {
                return Ok(0);
            }
            if self.bytes.is_empty() {
                self.bytes.push(buf[0]);
                return Ok(1);
            }
            if !self.failed {
                self.failed = true;
                return Err(std::io::ErrorKind::WouldBlock.into());
            }
            self.bytes.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    for command in ["version", "mode", "--help"] {
        let argv = ["ppvpn", "--json", command].map(std::ffi::OsString::from);
        let mut stdout = ShortWrite::default();
        let mut stderr = Vec::new();
        let code = ppvpn_cli::run(&argv, &Home::new().env(), &mut stdout, &mut stderr);
        assert_eq!(code, 1, "{command}");
        assert!(stderr.is_empty(), "{command}");
        assert_eq!(String::from_utf8(stdout.bytes).unwrap(), "{", "{command}");
    }
}

#[test]
fn mode_defaults_to_rules_and_persists() {
    let home = Home::new();
    let out = home.run(&["mode"]);
    assert_eq!(
        (out.code, out.stdout.as_str()),
        (0, "Routing mode: rules\n")
    );
    assert_eq!(
        home.run(&["--json", "mode"]).json(),
        serde_json::json!({"ok": true, "routing_mode": "rules"})
    );

    let out = home.run(&["--json", "mode", "global"]);
    assert_eq!(
        out.json(),
        serde_json::json!({"ok": true, "routing_mode": "global", "applied": false})
    );
    assert_eq!(home.run(&["mode"]).stdout, "Routing mode: global\n");

    let settings = ppvpn_cli::paths::Paths::resolve(&home.env())
        .unwrap()
        .settings;
    assert!(settings.starts_with(home.dir.path()));
    let text = std::fs::read_to_string(&settings).unwrap();
    assert!(text.contains("\"global\""), "{text}");
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(&settings).unwrap().permissions().mode() & 0o777,
        0o600
    );

    assert_eq!(home.run(&["mode", "rules"]).stdout, "Routing mode: rules\n");
}

#[test]
fn an_unknown_mode_does_not_block_reading_or_editing_otherwise_valid_settings() {
    let home = Home::new();
    let path = ppvpn_cli::paths::Paths::resolve(&home.env())
        .unwrap()
        .settings;
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();

    for mode in [
        "false",
        "9",
        "[]",
        r#"{"future":1}"#,
        "null",
        r#""unknown""#,
    ] {
        let input = format!(
            r#"{{"routing_mode":{mode},"selected_node_id":"a","ingress_pins":{{"a":"b"}}}}"#
        );
        std::fs::write(&path, &input).unwrap();
        let read = home.run(&["--json", "mode"]);
        assert_eq!(read.code, 0, "{mode}: {}", read.stdout);
        assert_eq!(read.json()["routing_mode"], "rules");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), input);
        let edit = home.run(&["--json", "mode", "global"]);
        assert_eq!(edit.code, 0, "{mode}: {}", edit.stdout);
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["routing_mode"], "global");
        assert_eq!(saved["selected_node_id"], "a");
        assert_eq!(saved["ingress_pins"]["a"], "b");
    }

    for invalid in [
        r#"{"routing_mode":}"#,
        r#"{"routing_mode":9,"ingress_pins":[1]}"#,
    ] {
        std::fs::write(&path, invalid).unwrap();
        assert_eq!(home.run(&["mode", "global"]).code, 8);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), invalid);
    }
}

#[test]
fn a_mode_edit_must_not_make_the_next_settings_read_fail() {
    use ppvpn_cli::settings::{RoutingMode, Settings};

    let home = Home::new();
    let path = ppvpn_cli::paths::Paths::resolve(&home.env())
        .unwrap()
        .settings;
    // A rules file at exactly 64 KiB, using ordinary IDs and endpoint keys.
    // "global" needs one more byte.
    let mut settings = Settings::default();
    for n in 0..1169 {
        let id = format!("00000000-0000-4000-8000-{n:012}-101");
        let key = if n < 18 { "10001" } else { "9001" };
        settings.ingress_pins.insert(id, key.into());
    }
    settings.save(&path).unwrap();
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 64 * 1024);
    assert_eq!(Settings::load(&path).unwrap(), settings);
    let changed = home.run(&["--json", "mode", "global"]);
    assert_eq!(changed.code, 0, "{}", changed.stdout);
    let next = home.run(&["--json", "mode"]);
    assert_eq!(next.code, 0, "{}", next.stdout);
    assert_eq!(next.json()["routing_mode"], "global");
    settings.routing_mode = RoutingMode::Global;
    assert_eq!(Settings::load(&path).unwrap(), settings);
}

#[test]
fn doctor_reports_build_and_directories() {
    let home = Home::new();
    let out = home.run(&["--json", "doctor"]);
    assert_eq!(out.code, 0, "{}", out.stderr);
    let value = out.json();
    assert_eq!(value["ok"], true);
    assert_eq!(value["cli_version"], buildinfo::version());
    for field in [
        "platform",
        "build_profile",
        "api_origin",
        "runtime_directory",
        "state_directory",
        "settings_file",
    ] {
        assert!(value[field].is_string(), "{field}: {value}");
    }
    let base = home.dir.path().to_str().unwrap();
    for field in ["runtime_directory", "state_directory", "settings_file"] {
        assert!(
            value[field].as_str().unwrap().starts_with(base),
            "{field} outside the test home: {value}"
        );
    }
    let out = home.run(&["doctor"]);
    assert!(out.stdout.starts_with("Platform: "), "{}", out.stdout);
    // The network check only with --network (#521).
    assert!(value.get("reachability").is_none(), "{value}");
}

#[test]
fn commands_for_the_running_instance_need_the_daemon() {
    for args in [
        &["nodes"][..],
        &["use", "hk-1"],
        &["probe", "--all"],
        &["probe", "hk-1", "--type", "availability"],
        &["traffic"],
        &["connections"],
        &["proxy"],
        &["proxy", "credential"],
        &["proxy", "credential", "hk-1"],
        &["ingress"],
        &["ingress", "hk-1"],
        &["ingress", "pin", "hk-1", "9002"],
        &["ingress", "auto", "hk-1"],
    ] {
        let out = run(&[&["--json"][..], args].concat());
        assert_eq!(out.code, 5, "{args:?}");
        assert_eq!(out.json()["code"], "CORE_NOT_RUNNING", "{args:?}");
        assert_eq!(out.json()["retryable"], true, "{args:?}");
    }
    let out = run(&["nodes"]);
    assert_eq!(out.code, 5);
    assert!(out.stdout.is_empty(), "{:?}", out.stdout);
    assert_eq!(
        out.stderr,
        "Error: the local proxy is not running; run ppvpn start\n"
    );
}
