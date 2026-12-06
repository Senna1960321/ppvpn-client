//! install-service binary — installs ppvpn-service so it runs as a
//! privileged background process.
//!
//! - Windows: registers a Windows service (Service Control Manager).
//! - macOS: writes a LaunchDaemon under /Library/LaunchDaemons/ and a
//!   helper bundle under /Library/PrivilegedHelperTools/, then bootstraps it.
//! - Linux: copies the service into /usr/lib/ppvpn-service/ and enables a
//!   systemd unit.
//!
//! Must be run with admin/root privileges. On macOS the app shells out via
//! `osascript ... with administrator privileges`, on Linux via `pkexec`, so
//! the system password dialog appears.

#[cfg(target_os = "macos")]
mod macsign;

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn main() {
    eprintln!("install-service supports only Windows, macOS and Linux");
    std::process::exit(2);
}

// ───────────────────────────── Windows ─────────────────────────────

#[cfg(windows)]
fn main() -> windows_service::Result<()> {
    use std::env;
    use std::ffi::{OsStr, OsString};
    use windows_service::{
        service::{
            ServiceAccess, ServiceErrorControl, ServiceInfo, ServiceStartType, ServiceState,
            ServiceType,
        },
        service_manager::{ServiceManager, ServiceManagerAccess},
    };

    const SERVICE_NAME: &str = "ppvpn_service";
    const DISPLAY_NAME: &str = "PPVPN Service";
    const DESCRIPTION: &str = "Runs PPVPN transparent routing components";

    let mgr_access = ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE;
    let mgr = ServiceManager::local_computer(None::<&str>, mgr_access)?;

    let access = ServiceAccess::QUERY_STATUS
        | ServiceAccess::START
        | ServiceAccess::STOP
        | ServiceAccess::CHANGE_CONFIG;
    if let Ok(existing) = mgr.open_service(SERVICE_NAME, access) {
        restart_on_failure(&existing)?;
        if let Ok(status) = existing.query_status() {
            match status.current_state {
                // The app reinstalls a service whose build differs from its
                // own: the binary on disk (next to the app, replaced by the
                // installer) is current, so a restart loads it. Stop runs
                // the ordered data-plane shutdown (service/src/main.rs).
                ServiceState::Running | ServiceState::StartPending => {
                    // The stop handler exits the process instead of
                    // reporting STOPPED, so the call itself may report an
                    // error; the state is what counts.
                    let _ = existing.stop();
                    wait_for_service_state(
                        &existing,
                        ServiceState::Stopped,
                        std::time::Duration::from_secs(40),
                    )?;
                    existing.start(&Vec::<&OsStr>::new())?;
                }
                ServiceState::Stopped => {
                    existing.start(&Vec::<&OsStr>::new())?;
                }
                ServiceState::StopPending | ServiceState::PausePending => {
                    wait_for_service_state(
                        &existing,
                        ServiceState::Stopped,
                        std::time::Duration::from_secs(20),
                    )?;
                    existing.start(&Vec::<&OsStr>::new())?;
                }
                ServiceState::Paused => {
                    existing.start(&Vec::<&OsStr>::new())?;
                }
                _ => {}
            }
            println!("service already installed, (re)started");
            return Ok(());
        }
    }

    let exe = env::current_exe().expect("current_exe");
    let dir = exe.parent().expect("current_exe parent");
    let bin = dir.join("ppvpn-service.exe");
    if !bin.exists() {
        eprintln!("ppvpn-service.exe not found next to {}", exe.display());
        std::process::exit(2);
    }

    let info = ServiceInfo {
        name: OsString::from(SERVICE_NAME),
        display_name: OsString::from(DISPLAY_NAME),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: bin,
        launch_arguments: vec![],
        dependencies: vec![],
        account_name: None,
        account_password: None,
    };

    let access = ServiceAccess::CHANGE_CONFIG | ServiceAccess::START;
    let svc = mgr.create_service(&info, access)?;
    svc.set_description(DESCRIPTION)?;
    restart_on_failure(&svc)?;
    svc.start(&Vec::<&OsStr>::new())?;

    println!("installed and started {SERVICE_NAME}");
    Ok(())
}

/// The service manager restarts the service when it ends on its own: it
/// exits for a restart when a TUN instance's shutdown left WFP filters
/// behind (they go with the process; see service/src/core.rs).
#[cfg(windows)]
fn restart_on_failure(service: &windows_service::service::Service) -> windows_service::Result<()> {
    use std::time::Duration;
    use windows_service::service::{
        ServiceAction, ServiceActionType, ServiceFailureActions, ServiceFailureResetPeriod,
    };
    let restart = |delay| ServiceAction {
        action_type: ServiceActionType::Restart,
        delay,
    };
    service.update_failure_actions(ServiceFailureActions {
        reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(24 * 60 * 60)),
        reboot_msg: None,
        command: None,
        actions: Some(vec![
            restart(Duration::from_secs(2)),
            restart(Duration::from_secs(5)),
            restart(Duration::from_secs(30)),
        ]),
    })?;
    service.set_failure_actions_on_non_crash_failures(true)
}

#[cfg(windows)]
fn wait_for_service_state(
    service: &windows_service::service::Service,
    target: windows_service::service::ServiceState,
    timeout: std::time::Duration,
) -> windows_service::Result<()> {
    let started = std::time::Instant::now();
    while started.elapsed() < timeout {
        let status = service.query_status()?;
        if status.current_state == target {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
    service.query_status().map(|_| ())
}

// ───────────────────────────── macOS ─────────────────────────────

#[cfg(target_os = "macos")]
const SERVICE_LABEL: &str = "com.peakpassvpn.ppvpn.service";

#[cfg(target_os = "macos")]
const BUNDLE_PATH: &str = "/Library/PrivilegedHelperTools/com.peakpassvpn.ppvpn.service.bundle";

#[cfg(target_os = "macos")]
const LAUNCHD_PLIST_PATH: &str = "/Library/LaunchDaemons/com.peakpassvpn.ppvpn.service.plist";

/// Logs of the service and its engine (see service/src/logfile.rs).
#[cfg(target_os = "macos")]
const LOG_DIR: &str = "/Library/Logs/PPVPN";

#[cfg(target_os = "macos")]
const INFO_PLIST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleIdentifier</key>
    <string>com.peakpassvpn.ppvpn.service</string>
    <key>CFBundleName</key>
    <string>ppvpn-service</string>
    <key>CFBundleExecutable</key>
    <string>ppvpn-service</string>
    <key>CFBundlePackageType</key>
    <string>BNDL</string>
    <key>CFBundleVersion</key>
    <string>1.0</string>
    <key>CFBundleShortVersionString</key>
    <string>1.0</string>
</dict>
</plist>
"#;

/// `Interactive` keeps the daemon out of Darwin's background QoS throttle:
/// this process hosts the TUN packet engine, IPC server, and lease watchdog.
#[cfg(any(target_os = "macos", test))]
const LAUNCHD_PLIST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>com.peakpassvpn.ppvpn.service</string>
    <key>ProgramArguments</key>
    <array>
        <string>/Library/PrivilegedHelperTools/com.peakpassvpn.ppvpn.service.bundle/Contents/MacOS/ppvpn-service</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <true/>
    <key>ProcessType</key>
    <string>Interactive</string>
    <key>ThrottleInterval</key>
    <integer>5</integer>
    <key>ExitTimeOut</key>
    <integer>30</integer>
    <key>Umask</key>
    <integer>63</integer>
    <key>StandardOutPath</key>
    <string>/Library/Logs/PPVPN/ppvpn-service.out.log</string>
    <key>StandardErrorPath</key>
    <string>/Library/Logs/PPVPN/ppvpn-service.err.log</string>
</dict>
</plist>
"#;

#[cfg(target_os = "macos")]
fn main() -> Result<(), anyhow::Error> {
    use anyhow::{anyhow, Context};
    use std::env;
    use std::fs;
    use std::path::Path;

    if !is_root() {
        return Err(anyhow!(
            "must run as root (invoke via `sudo` or `osascript with administrator privileges`)"
        ));
    }

    let exe = env::current_exe().context("current_exe")?;
    let dir = exe
        .parent()
        .ok_or_else(|| anyhow!("current_exe has no parent"))?;
    let src_bin = [
        dir.join("ppvpn-service"),
        dir.join("ppvpn-service-aarch64-apple-darwin"),
        dir.join("ppvpn-service-x86_64-apple-darwin"),
    ]
    .into_iter()
    .find(|p| p.exists())
    .ok_or_else(|| anyhow!("ppvpn-service binary not found next to {}", exe.display()))?;

    // The app bundle belongs to the user (a drag install, or the pkg's
    // postinstall), so the binary about to run as root must carry our
    // Developer ID signature (macsign.rs): checked here, before the running service is
    // touched, and again on the root-owned copy, before it replaces the old
    // one (the user could swap the file in between). A debug build installs
    // the ad-hoc signed debug service.
    let check_service = |path: &Path| -> Result<(), anyhow::Error> {
        if cfg!(debug_assertions) {
            return Ok(());
        }
        let requirement = macsign::requirement(macsign::SERVICE_IDENTIFIER, macsign::team_id())?;
        macsign::check_file(path, &requirement)
            .with_context(|| format!("{} is not the signed PPVPN service", path.display()))
    };
    check_service(&src_bin)?;

    let macos_dir = format!("{BUNDLE_PATH}/Contents/MacOS");
    let target_bin = format!("{macos_dir}/ppvpn-service");
    let info_plist = format!("{BUNDLE_PATH}/Contents/Info.plist");

    // Stop the running service first: on SIGTERM it shuts its TUN instance
    // down (routes, DNS) within ~10 s (ExitTimeOut is 30 s).
    stop_launchd_job()?;

    // Never rewrite a binary in place: a process still running it would
    // fail its code signature check and be SIGKILLed with its routes up. A
    // new inode leaves it untouched.
    fs::create_dir_all(&macos_dir).with_context(|| format!("mkdir {macos_dir}"))?;
    replace_file(&src_bin, Path::new(&target_bin), 0o544, &check_service)?;
    fs::write(&info_plist, INFO_PLIST).with_context(|| format!("write {info_plist}"))?;

    // The service's and the engine's logs (and launchd's stdout / stderr
    // files) live here, outside the helper bundle, so they survive
    // uninstalling and reinstalling the service.
    fs::create_dir_all(LOG_DIR).with_context(|| format!("mkdir {LOG_DIR}"))?;
    run("chown", &["root:wheel", LOG_DIR])?;
    run("chmod", &["755", LOG_DIR])?;

    if let Some(parent) = Path::new(LAUNCHD_PLIST_PATH).parent() {
        fs::create_dir_all(parent).ok();
    }
    fs::write(LAUNCHD_PLIST_PATH, LAUNCHD_PLIST)
        .with_context(|| format!("write {LAUNCHD_PLIST_PATH}"))?;

    // Permissions: launchd refuses to load plists that aren't root:wheel 0644,
    // and binaries it spawns should be root:wheel 0544 minimum.
    run("chmod", &["644", LAUNCHD_PLIST_PATH])?;
    run("chown", &["root:wheel", LAUNCHD_PLIST_PATH])?;
    run("chmod", &["-R", "755", BUNDLE_PATH])?;
    run("chown", &["-R", "root:wheel", BUNDLE_PATH])?;
    run("chmod", &["544", &target_bin])?;

    // Enable + load + start.
    run("launchctl", &["enable", &format!("system/{SERVICE_LABEL}")])?;
    run("launchctl", &["bootstrap", "system", LAUNCHD_PLIST_PATH])?;
    // bootstrap auto-starts when RunAtLoad=true; kickstart also turns a stale
    // or previously crashed installation into a deterministic running state.
    run(
        "launchctl",
        &["kickstart", "-k", &format!("system/{SERVICE_LABEL}")],
    )?;

    println!("installed {SERVICE_LABEL}");
    Ok(())
}

/// Boots the LaunchDaemon out if it is loaded and waits until launchd has
/// dropped it and its process has exited.
#[cfg(target_os = "macos")]
fn stop_launchd_job() -> Result<(), anyhow::Error> {
    use anyhow::anyhow;
    use std::process::Command;
    use std::time::{Duration, Instant};

    let target = format!("system/{SERVICE_LABEL}");
    let print = || {
        Command::new("launchctl")
            .args(["print", &target])
            .output()
            .map_err(|e| anyhow!("spawn launchctl print: {e}"))
    };
    let listing = print()?;
    if !listing.status.success() {
        return Ok(()); // not loaded
    }
    let pid = launchd_job_pid(&String::from_utf8_lossy(&listing.stdout));
    let status = Command::new("launchctl")
        .args(["bootout", &target])
        .status()
        .map_err(|e| anyhow!("spawn launchctl bootout: {e}"))?;
    if !status.success() {
        return Err(anyhow!(
            "launchctl bootout {target} failed (exit {})",
            status.code().unwrap_or(-1)
        ));
    }
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        let unloaded = !print()?.status.success();
        let exited = pid.is_none_or(|pid| !process_alive(pid));
        if unloaded && exited {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(anyhow!(
                "{SERVICE_LABEL} still running after bootout (pid {pid:?})"
            ));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// The `pid = N` line of `launchctl print system/<label>`; `None` when the
/// job is loaded but not running.
#[cfg(any(target_os = "macos", test))]
fn launchd_job_pid(listing: &str) -> Option<i32> {
    listing.lines().find_map(|line| {
        let value = line.trim().strip_prefix("pid = ")?;
        value.trim().parse().ok().filter(|pid| *pid > 0)
    })
}

#[cfg(target_os = "macos")]
fn process_alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    let result = unsafe { libc::kill(pid, 0) };
    result == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

#[cfg(target_os = "macos")]
fn is_root() -> bool {
    unsafe { libc::geteuid() == 0 }
}

#[cfg(target_os = "macos")]
fn run(cmd: &str, args: &[&str]) -> Result<(), anyhow::Error> {
    use anyhow::anyhow;
    let status = std::process::Command::new(cmd)
        .args(args)
        .status()
        .map_err(|e| anyhow!("spawn {cmd}: {e}"))?;
    if !status.success() {
        return Err(anyhow!(
            "{cmd} {} failed (exit {})",
            args.join(" "),
            status.code().unwrap_or(-1)
        ));
    }
    Ok(())
}

// ───────────────────────────── Linux ─────────────────────────────

#[cfg(target_os = "linux")]
const SERVICE_UNIT: &str = "ppvpn-service.service";

#[cfg(target_os = "linux")]
const UNIT_PATH: &str = "/etc/systemd/system/ppvpn-service.service";

#[cfg(target_os = "linux")]
const INSTALL_DIR: &str = "/usr/lib/ppvpn-service";

// RuntimeDirectory/StateDirectory/LogsDirectory back the paths in
// protocol.rs, core.rs and logfile.rs (systemd keeps LogsDirectory= when the
// service stops; the uninstaller leaves it too). On SIGTERM the service
// refuses new Connects (stopping state) and shuts its TUN instance down.
// ProtectProc/ProcSubset, PrivateDevices and ProtectKernelTunables stay off:
// peer validation reads /proc/<pid>/{exe,ns/mnt} and /proc/1/ns/mnt, sail
// opens /dev/net/tun and checks systemd-resolved's netns, and IPv6 bring-up
// writes /proc/sys/net/ipv6/conf/<tun>/disable_ipv6.
#[cfg(any(target_os = "linux", test))]
const UNIT: &str = r#"[Unit]
Description=PPVPN privileged service
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
ExecStart=/usr/lib/ppvpn-service/ppvpn-service
# glibc keeps freed memory in per-thread malloc arenas: engine instances
# started and stopped in this process otherwise grow its RSS for good.
Environment=MALLOC_ARENA_MAX=2
Restart=always
RestartSec=5
# On SIGTERM the service shuts its TUN instance down (at most 10 s).
TimeoutStopSec=30
UMask=0077
RuntimeDirectory=ppvpn
RuntimeDirectoryMode=0755
StateDirectory=ppvpn
StateDirectoryMode=0700
LogsDirectory=ppvpn
LogsDirectoryMode=0700
NoNewPrivileges=yes
RestrictSUIDSGID=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
ProtectKernelModules=yes
ProtectKernelLogs=yes
ProtectControlGroups=yes
CapabilityBoundingSet=CAP_NET_ADMIN CAP_NET_RAW CAP_NET_BIND_SERVICE CAP_DAC_READ_SEARCH CAP_SYS_PTRACE

[Install]
WantedBy=multi-user.target
"#;

#[cfg(target_os = "linux")]
fn main() -> Result<(), anyhow::Error> {
    use anyhow::{anyhow, Context};
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    if unsafe { libc::geteuid() } != 0 {
        return Err(anyhow!("must run as root (invoke via `sudo` or `pkexec`)"));
    }
    if !Path::new("/run/systemd/system").is_dir() {
        return Err(anyhow!("LINUX_SYSTEMD_UNAVAILABLE"));
    }

    let exe = std::env::current_exe().context("current_exe")?;
    let dir = exe
        .parent()
        .ok_or_else(|| anyhow!("current_exe has no parent"))?;
    let find = |name: &str| {
        [
            dir.join(name),
            dir.join(format!("{name}-x86_64-unknown-linux-gnu")),
            dir.join(format!("{name}-aarch64-unknown-linux-gnu")),
        ]
        .into_iter()
        .find(|p| p.is_file())
        .ok_or_else(|| anyhow!("{name} binary not found next to {}", exe.display()))
    };
    let src_bin = find("ppvpn-service")?;

    // Stop before replacing binaries. A first install has no unit yet:
    // asking systemctl to stop it would only print a confusing error.
    if Path::new(UNIT_PATH).exists() {
        let _ = std::process::Command::new("systemctl")
            .args(["stop", SERVICE_UNIT])
            .status();
    }

    fs::create_dir_all(INSTALL_DIR).with_context(|| format!("mkdir {INSTALL_DIR}"))?;
    fs::set_permissions(INSTALL_DIR, fs::Permissions::from_mode(0o755))?;
    replace_file(
        &src_bin,
        &Path::new(INSTALL_DIR).join("ppvpn-service"),
        0o755,
        &|_| Ok(()),
    )?;
    run("chown", &["-R", "root:root", INSTALL_DIR])?;

    fs::write(UNIT_PATH, UNIT).with_context(|| format!("write {UNIT_PATH}"))?;
    fs::set_permissions(UNIT_PATH, fs::Permissions::from_mode(0o644))?;

    run("systemctl", &["daemon-reload"])?;
    run("systemctl", &["enable", SERVICE_UNIT])?;
    // restart also turns a stale or crashed installation into a running one.
    run("systemctl", &["restart", SERVICE_UNIT])?;

    println!("installed {SERVICE_UNIT}");
    Ok(())
}

#[cfg(target_os = "linux")]
fn run(cmd: &str, args: &[&str]) -> Result<(), anyhow::Error> {
    use anyhow::anyhow;
    let status = std::process::Command::new(cmd)
        .args(args)
        .status()
        .map_err(|e| anyhow!("spawn {cmd}: {e}"))?;
    if !status.success() {
        return Err(anyhow!(
            "{cmd} {} failed (exit {})",
            args.join(" "),
            status.code().unwrap_or(-1)
        ));
    }
    Ok(())
}

// ───────────────────────────── Unix helpers ─────────────────────────────

/// Installs `src` at `target` as a new file: written to a staging file next
/// to it, synced, then renamed over `target`. A process still executing the
/// old file keeps its (unchanged) inode.
#[cfg(any(target_os = "macos", target_os = "linux"))]
/// `check` sees the staged copy before it replaces `target`.
fn replace_file(
    src: &std::path::Path,
    target: &std::path::Path,
    mode: u32,
    check: &dyn Fn(&std::path::Path) -> Result<(), anyhow::Error>,
) -> Result<(), anyhow::Error> {
    use anyhow::{anyhow, Context};
    use std::fs::{self, File};
    use std::os::unix::fs::PermissionsExt;

    let dir = target
        .parent()
        .ok_or_else(|| anyhow!("{} has no parent", target.display()))?;
    let name = target
        .file_name()
        .ok_or_else(|| anyhow!("{} has no file name", target.display()))?;
    let staging = dir.join(format!(".{}.new", name.to_string_lossy()));
    let _ = fs::remove_file(&staging);
    {
        let mut input = File::open(src).with_context(|| format!("open {}", src.display()))?;
        let mut output =
            File::create(&staging).with_context(|| format!("create {}", staging.display()))?;
        std::io::copy(&mut input, &mut output)
            .with_context(|| format!("copy {} to {}", src.display(), staging.display()))?;
        output.set_permissions(fs::Permissions::from_mode(mode))?;
        output
            .sync_all()
            .with_context(|| format!("sync {}", staging.display()))?;
    }
    if let Err(error) = check(&staging) {
        let _ = fs::remove_file(&staging);
        return Err(error);
    }
    fs::rename(&staging, target).with_context(|| format!("install {}", target.display()))?;
    File::open(dir)
        .and_then(|dir| dir.sync_all())
        .with_context(|| format!("sync {}", dir.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn launchd_plist_uses_interactive_process_type() {
        assert!(super::LAUNCHD_PLIST
            .contains("<key>ProcessType</key>\n    <string>Interactive</string>"));
        assert!(!super::LAUNCHD_PLIST.contains("<string>Background</string>"));
    }

    #[test]
    fn launchd_job_pid_reads_the_running_pid() {
        let running = "system/com.peakpassvpn.ppvpn.service = {\n\tactive count = 1\n\tpath = /Library/LaunchDaemons/x.plist\n\tstate = running\n\n\tprogram = /x\n\tpid = 4321\n\timmediate reason = speculative\n}";
        assert_eq!(super::launchd_job_pid(running), Some(4321));
        let stopped = "system/com.peakpassvpn.ppvpn.service = {\n\tstate = not running\n\tlast exit code = 0\n}";
        assert_eq!(super::launchd_job_pid(stopped), None);
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn replace_file_swaps_the_inode() {
        use std::os::unix::fs::MetadataExt;
        let dir =
            std::env::temp_dir().join(format!("ppvpn-install-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("src");
        let target = dir.join("target");
        std::fs::write(&src, b"new").unwrap();
        std::fs::write(&target, b"old").unwrap();
        let before = std::fs::metadata(&target).unwrap().ino();
        super::replace_file(&src, &target, 0o544, &|_| Ok(())).unwrap();
        let after = std::fs::metadata(&target).unwrap();
        assert_ne!(after.ino(), before);
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        assert_eq!(after.mode() & 0o777, 0o544);
        assert!(!dir.join(".target.new").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn systemd_unit_enables_sandboxing_compatible_with_tun_and_peer_checks() {
        for required in [
            "NoNewPrivileges=yes",
            "RestrictSUIDSGID=yes",
            "ProtectSystem=strict",
            "ProtectHome=yes",
            "PrivateTmp=yes",
            "ProtectKernelModules=yes",
            "ProtectKernelLogs=yes",
            "ProtectControlGroups=yes",
            "CapabilityBoundingSet=CAP_NET_ADMIN CAP_NET_RAW CAP_NET_BIND_SERVICE CAP_DAC_READ_SEARCH CAP_SYS_PTRACE",
            "RuntimeDirectory=ppvpn",
            "StateDirectory=ppvpn",
            "LogsDirectory=ppvpn",
        ] {
            assert!(super::UNIT.contains(required), "missing {required}");
        }
        for forbidden in [
            "ProtectProc=",
            "ProcSubset=",
            "PrivateDevices=yes",
            "ProtectKernelTunables=yes",
        ] {
            assert!(!super::UNIT.contains(forbidden), "incompatible {forbidden}");
        }
    }
}
