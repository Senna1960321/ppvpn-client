//! Command implementations: the account, the daemon's lifecycle and the
//! local ones. Commands that read from or change the running instance are
//! in [`crate::queries`].

use clap::CommandFactory;
use serde_json::{json, Value};

use crate::account;
use crate::buildinfo::{self, BuildConfig, Profile};
use crate::cli::{Cli, Command, IngressCommand, ProxyCommand, TeamCommand};
use crate::client::{self, Client};
use crate::control::Call;
use crate::daemon::Daemon;
use crate::env::{Env, Os};
use crate::error::{CliError, Exit, Result};
use crate::output::Printer;
use crate::paths::Paths;
use crate::queries;
use crate::settings::{RoutingMode, Settings, SettingsLock};
use crate::Hooks;

fn build_config(env: &Env, hooks: &Hooks) -> Result<BuildConfig> {
    match &hooks.build {
        Some(config) => Ok(config.clone()),
        None => buildinfo::resolve(env),
    }
}

fn auth(config: &BuildConfig, env: &Env, hooks: &Hooks) -> ppvpn_account::auth::Auth {
    account::auth(config, env, store(hooks))
}

fn store(hooks: &Hooks) -> std::sync::Arc<dyn ppvpn_account::auth::CredentialStore> {
    hooks
        .store
        .clone()
        .unwrap_or_else(crate::keystore::platform_store)
}

/// Why the secret store cannot be used, as the CLI reports it (exit 8).
fn store_error(failure: ppvpn_account::auth::StoreFailure) -> CliError {
    let code = if failure.locked {
        "CREDENTIAL_STORE_LOCKED"
    } else {
        "CREDENTIAL_STORE_UNAVAILABLE"
    };
    CliError::environment(code, failure.message)
}

/// The saved credential, or why the secret store cannot be read.
fn load_saved(store: &dyn ppvpn_account::auth::CredentialStore) -> Result<Option<Vec<u8>>> {
    store.load().map_err(store_error)
}

/// Whether the platform secret store takes a write, tried on an item of its
/// own (never the login's): a store can answer reads and still refuse
/// writes, as the macOS login Keychain does in an SSH session ("User
/// interaction is not allowed"). Not for an injected store.
fn check_writable(hooks: &Hooks) -> Result<()> {
    if hooks.store.is_some() {
        return Ok(());
    }
    let probe = crate::keystore::store_for(crate::keystore::PROBE_SERVICE);
    probe.save(b"probe".to_vec()).map_err(store_error)?;
    probe.delete().map_err(store_error)
}

pub fn run(cli: &Cli, env: &Env, hooks: &Hooks, out: &mut Printer) -> Result<()> {
    cli.command.validate(cli.json)?;
    let io = |err: std::io::Error| CliError::new(Exit::Other, "OUTPUT_FAILED", err.to_string());
    match &cli.command {
        Command::Version => {
            let version = buildinfo::version();
            out.success(
                &json!({"ok": true, "cli_version": version}),
                &format!("ppvpn {version}"),
            )
            .map_err(io)
        }
        Command::Completion { shell } => completion(shell, out).map_err(io),
        Command::Mode { mode } => mode_command(mode.as_deref(), env, hooks, out),
        Command::Doctor { network } => doctor(env, hooks, *network, out),
        Command::Login { no_browser } => login(env, hooks, out, *no_browser),
        Command::Account => account_command(env, hooks, out),
        Command::Logout => logout(env, hooks, out),
        Command::Team { command } => team_command(command.as_ref(), env, hooks, out),
        Command::Start { foreground } => start(env, hooks, out, *foreground, false),
        Command::Restart { foreground } => start(env, hooks, out, *foreground, true),
        Command::Stop => stop(env, out),
        Command::Status => status(env, out),
        Command::Daemon => daemon(env),
        Command::Nodes => queries::nodes(env, out),
        Command::Use { node_id } => queries::use_node(env, out, node_id),
        Command::Probe {
            node_id, target, ..
        } => {
            let (probe, timeout, concurrency) = cli.command.probe_settings()?;
            queries::probe(
                env,
                out,
                probe,
                node_id.as_deref(),
                target,
                timeout,
                concurrency,
            )
        }
        Command::Traffic => queries::traffic(env, out),
        Command::Connections => queries::connections(env, out),
        Command::Proxy { command: None } => queries::proxy(env, out),
        Command::Proxy {
            command: Some(ProxyCommand::Credential { node_id }),
        } => queries::proxy_credential(env, out, node_id.as_deref()),
        Command::Ingress {
            command:
                Some(IngressCommand::Pin {
                    node_id,
                    endpoint_key,
                }),
            ..
        } => queries::pin(env, out, node_id, Some(endpoint_key)),
        Command::Ingress {
            command: Some(IngressCommand::Auto { node_id }),
            ..
        } => queries::pin(env, out, node_id, None),
        Command::Ingress {
            node_id,
            command: None,
        } => queries::ingress(env, out, node_id.as_deref()),
    }
}

fn completion(shell: &str, out: &mut Printer) -> std::io::Result<()> {
    let shell = match shell {
        "bash" => clap_complete::Shell::Bash,
        "zsh" => clap_complete::Shell::Zsh,
        _ => clap_complete::Shell::Fish,
    };
    // Shell generators enumerate hidden commands too. Use the public
    // command tree for completion and keep the full parser for execution.
    let cli = Cli::command();
    let mut public = clap::Command::new("ppvpn")
        .disable_help_subcommand(cli.is_disable_help_subcommand_set())
        .args(cli.get_arguments().cloned())
        .subcommands(
            cli.get_subcommands()
                .filter(|cmd| !cmd.is_hide_set())
                .cloned(),
        );
    // The shell generators can panic on a write error. Only the final
    // write goes to the caller's fallible output stream.
    let mut script = Vec::new();
    clap_complete::generate(shell, &mut public, "ppvpn", &mut script);
    out.stdout.write_all(&script)
}

fn mode_command(mode: Option<&str>, env: &Env, hooks: &Hooks, out: &mut Printer) -> Result<()> {
    let paths = Paths::resolve(env)?;
    let io = |err: std::io::Error| CliError::new(Exit::Other, "OUTPUT_FAILED", err.to_string());
    let Some(mode) = mode.and_then(RoutingMode::parse) else {
        let mode = Settings::load(&paths.settings)?.routing_mode.as_str();
        return out
            .success(
                &json!({"ok": true, "routing_mode": mode}),
                &format!("Routing mode: {mode}"),
            )
            .map_err(io);
    };
    let lock = Settings::lock(&paths.config_dir)?;
    let mut settings = Settings::load(&paths.settings)?;
    settings.routing_mode = mode;
    let change = settings.save_after(&paths.settings, || queries::set_routing_mode(&paths, mode));
    let mut warnings = Vec::new();
    let applied = match change {
        // The profile the daemon holds is past its expiry: fetch a new one
        // and apply that with the new mode.
        Err(err) if err.code == "PROFILE_EXPIRED" => {
            let config = build_config(env, hooks)?;
            runtime()?.block_on(async {
                let profile = load_profile(env, hooks, &config).await?;
                let request = apply_request(profile, &settings, &config);
                apply_and_start(
                    &Client::new(&paths)?,
                    request,
                    &paths,
                    &mut warnings,
                    Some(mode),
                )
                .await?;
                Ok(true)
            })
        }
        other => other,
    };
    unlock_and_warn(lock, warnings, out);
    let applied = applied?;
    out.success(
        &json!({"ok": true, "routing_mode": mode.as_str(), "applied": applied}),
        &format!("Routing mode: {}", mode.as_str()),
    )
    .map_err(io)
}

fn doctor(env: &Env, hooks: &Hooks, network: bool, out: &mut Printer) -> Result<()> {
    let config = build_config(env, hooks)?;
    let paths = Paths::resolve(env)?;
    let platform = platform(env.os);
    let mut value: Value = json!({
        "ok": true,
        "platform": platform,
        "cli_version": buildinfo::version(),
        "build_profile": config.profile,
        "api_origin": config.api_base,
        "runtime_directory": paths.runtime_dir,
        "state_directory": paths.state_dir,
        "settings_file": paths.settings,
    });
    let profile = serde_json::to_value(config.profile)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default();
    let mut human = format!(
        "Platform: {platform}\nCLI: {}\nBuild profile: {profile}\nAPI origin: {}\nRuntime: {}\nState: {}\nSettings: {}",
        buildinfo::version(),
        config.api_base,
        paths.runtime_dir.display(),
        paths.state_dir.display(),
        paths.settings.display(),
    );
    // Reaching the API host (#521), only when asked: it queries third-party
    // DoH resolvers.
    if network {
        use ppvpn_account::reachability;
        let targets: Vec<_> = reachability::api_target(&config.api_base)
            .into_iter()
            .collect();
        let report = runtime()?.block_on(reachability::run(
            targets,
            reachability::Mode::Compare,
            false,
        ));
        value["reachability"] = serde_json::to_value(&report).unwrap_or(Value::Null);
        human.push_str("\n\nReachability\n");
        human.push_str(report.text().trim_end());
    }
    out.success(&value, &human)
        .map_err(|err| CliError::new(Exit::Other, "OUTPUT_FAILED", err.to_string()))
}

/// `darwin/arm64` style, as the Go CLI and release archive names use.
fn platform(os: Os) -> String {
    let os = match os {
        Os::Macos => "darwin",
        Os::Linux => "linux",
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => other,
    };
    format!("{os}/{arch}")
}

pub(crate) fn runtime() -> Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| CliError::new(Exit::Other, "RUNTIME_FAILED", e.to_string()))
}

pub(crate) fn output_error(err: std::io::Error) -> CliError {
    CliError::new(Exit::Other, "OUTPUT_FAILED", err.to_string())
}

/// The profile to apply: downloaded with the saved login, or, in a dev
/// build only, read from the absolute path in `PPVPN_PROFILE_FILE`.
async fn load_profile(env: &Env, hooks: &Hooks, config: &BuildConfig) -> Result<Vec<u8>> {
    if config.profile == Profile::Dev {
        if let Some(path) = env.checked_var("PPVPN_PROFILE_FILE")? {
            if !path.starts_with('/') {
                return Err(CliError::argument(
                    "PPVPN_PROFILE_FILE must be an absolute path",
                ));
            }
            return std::fs::read(path).map_err(|e| {
                CliError::environment(
                    "PROFILE_FILE_UNREADABLE",
                    format!("cannot read {path}: {e}"),
                )
            });
        }
    }
    account::download_profile(&auth(config, env, hooks)).await
}

fn apply_request(
    profile: Vec<u8>,
    settings: &Settings,
    config: &BuildConfig,
) -> ppvpn_core::ApplyRequest {
    let mode = match settings.routing_mode {
        RoutingMode::Rules => ppvpn_core::RoutingMode::Rules,
        RoutingMode::Global => ppvpn_core::RoutingMode::Global,
    };
    let pins = settings
        .ingress_pins
        .iter()
        .map(|(node, key)| ppvpn_core::Pin::new(node.clone(), key.clone()))
        .collect();
    let mut request = ppvpn_core::ApplyRequest::new(profile)
        .with_routing_mode(mode)
        .with_pins(pins)
        .with_allowed_rule_set_hosts(buildinfo::rule_set_hosts(&config.api_base));
    if let Some(node) = &settings.selected_node_id {
        request = request.with_selected_node_id(node.clone());
    }
    request
}

// A slow stderr pipe can block just like stdout. Defer even the first
// warning until the live change and its saved choices are finished.
fn unlock_and_warn(lock: SettingsLock, warnings: Vec<String>, out: &mut Printer<'_>) {
    drop(lock);
    for warning in warnings {
        let _ = out.progress(&warning);
    }
}

/// Applies and starts, then records what core cleared or reset.
async fn apply_and_start(
    client: &Client,
    request: ppvpn_core::ApplyRequest,
    paths: &Paths,
    warnings: &mut Vec<String>,
    pending_mode: Option<RoutingMode>,
) -> Result<Value> {
    let result = client.call(Call::Apply(request)).await?;
    let mut settings = Settings::load(&paths.settings)?;
    // Fit the automatic replacement against the mode being applied. The
    // saved mode can be one byte shorter or longer at the 64 KiB limit.
    if let Some(mode) = pending_mode {
        settings.routing_mode = mode;
    }
    let mut changed = false;
    if let Some(cleared) = result["cleared_pins"].as_array() {
        for pin in cleared {
            if let (Some(node), Some(key)) = (pin["node_id"].as_str(), pin["endpoint_key"].as_str())
            {
                if settings.ingress_pins.remove(node).is_some() {
                    changed = true;
                    warnings.push(format!(
                        "Warning: ingress {key} of node {node} is no longer in the profile; the node is back to automatic failover."
                    ));
                }
            }
        }
    }
    if result["selection_reset"].as_bool() == Some(true) {
        settings.reset_selection(result["selected_node_id"].as_str());
        changed = true;
        warnings.push("Warning: the selected node is no longer in the profile; using the profile's default node.".into());
    }
    if changed && pending_mode.is_none() {
        settings.save(&paths.settings)?;
    }
    client.call(Call::Start).await?;
    let status = client.call(Call::Status).await?;
    // Commit a mode change only after the refreshed profile started.
    if pending_mode.is_some() {
        settings.save(&paths.settings)?;
    }
    Ok(status)
}

fn status_output(status: Value, pid: Option<u32>) -> (Value, String) {
    let state = status["state"].as_str().unwrap_or("stopped").to_string();
    let mut human = format!("Core: {state}");
    if let Some(mode) = status["routing_mode"].as_str() {
        human.push_str(&format!("\nRouting mode: {mode}"));
    }
    let proxy = &status["local_proxy"];
    if let (Some(listen), Some(port)) = (proxy["listen"].as_str(), proxy["port"].as_u64()) {
        let listening = match proxy["listening"].as_bool() {
            Some(false) => " (not listening)",
            _ => "",
        };
        human.push_str(&format!("\nLocal proxy: {listen}:{port}{listening}"));
    }
    // Set for the instance's lifetime: core does not track who has seen it.
    if let Some(reason) = proxy["credentials_reset"].as_str() {
        let why = match reason {
            "corrupt" => "its state file was damaged",
            "insecure_permissions" => "its state file was readable by other users",
            other => other,
        };
        human.push_str(&format!(
            "\nNote: the local proxy credential was replaced when this instance started ({why}). Applications using the old one need the new one: ppvpn proxy credential"
        ));
    }
    if let Some(node) = status["selected_node_id"].as_str() {
        human.push_str(&format!("\nSelected node: {node}"));
    }
    let ingress = &status["selected_ingress"];
    if let Some(key) = ingress["endpoint_key"].as_str() {
        human.push_str(&format!("\nSelected ingress: {key}"));
        if let Some(role) = ingress["role"].as_str().filter(|s| !s.is_empty()) {
            human.push_str(&format!(" ({role})"));
        }
    }
    if let Some(sets) = status["rule_sets"].as_array() {
        for set in sets {
            if let (Some(id), Some(state)) = (set["id"].as_str(), set["state"].as_str()) {
                human.push_str(&format!("\nRule set {id}: {state}"));
            }
        }
    }
    let mut value = json!({"ok": true, "daemon_running": pid.is_some()});
    if let Some(pid) = pid {
        value["pid"] = json!(pid);
    }
    if let (Value::Object(target), Value::Object(fields)) = (&mut value, status) {
        target.extend(fields);
    }
    if value.get("state").is_none() {
        value["state"] = json!(state);
    }
    (value, human)
}

fn start(
    env: &Env,
    hooks: &Hooks,
    out: &mut Printer,
    foreground: bool,
    restart: bool,
) -> Result<()> {
    let config = build_config(env, hooks)?;
    let paths = Paths::resolve(env)?;
    runtime()?.block_on(async {
        // Fetch the profile before touching the daemon, so a missing login
        // or an unreachable backend never stops a running instance.
        let profile = load_profile(env, hooks, &config).await?;
        let lock = Settings::lock(&paths.config_dir)?;
        let request = apply_request(profile, &Settings::load(&paths.settings)?, &config);
        if restart {
            stop_daemon(&paths).await?;
        }
        if foreground {
            let bound = Daemon::bind(&paths, env.os).await?;
            return start_foreground(bound, &paths, request, lock, out).await;
        }
        let (client, launched) = client::connect_or_launch(&paths).await?;
        let mut warnings = Vec::new();
        match apply_and_start(&client, request, &paths, &mut warnings, None).await {
            Ok(status) => print_started(
                status,
                client::running_daemon(&paths).map(|r| r.pid),
                lock,
                warnings,
                out,
            ),
            Err(err) => {
                // Do not leave a daemon behind that this call started.
                if launched {
                    let _ = stop_daemon(&paths).await;
                }
                unlock_and_warn(lock, warnings, out);
                Err(err)
            }
        }
    })
}

fn print_started(
    status: Value,
    pid: Option<u32>,
    lock: SettingsLock,
    warnings: Vec<String>,
    out: &mut Printer<'_>,
) -> Result<()> {
    unlock_and_warn(lock, warnings, out);
    let (value, human) = status_output(status, pid);
    out.success(&value, &human).map_err(output_error)
}

async fn start_foreground(
    (daemon, listener): (Daemon, tokio::net::UnixListener),
    paths: &Paths,
    request: ppvpn_core::ApplyRequest,
    lock: SettingsLock,
    out: &mut Printer<'_>,
) -> Result<()> {
    let serve = tokio::spawn(daemon.serve(listener));
    let client = Client::new(paths)?;
    let shutdown = |task| async {
        let _ = client.call(Call::Shutdown).await;
        let _ = task.await;
    };
    let mut warnings = Vec::new();
    let status = match apply_and_start(&client, request, paths, &mut warnings, None).await {
        Ok(status) => status,
        Err(err) => {
            shutdown(serve).await;
            unlock_and_warn(lock, warnings, out);
            return Err(err);
        }
    };
    if let Err(err) = print_started(status, Some(std::process::id()), lock, warnings, out) {
        // A failed result write also ends this foreground process. Let the
        // daemon shut down and clean up before returning the original error.
        shutdown(serve).await;
        return Err(err);
    }
    serve
        .await
        .map_err(|e| CliError::new(Exit::Other, "INTERNAL_ERROR", e.to_string()))?
}

/// Stops the recorded daemon; returns whether one was running.
async fn stop_daemon(paths: &Paths) -> Result<bool> {
    let Some(record) = client::running_daemon(paths) else {
        return Ok(false);
    };
    let asked = match Client::new(paths) {
        Ok(client) => client.call(Call::Shutdown).await.is_ok(),
        Err(_) => false,
    };
    if !asked {
        // The record matched PID, executable and start time, so this is our
        // daemon even though its control channel is gone.
        unsafe { libc::kill(record.pid as i32, libc::SIGTERM) };
    }
    if client::wait_for_exit(&record, client::EXIT_TIMEOUT).await {
        Ok(true)
    } else {
        Err(CliError::new(
            Exit::Core,
            "DAEMON_STOP_TIMEOUT",
            "the daemon did not exit in time",
        )
        .retryable())
    }
}

fn stop(env: &Env, out: &mut Printer) -> Result<()> {
    let paths = Paths::resolve(env)?;
    let stopped = runtime()?.block_on(stop_daemon(&paths))?;
    out.success(&json!({"ok": true, "stopped": stopped}), "Core: stopped")
        .map_err(output_error)
}

fn status(env: &Env, out: &mut Printer) -> Result<()> {
    let paths = Paths::resolve(env)?;
    let Some(record) = client::running_daemon(&paths) else {
        let (value, human) = status_output(json!({"state": "stopped"}), None);
        return out.success(&value, &human).map_err(output_error);
    };
    let status = runtime()?.block_on(async { Client::new(&paths)?.call(Call::Status).await })?;
    let (value, human) = status_output(status, Some(record.pid));
    out.success(&value, &human).map_err(output_error)
}

fn daemon(env: &Env) -> Result<()> {
    let paths = Paths::resolve(env)?;
    runtime()?.block_on(async {
        let (daemon, listener) = Daemon::bind(&paths, env.os).await?;
        daemon.serve(listener).await
    })
}

fn hostname() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: the buffer is valid for its length; gethostname writes at most that.
    let ok = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } == 0;
    let len = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
    let name = String::from_utf8_lossy(&buf[..len]).trim().to_string();
    if ok && !name.is_empty() {
        name
    } else {
        "terminal".to_string()
    }
}

/// Opens the authorization page; failing to is fine, the URL is printed.
fn open_browser(os: Os, url: &str) {
    let program = match os {
        Os::Macos => "open",
        Os::Linux => "xdg-open",
    };
    let _ = std::process::Command::new(program)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

fn login(env: &Env, hooks: &Hooks, out: &mut Printer, no_browser: bool) -> Result<()> {
    let config = build_config(env, hooks)?;
    // A login is only worth starting when it can be saved: without a
    // usable secret store, say so now rather than after the user has
    // confirmed the code in the browser.
    let store = store(hooks);
    load_saved(store.as_ref())?;
    check_writable(hooks)?;
    let auth = account::auth(&config, env, store);
    let platform = match env.os {
        Os::Macos => "macos",
        Os::Linux => "linux",
    };
    runtime()?.block_on(async {
        let started = auth
            .start(&hostname(), platform, buildinfo::version())
            .await
            .map_err(|e| account::auth_error(&e))?;
        // The account password is only ever typed into the browser page.
        let instructions = out.progress(&format!(
            "Authorize this device at:\n{}\n\nConfirmation code: {}",
            started.verification_url, started.user_code
        ));
        if no_browser {
            // With no browser, stderr is the only way to deliver the code.
            // Keep stdout available for a structured error in JSON mode.
            instructions.map_err(|_| {
                CliError::new(
                    Exit::Other,
                    "LOGIN_INSTRUCTIONS_UNAVAILABLE",
                    "could not write login instructions to stderr",
                )
            })?;
        } else {
            open_browser(env.os, &started.verification_url);
        }
        let _ = out.progress("Waiting for authorization...");
        let pending = auth
            .poll_until_done(started.generation)
            .await
            .map_err(|e| account::auth_error(&e))?;
        let _guard = auth.lock().await;
        auth.activate(pending, Some(started.generation))
            .await
            .map_err(|e| account::auth_error(&e))?;
        out.success(
            &json!({"ok": true, "status": "authorized", "user_code": started.user_code}),
            "Authorized this device.",
        )
        .map_err(output_error)
    })
}

fn account_command(env: &Env, hooks: &Hooks, out: &mut Printer) -> Result<()> {
    let config = build_config(env, hooks)?;
    let auth = auth(&config, env, hooks);
    runtime()?.block_on(async {
        let token = account::access_token(&auth).await?;
        let user = auth
            .api()
            .account(&token)
            .await
            .map_err(|e| account::api_error(&e))?;
        // The team decides the subscription and the nodes. Best effort: a
        // disabled team cannot list its teams.
        let team = auth
            .api()
            .teams(&token)
            .await
            .ok()
            .and_then(|teams| teams.into_iter().find(|team| team.is_default));
        let mut value = json!({"ok": true, "account": {"id": user.id, "name": user.name}});
        if let Some(email) = &user.email {
            value["account"]["email"] = json!(email);
        }
        value["team"] = team.as_ref().map_or(Value::Null, account::team_json);
        let mut human = format!("{} ({})", user.name, user.id);
        if let Some(team) = &team {
            human.push_str(&format!("\nTeam: {}", account::team_label(team)));
        }
        out.success(&value, &human).map_err(output_error)
    })
}

fn team_command(
    command: Option<&TeamCommand>,
    env: &Env,
    hooks: &Hooks,
    out: &mut Printer,
) -> Result<()> {
    let config = build_config(env, hooks)?;
    let auth = auth(&config, env, hooks);
    runtime()?.block_on(async {
        let token = account::access_token(&auth).await?;
        let teams = auth.api().teams(&token).await;
        let Some(TeamCommand::Use { team: wanted }) = command else {
            let teams = teams.map_err(|e| account::api_error(&e))?;
            let value = json!({
                "ok": true,
                "teams": teams.iter().map(account::team_json).collect::<Vec<_>>(),
            });
            return out
                .success(&value, &teams_text(&teams))
                .map_err(output_error);
        };
        let target = match &teams {
            Ok(teams) => {
                let target = account::find_team(teams, wanted)?;
                if !target.is_active() {
                    return Err(CliError::new(
                        Exit::Auth,
                        "TEAM_DISABLED",
                        format!("team {} is disabled", account::team_label(target)),
                    ));
                }
                if target.is_default {
                    let value =
                        json!({"ok": true, "team": account::team_json(target), "changed": false});
                    let human = format!("Already on team {}.", account::team_label(target));
                    return out.success(&value, &human).map_err(output_error);
                }
                target.id.clone()
            }
            // A disabled team may not list the others; a team ID can still
            // be tried.
            Err(err) if err.is_team_disabled() => wanted.clone(),
            Err(err) => return Err(account::api_error(err)),
        };
        let switched = auth
            .api()
            .switch_team(&token, &target)
            .await
            .map_err(|e| account::api_error(&e))?;
        let team = ppvpn_account::api::TeamEntry {
            id: switched.id,
            name: switched.name,
            is_personal: switched.is_personal,
            is_default: true,
            status: None,
        };
        // The running proxy keeps the old team's profile until it restarts.
        let running = Paths::resolve(env)
            .ok()
            .and_then(|paths| client::running_daemon(&paths))
            .is_some();
        let value = json!({
            "ok": true,
            "team": account::team_json(&team),
            "changed": true,
            "restart_required": running,
        });
        let mut human = format!("Switched to team {}.", account::team_label(&team));
        if running {
            human.push_str(" Run ppvpn restart to use its nodes.");
        }
        out.success(&value, &human).map_err(output_error)
    })
}

/// One team per line, the current one marked `*`.
fn teams_text(teams: &[ppvpn_account::api::TeamEntry]) -> String {
    if teams.is_empty() {
        return "No teams.".to_string();
    }
    teams
        .iter()
        .map(|team| {
            let mut line = format!(
                "{} {}",
                if team.is_default { "*" } else { " " },
                account::team_label(team)
            );
            if team.is_personal {
                line.push_str(" personal");
            }
            if !team.is_active() {
                line.push_str(&format!(" {}", team.status.as_deref().unwrap_or("")));
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn logout(env: &Env, hooks: &Hooks, out: &mut Printer) -> Result<()> {
    let config = build_config(env, hooks)?;
    let store = store(hooks);
    if load_saved(store.as_ref())?.is_none() {
        return Err(account::not_logged_in());
    }
    let auth = account::auth(&config, env, store);
    runtime()?.block_on(async {
        // Revoking on the backend is best effort; removing the local
        // credential is what logs this device out.
        auth.logout().await.map_err(|e| account::auth_error(&e))?;
        out.success(&json!({"ok": true, "local_removed": true}), "Logged out.")
            .map_err(output_error)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    async fn failed_foreground_output_releases_settings_and_cleans_up_the_daemon() {
        struct ClosedPipe {
            lock: std::fs::File,
            unlocked: bool,
        }
        impl std::io::Write for ClosedPipe {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                self.unlocked = self.lock.try_lock().is_ok();
                if self.unlocked {
                    self.lock.unlock()?;
                }
                Err(std::io::ErrorKind::BrokenPipe.into())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let home = tempfile::tempdir_in("/tmp").unwrap();
        let env = Env::with_vars(Os::current(), &[("HOME", home.path().to_str().unwrap())]);
        let paths = Paths::resolve(&env).unwrap();
        paths.ensure().unwrap();
        let lock = Settings::lock(&paths.config_dir).unwrap();
        let closed_pipe = || ClosedPipe {
            lock: std::fs::File::options()
                .read(true)
                .write(true)
                .open(paths.config_dir.join("settings.lock"))
                .unwrap(),
            unlocked: false,
        };
        let mut pipe = closed_pipe();
        let mut warnings = closed_pipe();
        let engine = ppvpn_core::internal::engine_on_fake_runtime(
            ppvpn_core::EngineConfig::new(
                ppvpn_core::Role::Standard,
                ppvpn_core::Platform::Linux,
                &paths.state_dir,
            )
            .with_local_proxy(ppvpn_core::LocalProxyConfig::new().with_preferred_port(0)),
        );
        let bound = Daemon::bind_engine(&paths, engine).unwrap();
        let missing = "removed-node".to_string();
        Settings {
            selected_node_id: Some(missing.clone()),
            ..Default::default()
        }
        .save(&paths.settings)
        .unwrap();
        let request = ppvpn_core::ApplyRequest::new(
            include_bytes!("../../../testdata/profiles/multi-ingress.json").to_vec(),
        )
        .with_selected_node_id(missing);
        let mut out = Printer {
            json: true,
            stdout: &mut pipe,
            stderr: &mut warnings,
        };
        let error = tokio::time::timeout(
            std::time::Duration::from_secs(15),
            start_foreground(bound, &paths, request, lock, &mut out),
        )
        .await
        .expect("foreground daemon did not exit after the output error")
        .unwrap_err();
        assert_eq!(error.code, "OUTPUT_FAILED");
        assert_eq!(error.exit_code(), 1);
        assert!(!paths.process_record.exists());
        assert!(!paths.socket.exists());
        assert!(pipe.unlocked, "settings lock still held during stdout");
        assert!(warnings.unlocked, "settings lock still held during stderr");
    }

    #[test]
    fn status_text_shows_the_local_proxy_and_a_credential_reset() {
        let (value, human) = status_output(
            json!({
                "state": "running",
                "routing_mode": "rules",
                "local_proxy": {"listen": "127.0.0.1", "port": 7890, "listening": true},
            }),
            Some(7),
        );
        assert_eq!(
            human,
            "Core: running\nRouting mode: rules\nLocal proxy: 127.0.0.1:7890"
        );
        assert_eq!(value["pid"], 7);

        let (value, human) = status_output(
            json!({
                "state": "degraded",
                "local_proxy": {
                    "listen": "127.0.0.1", "port": 7890, "listening": false,
                    "credentials_reset": "corrupt",
                },
            }),
            Some(7),
        );
        // --json passes core's field through as it is.
        assert_eq!(value["local_proxy"]["credentials_reset"], "corrupt");
        let lines: Vec<&str> = human.lines().collect();
        assert_eq!(lines[1], "Local proxy: 127.0.0.1:7890 (not listening)");
        assert!(lines[2].starts_with("Note: the local proxy credential was replaced"));
        assert!(lines[2].contains("its state file was damaged"));
        assert!(lines[2].ends_with("ppvpn proxy credential"));

        let (_, human) = status_output(json!({"state": "stopped"}), None);
        assert_eq!(human, "Core: stopped");
    }

    #[test]
    fn status_text_identifies_the_selected_ingress_and_rule_set_state() {
        let data = json!({
            "state": "degraded",
            "selected_node_id": "east",
            "selected_ingress": {"endpoint_key": "9002", "role": "backup", "label": "Edge"},
            "rule_sets": [{"id": "local", "state": "ready"}, {"id": "remote", "state": "unavailable"}],
            "reasons": [{"kind": "rule_set_unavailable", "rule_set_id": "remote"}]
        });
        let (value, text) = status_output(data.clone(), Some(7));
        assert!(text.contains("Selected node: east"), "{text}");
        assert!(text.contains("Selected ingress: 9002 (backup)"), "{text}");
        assert!(text.contains("local: ready"), "{text}");
        assert!(text.contains("remote: unavailable"), "{text}");
        for key in [
            "selected_node_id",
            "selected_ingress",
            "rule_sets",
            "reasons",
        ] {
            assert_eq!(value[key], data[key]);
        }
    }
}
