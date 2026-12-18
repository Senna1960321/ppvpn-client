//! OS system-proxy settings for compatible mode, behind [`SystemProxyWriter`]
//! so tests never touch the real OS.
//!
//! - macOS: `networksetup` on every enabled network service (web, secure web
//!   and SOCKS proxies plus bypass domains). Works without `sudo` for
//!   accounts in the admin group; standard accounts get
//!   `ADMIN_REQUIRED`.
//! - Windows: the WinINet values under `HKCU\…\Internet Settings`
//!   (`ProxyEnable`, `ProxyServer`, `ProxyOverride`; switched off while the
//!   others change), then `InternetSetOption(SETTINGS_CHANGED, REFRESH)`.
//!
//! The writer returns the previous settings as an opaque JSON value; the
//! caller persists it before applying and hands it back to `restore`.

use std::sync::Arc;

use serde_json::Value;

/// Hosts that never go through the proxy.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const BYPASS: &[&str] = &["localhost", "127.0.0.1", "::1", "*.local"];
/// Private IPv4 ranges, for OSes that accept CIDR / wildcard entries.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const PRIVATE_RANGES: &[&str] = &["10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16"];

/// Reads, applies and restores the OS system-proxy settings. Blocking; call
/// from `spawn_blocking`.
pub(crate) trait SystemProxyWriter: Send + Sync {
    /// The current settings, to be handed back to [`Self::restore`].
    fn snapshot(&self) -> Result<Value, String>;
    /// Points HTTP, HTTPS and SOCKS at `host:port` with the bypass list.
    fn apply(&self, host: &str, port: u16) -> Result<(), String>;
    /// Puts back what [`Self::snapshot`] returned.
    fn restore(&self, saved: &Value) -> Result<(), String>;
    /// Every proxy `host:port` the OS settings point at now (none when the
    /// OS proxy is off), to tell whether they are still ours.
    fn current_proxies(&self) -> Result<Vec<(String, u16)>, String> {
        self.snapshot().map(|saved| active_proxies(&saved))
    }
}

/// `proxies` (see [`SystemProxyWriter::current_proxies`]) include
/// `host:port`; any loopback host matches any other.
pub(crate) fn points_at(proxies: &[(String, u16)], host: &str, port: u16) -> bool {
    proxies.iter().any(|(proxy_host, proxy_port)| {
        *proxy_port == port
            && (proxy_host.eq_ignore_ascii_case(host)
                || (is_loopback_host(proxy_host) && is_loopback_host(host)))
    })
}

/// The data of a `reg query` line `    <name>    <REG_TYPE>    <data>`,
/// kept exactly (inner and trailing spaces included, only the line end
/// stripped).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn parse_reg_value_line(line: &str, name: &str) -> Option<String> {
    let rest = line.trim_start().strip_prefix(name)?;
    if !rest.starts_with(char::is_whitespace) {
        return None; // a longer value name with the same prefix
    }
    let rest = rest.trim_start();
    let kind_end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    if !rest[..kind_end].starts_with("REG_") {
        return None;
    }
    // reg.exe separates columns with four spaces.
    let data = rest[kind_end..]
        .strip_prefix("    ")
        .unwrap_or(rest[kind_end..].trim_start());
    Some(data.trim_end_matches(['\r', '\n']).to_string())
}

/// The proxy `host:port` a [`SystemProxyWriter::snapshot`] shows as active,
/// in any platform's format (`None` when the OS proxy was off).
pub(crate) fn active_proxy(saved: &Value) -> Option<(String, u16)> {
    active_proxies(saved).into_iter().next()
}

/// Every proxy `host:port` a [`SystemProxyWriter::snapshot`] shows as
/// active (all enabled services and kinds on macOS, every scheme elsewhere),
/// in the order [`active_proxy`] picks from.
pub(crate) fn active_proxies(saved: &Value) -> Vec<(String, u16)> {
    fn host_port(text: &str) -> Option<(String, u16)> {
        let text = text.trim().trim_matches('\'');
        let text = text.split("://").last().unwrap_or(text);
        let (host, port) = match text.rsplit_once(':') {
            Some((host, port)) => (host, port),
            None => text.rsplit_once(' ')?,
        };
        let port = port.trim().trim_end_matches('/').parse::<u16>().ok()?;
        let host = host.trim().trim_matches(['[', ']']);
        (!host.is_empty() && port > 0).then(|| (host.to_string(), port))
    }
    if let Some(services) = saved.get("macos").and_then(Value::as_object) {
        return services
            .values()
            .flat_map(|entry| {
                ["web", "secure", "socks"].iter().filter_map(move |kind| {
                    let proxy = &entry[*kind];
                    if !proxy["enabled"].as_bool().unwrap_or(false) {
                        return None;
                    }
                    let server = proxy["server"].as_str()?;
                    let port = proxy["port"].as_str()?.parse::<u16>().ok()?;
                    (!server.is_empty() && port > 0).then(|| (server.to_string(), port))
                })
            })
            .collect();
    }
    if let Some(windows) = saved.get("windows") {
        let enabled = windows["ProxyEnable"]
            .as_str()
            .map(|value| value.trim() != "0x0" && value.trim() != "0")
            .unwrap_or(false);
        if !enabled {
            return Vec::new();
        }
        // `host:port`, or `http=host:port;https=…;socks=…`.
        let Some(server) = windows["ProxyServer"].as_str() else {
            return Vec::new();
        };
        return server
            .split(';')
            .map(|entry| entry.split_once('=').map_or(entry, |(_, value)| value))
            .filter_map(host_port)
            .collect();
    }
    Vec::new()
}

/// Whether `host` is this machine.
pub(crate) fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// `saved` (a [`SystemProxyWriter::snapshot`]) with every proxy that points
/// at loopback `port` switched off (#536): settings that point at our own
/// endpoint are never the user's, and restoring them leaves the OS proxy on
/// a port nobody listens on. Everything else is kept as it was.
pub(crate) fn switch_off(saved: &Value, port: u16) -> Value {
    let ours = |host: &str, proxy_port: u16| proxy_port == port && is_loopback_host(host);
    let points_here = |only: &Value| {
        active_proxies(only)
            .iter()
            .any(|(host, proxy_port)| ours(host, *proxy_port))
    };
    let mut saved = saved.clone();
    if let Some(services) = saved.get_mut("macos").and_then(Value::as_object_mut) {
        for entry in services.values_mut() {
            for kind in ["web", "secure", "socks"] {
                let proxy = &mut entry[kind];
                let points_here = proxy["enabled"].as_bool().unwrap_or(false)
                    && proxy["port"]
                        .as_str()
                        .and_then(|port| port.parse::<u16>().ok())
                        .is_some_and(|proxy_port| {
                            ours(proxy["server"].as_str().unwrap_or_default(), proxy_port)
                        });
                if points_here {
                    proxy["enabled"] = Value::Bool(false);
                }
            }
        }
    } else if saved.get("windows").is_some() && points_here(&saved) {
        saved["windows"]["ProxyEnable"] = Value::from("0x0");
    }
    saved
}

/// The writer for the OS this build targets.
pub(crate) fn platform_writer() -> Arc<dyn SystemProxyWriter> {
    Arc::new(os::OsWriter)
}

#[cfg(any(target_os = "macos", windows))]
fn run(program: &str, args: &[&str]) -> Result<String, String> {
    let mut command = std::process::Command::new(program);
    command.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let output = command
        .output()
        .map_err(|error| format!("{program}: {error}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if output.status.success() && !stdout.contains("** Error") {
        Ok(stdout)
    } else {
        Err(format!(
            "{program} {}: {}{}",
            args.first().unwrap_or(&""),
            stdout.trim(),
            stderr.trim()
        ))
    }
}

// ---------------------------------------------------------------------------
// macOS
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
mod os {
    use super::{run, SystemProxyWriter, BYPASS, PRIVATE_RANGES};
    use serde_json::{json, Map, Value};

    const NETWORKSETUP: &str = "/usr/sbin/networksetup";
    /// (snapshot key, networksetup command stem)
    const KINDS: &[(&str, &str)] = &[
        ("web", "webproxy"),
        ("secure", "securewebproxy"),
        ("socks", "socksfirewallproxy"),
    ];

    pub(crate) struct OsWriter;

    fn networksetup(args: &[&str]) -> Result<String, String> {
        run(NETWORKSETUP, args).map_err(|error| {
            if error.contains("requires admin") {
                format!("ADMIN_REQUIRED: networksetup needs an administrator account ({error})")
            } else {
                error
            }
        })
    }

    /// Enabled network services (disabled ones are marked with `*`).
    pub(super) fn services(listing: &str) -> Vec<String> {
        listing
            .lines()
            .skip(1)
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('*'))
            .map(str::to_string)
            .collect()
    }

    /// `Enabled`, `Server`, `Port` from a `-get…proxy` listing.
    pub(super) fn parse_proxy(listing: &str) -> Value {
        let field = |name: &str| {
            listing
                .lines()
                .find_map(|line| line.strip_prefix(&format!("{name}:")))
                .map(|value| value.trim().to_string())
                .unwrap_or_default()
        };
        json!({
            "enabled": field("Enabled") == "Yes",
            "server": field("Server"),
            "port": field("Port"),
        })
    }

    pub(super) fn parse_bypass(listing: &str) -> Vec<String> {
        if listing.contains("There aren't any") {
            return Vec::new();
        }
        listing
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_string)
            .collect()
    }

    impl SystemProxyWriter for OsWriter {
        fn snapshot(&self) -> Result<Value, String> {
            let mut saved = Map::new();
            for service in services(&networksetup(&["-listallnetworkservices"])?) {
                let mut entry = Map::new();
                for (key, stem) in KINDS {
                    let listing = networksetup(&[&format!("-get{stem}"), &service])?;
                    entry.insert((*key).to_string(), parse_proxy(&listing));
                }
                let bypass = networksetup(&["-getproxybypassdomains", &service])?;
                entry.insert("bypass".into(), json!(parse_bypass(&bypass)));
                saved.insert(service, Value::Object(entry));
            }
            Ok(json!({ "macos": saved }))
        }

        fn apply(&self, host: &str, port: u16) -> Result<(), String> {
            let port = port.to_string();
            let mut bypass: Vec<&str> = BYPASS.to_vec();
            bypass.extend(PRIVATE_RANGES);
            for service in services(&networksetup(&["-listallnetworkservices"])?) {
                for (_, stem) in KINDS {
                    networksetup(&[&format!("-set{stem}"), &service, host, &port])?;
                    networksetup(&[&format!("-set{stem}state"), &service, "on"])?;
                }
                let mut args = vec!["-setproxybypassdomains", service.as_str()];
                args.extend(bypass.iter().copied());
                networksetup(&args)?;
            }
            Ok(())
        }

        fn restore(&self, saved: &Value) -> Result<(), String> {
            let Some(services) = saved.get("macos").and_then(Value::as_object) else {
                return Ok(());
            };
            let mut first_error = None;
            for (service, entry) in services {
                for (key, stem) in KINDS {
                    let proxy = &entry[*key];
                    let server = proxy["server"].as_str().unwrap_or_default();
                    let port = proxy["port"].as_str().unwrap_or_default();
                    let enabled = proxy["enabled"].as_bool().unwrap_or(false);
                    let mut result = Ok(String::new());
                    if !server.is_empty() && !port.is_empty() && port != "0" {
                        result = networksetup(&[&format!("-set{stem}"), service, server, port]);
                    }
                    let state = if enabled && !server.is_empty() {
                        "on"
                    } else {
                        "off"
                    };
                    let result = result
                        .and_then(|_| networksetup(&[&format!("-set{stem}state"), service, state]));
                    if let Err(error) = result {
                        first_error.get_or_insert(error);
                    }
                }
                let bypass: Vec<String> = entry["bypass"]
                    .as_array()
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|item| item.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                let mut args: Vec<&str> = vec!["-setproxybypassdomains", service];
                if bypass.is_empty() {
                    args.push("Empty");
                } else {
                    args.extend(bypass.iter().map(String::as_str));
                }
                if let Err(error) = networksetup(&args) {
                    first_error.get_or_insert(error);
                }
            }
            first_error.map_or(Ok(()), Err)
        }
    }
}

// ---------------------------------------------------------------------------
// Windows
// ---------------------------------------------------------------------------

/// The WinINet registry writes as steps, run by the Windows writer and kept
/// apart from the registry so their order is testable on any OS.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) mod wininet {
    use serde_json::Value;

    pub(crate) const ENABLE: &str = "ProxyEnable";
    pub(crate) const SERVER: &str = "ProxyServer";
    pub(crate) const OVERRIDE: &str = "ProxyOverride";

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(crate) enum Step {
        /// `reg add` of one value under `Internet Settings`.
        Set {
            name: &'static str,
            kind: &'static str,
            data: String,
        },
        /// `reg delete` of one value.
        Delete(&'static str),
        /// `InternetSetOption(SETTINGS_CHANGED)` and `(REFRESH)`.
        Notify,
    }

    fn sz(name: &'static str, data: String) -> Step {
        Step::Set {
            name,
            kind: "REG_SZ",
            data,
        }
    }

    fn dword(name: &'static str, data: &str) -> Step {
        Step::Set {
            name,
            kind: "REG_DWORD",
            data: data.to_string(),
        }
    }

    /// WinINet bypass list: loopback, `.local`, the private ranges as
    /// wildcards, and `<local>` (plain host names).
    pub(crate) fn override_list() -> String {
        let mut entries = vec![
            "localhost".to_string(),
            "127.*".to_string(),
            "[::1]".to_string(),
            "*.local".to_string(),
            "10.*".to_string(),
            "192.168.*".to_string(),
        ];
        entries.extend((16..=31).map(|octet| format!("172.{octet}.*")));
        entries.push("<local>".to_string());
        entries.join(";")
    }

    /// Points WinINet at `host:port`. The proxy is switched off before the
    /// server and bypass list change and on again only after both are
    /// ours, so it is never on with our server and the user's bypass list
    /// (or the reverse). Stops at the first failure; notifies either way.
    pub(crate) fn apply(
        host: &str,
        port: u16,
        mut exec: impl FnMut(&Step) -> Result<(), String>,
    ) -> Result<(), String> {
        // One mixed endpoint: WinINet sends HTTPS as CONNECT to it. A
        // `socks=` entry would make WinINet speak SOCKS4, so none is set.
        let steps = [
            dword(ENABLE, "0"),
            sz(SERVER, format!("{host}:{port}")),
            sz(OVERRIDE, override_list()),
            dword(ENABLE, "1"),
        ];
        let result = steps.iter().try_for_each(&mut exec);
        let notified = exec(&Step::Notify);
        result.and(notified)
    }

    /// Puts back what the snapshot saved (`{ProxyEnable, ProxyServer,
    /// ProxyOverride}`, each the `reg query` data or null when absent),
    /// mirroring [`apply`]: off first, then the server and bypass list,
    /// then the saved `ProxyEnable` (0 when it was absent), then notify.
    /// Best effort: every step is tried and the first error returned. If
    /// the server or bypass list could not be put back the proxy is left
    /// off instead of switched on over a mix of ours and theirs (the
    /// backup is kept and the restore retried at the next launch).
    pub(crate) fn restore(
        saved: &Value,
        mut exec: impl FnMut(&Step) -> Result<(), String>,
    ) -> Result<(), String> {
        let mut first_error = None;
        let mut run = |step: &Step| match exec(step) {
            Ok(()) => true,
            Err(error) => {
                first_error.get_or_insert(error);
                false
            }
        };
        run(&dword(ENABLE, "0"));
        let mut values_back = true;
        for name in [SERVER, OVERRIDE] {
            let step = match saved[name].as_str() {
                Some(data) => sz(name, data.to_string()),
                None => Step::Delete(name),
            };
            values_back &= run(&step);
        }
        if values_back {
            // `reg query` prints DWORDs as 0x…; `reg add` wants decimal.
            let enable = saved[ENABLE].as_str().map_or_else(
                || "0".to_string(),
                |data| {
                    data.strip_prefix("0x")
                        .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                        .map_or_else(|| data.to_string(), |value| value.to_string())
                },
            );
            run(&dword(ENABLE, &enable));
        }
        run(&Step::Notify);
        first_error.map_or(Ok(()), Err)
    }
}

#[cfg(windows)]
mod os {
    use super::wininet::{self, Step, ENABLE, OVERRIDE, SERVER};
    use super::{run, SystemProxyWriter};
    use serde_json::{json, Value};

    const KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings";
    const INTERNET_OPTION_REFRESH: u32 = 37;
    const INTERNET_OPTION_SETTINGS_CHANGED: u32 = 39;

    #[link(name = "wininet")]
    extern "system" {
        fn InternetSetOptionW(
            internet: *mut core::ffi::c_void,
            option: u32,
            buffer: *mut core::ffi::c_void,
            length: u32,
        ) -> i32;
    }

    pub(crate) struct OsWriter;

    /// `reg query` value data, `None` when the value is absent.
    fn query(name: &str) -> Option<String> {
        let output = run("reg", &["query", KEY, "/v", name]).ok()?;
        output
            .lines()
            .find_map(|line| super::parse_reg_value_line(line, name))
    }

    fn refresh() {
        // SAFETY: documented global notifications; null handle and buffer.
        unsafe {
            InternetSetOptionW(
                std::ptr::null_mut(),
                INTERNET_OPTION_SETTINGS_CHANGED,
                std::ptr::null_mut(),
                0,
            );
            InternetSetOptionW(
                std::ptr::null_mut(),
                INTERNET_OPTION_REFRESH,
                std::ptr::null_mut(),
                0,
            );
        }
    }

    fn exec(step: &Step) -> Result<(), String> {
        match step {
            Step::Set { name, kind, data } => run(
                "reg",
                &["add", KEY, "/v", name, "/t", kind, "/d", data, "/f"],
            )
            .map(|_| ()),
            Step::Delete(name) => run("reg", &["delete", KEY, "/v", name, "/f"]).map(|_| ()),
            Step::Notify => {
                refresh();
                Ok(())
            }
        }
    }

    impl SystemProxyWriter for OsWriter {
        fn snapshot(&self) -> Result<Value, String> {
            Ok(json!({ "windows": {
                "ProxyEnable": query(ENABLE),
                "ProxyServer": query(SERVER),
                "ProxyOverride": query(OVERRIDE),
            }}))
        }

        fn apply(&self, host: &str, port: u16) -> Result<(), String> {
            wininet::apply(host, port, exec)
        }

        fn restore(&self, saved: &Value) -> Result<(), String> {
            let Some(saved) = saved.get("windows") else {
                return Ok(());
            };
            wininet::restore(saved, exec)
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod os {
    use super::SystemProxyWriter;
    use serde_json::Value;

    pub(crate) struct OsWriter;

    impl SystemProxyWriter for OsWriter {
        fn snapshot(&self) -> Result<Value, String> {
            Err("SYSTEM_PROXY_UNSUPPORTED_OS".into())
        }
        fn apply(&self, _: &str, _: u16) -> Result<(), String> {
            Err("SYSTEM_PROXY_UNSUPPORTED_OS".into())
        }
        fn restore(&self, _: &Value) -> Result<(), String> {
            Ok(())
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Records calls instead of touching the OS.
    #[derive(Default)]
    pub(crate) struct FakeWriter {
        pub(crate) calls: Mutex<Vec<String>>,
        pub(crate) fail_apply: Mutex<Option<String>>,
        /// What `snapshot` reports as the previous settings.
        pub(crate) previous: Mutex<Option<Value>>,
        /// What the OS points at now: the last `apply` unless set here
        /// (another app took the proxy over).
        pub(crate) current: Mutex<Option<Vec<(String, u16)>>>,
        /// The OS settings as a macOS snapshot, when a test follows them
        /// through apply and restore (`snapshot` then reads them, `apply`
        /// and `restore` write them).
        pub(crate) os: Mutex<Option<Value>>,
        applied: Mutex<Option<(String, u16)>>,
        restored: Mutex<Option<Value>>,
    }

    impl FakeWriter {
        pub(crate) fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl SystemProxyWriter for FakeWriter {
        fn snapshot(&self) -> Result<Value, String> {
            self.calls.lock().unwrap().push("snapshot".into());
            if let Some(os) = self.os.lock().unwrap().clone() {
                return Ok(os);
            }
            Ok(self
                .previous
                .lock()
                .unwrap()
                .clone()
                .unwrap_or_else(|| serde_json::json!({"fake": "previous"})))
        }
        fn apply(&self, host: &str, port: u16) -> Result<(), String> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("apply {host}:{port}"));
            match self.fail_apply.lock().unwrap().clone() {
                Some(error) => Err(error),
                None => {
                    *self.applied.lock().unwrap() = Some((host.to_string(), port));
                    if let Some(os) = self.os.lock().unwrap().as_mut() {
                        for entry in os["macos"]
                            .as_object_mut()
                            .into_iter()
                            .flat_map(|services| services.values_mut())
                        {
                            for kind in ["web", "secure", "socks"] {
                                entry[kind] = serde_json::json!({
                                    "enabled": true, "server": host, "port": port.to_string()});
                            }
                        }
                    }
                    Ok(())
                }
            }
        }
        fn restore(&self, saved: &Value) -> Result<(), String> {
            self.calls.lock().unwrap().push(format!("restore {saved}"));
            *self.applied.lock().unwrap() = None;
            *self.restored.lock().unwrap() = Some(saved.clone());
            if let Some(os) = self.os.lock().unwrap().as_mut() {
                *os = saved.clone();
            }
            Ok(())
        }
        fn current_proxies(&self) -> Result<Vec<(String, u16)>, String> {
            if let Some(current) = self.current.lock().unwrap().clone() {
                return Ok(current);
            }
            if let Some(os) = self.os.lock().unwrap().as_ref() {
                return Ok(active_proxies(os));
            }
            if let Some(applied) = self.applied.lock().unwrap().clone() {
                return Ok(vec![applied]);
            }
            Ok(self
                .restored
                .lock()
                .unwrap()
                .as_ref()
                .map(active_proxies)
                .unwrap_or_default())
        }
    }

    #[test]
    fn active_proxy_is_read_from_every_format() {
        use serde_json::json;
        let macos = json!({"macos": {
            "Wi-Fi": {"web": {"enabled": false, "server": "", "port": "0"},
                      "secure": {"enabled": true, "server": "127.0.0.1", "port": "6152"},
                      "socks": {"enabled": false, "server": "", "port": "0"}, "bypass": []}}});
        assert_eq!(active_proxy(&macos), Some(("127.0.0.1".into(), 6152)));
        let windows = json!({"windows": {"ProxyEnable": "0x1",
            "ProxyServer": "http=10.0.0.5:3128;https=10.0.0.5:3128", "ProxyOverride": null}});
        assert_eq!(active_proxy(&windows), Some(("10.0.0.5".into(), 3128)));
        let windows_plain =
            json!({"windows": {"ProxyEnable": "0x1", "ProxyServer": "127.0.0.1:7890"}});
        assert_eq!(
            active_proxy(&windows_plain),
            Some(("127.0.0.1".into(), 7890))
        );
        let windows_off =
            json!({"windows": {"ProxyEnable": "0x0", "ProxyServer": "127.0.0.1:7890"}});
        assert_eq!(active_proxy(&windows_off), None);
        assert_eq!(active_proxy(&json!({"fake": "previous"})), None);
        assert!(active_proxies(&windows_off).is_empty());
        assert!(
            is_loopback_host("localhost")
                && is_loopback_host("127.0.0.1")
                && is_loopback_host("::1")
        );
        assert!(!is_loopback_host("10.0.0.5"));
    }

    #[test]
    fn every_active_proxy_is_listed_and_ours_is_recognised() {
        use serde_json::json;
        // Ours still on one service, another app's on the other.
        let macos = json!({"macos": {
            "Ethernet": {"web": {"enabled": true, "server": "127.0.0.1", "port": "6152"},
                         "secure": {"enabled": false, "server": "", "port": "0"},
                         "socks": {"enabled": false, "server": "", "port": "0"}, "bypass": []},
            "Wi-Fi": {"web": {"enabled": true, "server": "127.0.0.1", "port": "51234"},
                      "secure": {"enabled": true, "server": "127.0.0.1", "port": "51234"},
                      "socks": {"enabled": false, "server": "127.0.0.1", "port": "51234"},
                      "bypass": []}}});
        let proxies = active_proxies(&macos);
        assert_eq!(proxies.len(), 3);
        assert!(points_at(&proxies, "127.0.0.1", 51234));
        assert!(points_at(&proxies, "localhost", 6152), "any loopback name");
        assert!(!points_at(&proxies, "127.0.0.1", 7890));
        let windows = json!({"windows": {"ProxyEnable": "0x1",
            "ProxyServer": "http=127.0.0.1:6152;https=127.0.0.1:6152;socks=127.0.0.1:6153"}});
        assert!(points_at(&active_proxies(&windows), "127.0.0.1", 6153));
    }

    #[test]
    fn switch_off_turns_off_only_what_points_at_our_port() {
        use serde_json::json;
        let macos = json!({"macos": {
            "Ethernet": {"web": {"enabled": true, "server": "127.0.0.1", "port": "6152"},
                         "secure": {"enabled": true, "server": "localhost", "port": "7891"},
                         "socks": {"enabled": false, "server": "127.0.0.1", "port": "7891"},
                         "bypass": ["*.local"]},
            "Wi-Fi": {"web": {"enabled": true, "server": "10.0.0.5", "port": "7891"},
                      "secure": {"enabled": true, "server": "127.0.0.1", "port": "7891"},
                      "socks": {"enabled": true, "server": "::1", "port": "7891"},
                      "bypass": []}}});
        let off = switch_off(&macos, 7891);
        assert_eq!(
            active_proxies(&off),
            vec![("127.0.0.1".into(), 6152), ("10.0.0.5".into(), 7891)],
            "another app's port and a remote proxy stay"
        );
        assert_eq!(off["macos"]["Wi-Fi"]["secure"]["server"], "127.0.0.1");
        assert_eq!(off["macos"]["Ethernet"]["bypass"], json!(["*.local"]));
        assert_eq!(switch_off(&macos, 9999), macos);

        let windows = json!({"windows": {"ProxyEnable": "0x1",
            "ProxyServer": "127.0.0.1:7891", "ProxyOverride": "<local>"}});
        let off = switch_off(&windows, 7891);
        assert_eq!(off["windows"]["ProxyEnable"], "0x0");
        assert_eq!(off["windows"]["ProxyServer"], "127.0.0.1:7891");
        assert_eq!(switch_off(&windows, 6152), windows);

        assert_eq!(
            switch_off(&json!({"fake": "previous"}), 7891),
            json!({"fake": "previous"})
        );
    }

    #[test]
    fn reg_query_values_keep_their_spacing() {
        let line = "    ProxyOverride    REG_SZ    localhost;  <local>  \r";
        assert_eq!(
            parse_reg_value_line(line, "ProxyOverride").as_deref(),
            Some("localhost;  <local>  ")
        );
        assert_eq!(
            parse_reg_value_line("    ProxyEnable    REG_DWORD    0x1", "ProxyEnable").as_deref(),
            Some("0x1")
        );
        assert_eq!(
            parse_reg_value_line("    ProxyServer    REG_SZ    ", "ProxyServer").as_deref(),
            Some("")
        );
        assert_eq!(
            parse_reg_value_line("    ProxyEnableX    REG_SZ    1", "ProxyEnable"),
            None
        );
        assert_eq!(
            parse_reg_value_line(r"HKEY_CURRENT_USER\Software\…", "ProxyEnable"),
            None
        );
    }

    /// Runs `steps` through a recording executor that fails the steps
    /// matching `fail`, and returns what it saw in a compact form.
    fn wininet_trace(
        fail: &[&str],
        body: impl FnOnce(&mut dyn FnMut(&wininet::Step) -> Result<(), String>) -> Result<(), String>,
    ) -> (Vec<String>, Result<(), String>) {
        let mut seen = Vec::new();
        let result = body(&mut |step| {
            let line = match step {
                wininet::Step::Set { name, kind, data } => format!("set {name} {kind} {data}"),
                wininet::Step::Delete(name) => format!("delete {name}"),
                wininet::Step::Notify => "notify".to_string(),
            };
            let failed = fail.iter().any(|prefix| line.starts_with(prefix));
            seen.push(line.clone());
            if failed {
                Err(format!("failed: {line}"))
            } else {
                Ok(())
            }
        });
        (seen, result)
    }

    #[test]
    fn wininet_apply_switches_off_before_rewriting() {
        let bypass = wininet::override_list();
        let (seen, result) = wininet_trace(&[], |exec| wininet::apply("127.0.0.1", 7891, exec));
        assert_eq!(result, Ok(()));
        assert_eq!(
            seen,
            vec![
                "set ProxyEnable REG_DWORD 0".to_string(),
                "set ProxyServer REG_SZ 127.0.0.1:7891".to_string(),
                format!("set ProxyOverride REG_SZ {bypass}"),
                "set ProxyEnable REG_DWORD 1".to_string(),
                "notify".to_string(),
            ]
        );
        assert!(bypass.starts_with("localhost;127.*;[::1];*.local;10.*;192.168.*;172.16.*;"));
        assert!(bypass.ends_with(";172.31.*;<local>"));
    }

    #[test]
    fn wininet_apply_stops_at_a_failure_and_still_notifies() {
        let (seen, result) = wininet_trace(&["set ProxyOverride"], |exec| {
            wininet::apply("127.0.0.1", 7891, exec)
        });
        assert!(result.unwrap_err().contains("ProxyOverride"));
        assert_eq!(seen.len(), 4);
        assert_eq!(seen[0], "set ProxyEnable REG_DWORD 0");
        assert!(seen[2].starts_with("set ProxyOverride"));
        assert_eq!(
            seen[3], "notify",
            "never switched on over a partial rewrite"
        );
    }

    #[test]
    fn wininet_restore_is_symmetric() {
        let saved = serde_json::json!({
            "ProxyEnable": "0x1",
            "ProxyServer": "corp:8080",
            "ProxyOverride": "*.corp;  <local>  ",
        });
        let (seen, result) = wininet_trace(&[], |exec| wininet::restore(&saved, exec));
        assert_eq!(result, Ok(()));
        assert_eq!(
            seen,
            vec![
                "set ProxyEnable REG_DWORD 0",
                "set ProxyServer REG_SZ corp:8080",
                "set ProxyOverride REG_SZ *.corp;  <local>  ",
                "set ProxyEnable REG_DWORD 1",
                "notify",
            ]
        );
    }

    #[test]
    fn wininet_restore_deletes_absent_values() {
        let saved = serde_json::json!({
            "ProxyEnable": null,
            "ProxyServer": null,
            "ProxyOverride": null,
        });
        let (seen, result) = wininet_trace(&[], |exec| wininet::restore(&saved, exec));
        assert_eq!(result, Ok(()));
        assert_eq!(
            seen,
            vec![
                "set ProxyEnable REG_DWORD 0",
                "delete ProxyServer",
                "delete ProxyOverride",
                "set ProxyEnable REG_DWORD 0",
                "notify",
            ]
        );
    }

    #[test]
    fn wininet_restore_keeps_the_proxy_off_over_a_mix() {
        let saved = serde_json::json!({
            "ProxyEnable": "0x1",
            "ProxyServer": "corp:8080",
            "ProxyOverride": "<local>",
        });
        let (seen, result) =
            wininet_trace(&["set ProxyServer"], |exec| wininet::restore(&saved, exec));
        assert!(result.unwrap_err().contains("ProxyServer"));
        assert_eq!(
            seen,
            vec![
                "set ProxyEnable REG_DWORD 0",
                "set ProxyServer REG_SZ corp:8080",
                "set ProxyOverride REG_SZ <local>",
                "notify",
            ]
        );
        // A failed switch-off does not stop the rest.
        let (seen, result) = wininet_trace(&["set ProxyEnable REG_DWORD 0"], |exec| {
            wininet::restore(&saved, exec)
        });
        assert!(result.is_err());
        assert_eq!(seen.len(), 5);
        assert_eq!(seen[3], "set ProxyEnable REG_DWORD 1");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_listings_parse() {
        let services = os::services(
            "An asterisk (*) denotes that a network service is disabled.\nWi-Fi\n*Bluetooth PAN\nUSB 10/100/1000 LAN\n",
        );
        assert_eq!(services, vec!["Wi-Fi", "USB 10/100/1000 LAN"]);
        let proxy = os::parse_proxy(
            "Enabled: Yes\nServer: 10.0.0.2\nPort: 3128\nAuthenticated Proxy Enabled: 0\n",
        );
        assert_eq!(
            proxy,
            serde_json::json!({"enabled": true, "server": "10.0.0.2", "port": "3128"})
        );
        assert!(os::parse_bypass("There aren't any bypass domains set on Wi-Fi.\n").is_empty());
        assert_eq!(
            os::parse_bypass("*.local\n169.254/16\n"),
            vec!["*.local", "169.254/16"]
        );
    }
}
