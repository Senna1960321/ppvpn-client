//! Windows Push Notification Services (WNS) channel lifecycle.
//!
//! On Windows 10 2004+ with an External-Location Sparse MSIX identity, the app
//! requests an OS-managed WNS channel URI at launch and hands it to
//! [`Client::set_push_token`]. On stripped/LTSC systems, portable runs without
//! package identity, or environments where `wpnservice` is disabled or WNS is
//! unreachable, this module logs a single diagnostic notice and exits cleanly
//! with zero background polling.

#[cfg(any(windows, test))]
use std::path::Path;
use std::sync::Arc;
#[cfg(any(windows, test))]
use std::time::Duration;

use ppvpn_client::Client;

/// Allowed official Microsoft WNS channel URI host suffixes.
#[cfg(any(windows, test))]
const WNS_HOST_SUFFIXES: &[&str] = &[".notify.windows.com", ".wns.windows.com"];

/// Seconds between Windows FILETIME epoch (1601-01-01) and Unix epoch (1970-01-01),
/// expressed in 100-nanosecond ticks.
#[cfg(any(windows, test))]
const WINDOWS_TO_UNIX_EPOCH_TICKS: i64 = 116_444_736_000_000_000;
#[cfg(any(windows, test))]
const TICKS_PER_SECOND: i64 = 10_000_000;

/// Refresh a long-lived WNS channel 24 hours before its OS expiration.
#[cfg(any(windows, test))]
const RENEWAL_LEAD_SECS: i64 = 24 * 60 * 60;
/// Lower bound on renewal wait so a near-term expiration never spins.
#[cfg(any(windows, test))]
const MIN_RENEWAL_WAIT_SECS: i64 = 60 * 60;

/// Legacy self-hosted push-agent files cleaned up once on Windows upgrade.
#[cfg(any(windows, test))]
const LEGACY_AGENT_FILES: &[&str] = &[
    "push-agent.json",
    "push-agent-cursor.json",
    "push-agent-shown.json",
];

/// Starts the Windows WNS channel worker once when the client is created.
pub(crate) fn start(client: &Arc<Client>, data_dir: &str) {
    #[cfg(windows)]
    win::start(client.clone(), data_dir.to_string());
    #[cfg(not(windows))]
    let _ = (client, data_dir);
}

/// Validates that `uri` is an official Microsoft WNS channel URI before
/// persisting or submitting it to the backend:
/// - exact lowercase `https://` scheme
/// - no userinfo, no fragment, no whitespace/control characters
/// - default port only (omit or explicit `:443`)
/// - lowercase hostname ending in `.notify.windows.com` or `.wns.windows.com`
///   with a non-empty subdomain label.
#[cfg(any(windows, test))]
pub(crate) fn validate_wns_channel_uri(uri: &str) -> Result<&str, &'static str> {
    if uri.is_empty() || uri.trim() != uri {
        return Err("empty or padded URI");
    }
    if uri
        .bytes()
        .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err("control or whitespace character in URI");
    }
    if uri.contains('#') {
        return Err("fragment not allowed");
    }
    let Some(rest) = uri.strip_prefix("https://") else {
        return Err("scheme must be https");
    };
    let authority = rest.split(['/', '?']).next().unwrap_or("");
    if authority.is_empty() {
        return Err("missing host");
    }
    if authority.contains('@') {
        return Err("userinfo not allowed");
    }
    let host = match authority.split_once(':') {
        Some((host, port)) => {
            if port != "443" {
                return Err("non-443 port not allowed");
            }
            host
        }
        None => authority,
    };
    if host.is_empty()
        || !host.is_ascii()
        || host.starts_with('.')
        || host.ends_with('.')
        || host.contains("..")
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    {
        return Err("invalid host syntax");
    }
    let lower = host.to_ascii_lowercase();
    let allowed = WNS_HOST_SUFFIXES.iter().any(|suffix| {
        lower
            .strip_suffix(suffix)
            .is_some_and(|prefix| !prefix.is_empty() && !prefix.ends_with('.'))
    });
    if !allowed {
        return Err("host outside WNS allowlist");
    }
    Ok(uri)
}

/// Computes the passive sleep duration until a WNS channel should be refreshed
/// before `expiration_windows_ticks` (Windows `DateTime.UniversalTime`).
/// Returns `None` when the timestamp is already in the past or invalid.
#[cfg(any(windows, test))]
pub(crate) fn renewal_delay(now_unix_secs: i64, expiration_windows_ticks: i64) -> Option<Duration> {
    if expiration_windows_ticks <= WINDOWS_TO_UNIX_EPOCH_TICKS {
        return None;
    }
    let exp_unix_secs = (expiration_windows_ticks - WINDOWS_TO_UNIX_EPOCH_TICKS) / TICKS_PER_SECOND;
    let remaining = exp_unix_secs.checked_sub(now_unix_secs)?;
    if remaining <= 0 {
        return None;
    }
    let wait_secs = (remaining - RENEWAL_LEAD_SECS).max(MIN_RENEWAL_WAIT_SECS);
    Some(Duration::from_secs(wait_secs as u64))
}

/// Removes legacy self-hosted push-agent files while keeping `installation.json`
/// and `push-token.json` intact.
#[cfg(any(windows, test))]
pub(crate) fn remove_legacy_agent_files(data_dir: &str) {
    for name in LEGACY_AGENT_FILES {
        let path = Path::new(data_dir).join(name);
        match std::fs::remove_file(&path) {
            Ok(()) => tracing::info!("wns: removed legacy {}", path.display()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => tracing::warn!("wns: remove {}: {error}", path.display()),
        }
    }
}

#[cfg(windows)]
mod win {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::sync::Arc;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use ppvpn_client::Client;
    use windows::Networking::PushNotifications::PushNotificationChannelManager;
    use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};
    use windows_sys::Win32::Foundation::{
        ERROR_FILE_NOT_FOUND, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS,
    };
    use windows_sys::Win32::Storage::Packaging::Appx::GetCurrentPackageFullName;
    use windows_sys::Win32::System::Registry::{RegDeleteKeyValueW, HKEY_CURRENT_USER};

    use super::{remove_legacy_agent_files, renewal_delay, validate_wns_channel_uri};

    const CHANNEL_TIMEOUT: Duration = Duration::from_secs(15);
    const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const LEGACY_RUN_VALUE: &str = "PPVPNPushAgent";

    pub(super) fn start(client: Arc<Client>, data_dir: String) {
        let spawned = std::thread::Builder::new()
            .name("ppvpn-wns".into())
            .spawn(move || run(client, &data_dir));
        if let Err(error) = spawned {
            tracing::warn!(%error, "wns: worker thread not started");
        }
    }

    fn run(client: Arc<Client>, data_dir: &str) {
        remove_legacy_agent_files(data_dir);
        remove_legacy_run_value();

        // Test runs (PPVPN_FLUTTER_HOME) and unpackaged portable dev runs have
        // no Sparse MSIX package identity; degrade silently with zero polling.
        if crate::dirs::home_override().is_some() {
            return;
        }
        if let Err(code) = check_package_identity() {
            tracing::info!(
                "wns: no package identity (code {code}); skipping WNS registration and using foreground inbox sync"
            );
            return;
        }

        // SAFETY: balanced with RoUninitialize before this thread exits.
        let init = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
        let initialized = init.is_ok();
        if let Err(error) = init {
            tracing::info!("wns: WinRT unavailable ({error}); using foreground inbox sync");
            return;
        }

        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
        {
            Ok(runtime) => runtime,
            Err(error) => {
                tracing::warn!(%error, "wns: runtime unavailable");
                if initialized {
                    unsafe { RoUninitialize() };
                }
                return;
            }
        };

        runtime.block_on(async move {
            loop {
                let (uri, expiration_ticks) = match request_channel().await {
                    Ok(channel) => channel,
                    Err(reason) => {
                        tracing::info!(
                            "wns: channel unavailable ({reason}); using foreground inbox sync without background polling"
                        );
                        return;
                    }
                };
                match validate_wns_channel_uri(&uri) {
                    Ok(_) => client.set_push_token(uri, None),
                    Err(reason) => {
                        tracing::warn!("wns: rejected channel URI ({reason})");
                        return;
                    }
                }
                let now_unix = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0);
                let Some(delay) = renewal_delay(now_unix, expiration_ticks) else {
                    return;
                };
                tokio::time::sleep(delay).await;
            }
        });

        if initialized {
            // SAFETY: matches RoInitialize on this thread.
            unsafe { RoUninitialize() };
        }
    }

    async fn request_channel() -> Result<(String, i64), String> {
        let op = PushNotificationChannelManager::CreatePushNotificationChannelForApplicationAsync()
            .map_err(|error| format!("create channel failed: {error}"))?;
        let deadline = tokio::time::Instant::now() + CHANNEL_TIMEOUT;
        loop {
            let status = op
                .Status()
                .map_err(|error| format!("query channel status failed: {error}"))?;
            // WinRT Windows.Foundation.AsyncStatus: 0 = Started.
            if status.0 != 0 {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                let _ = op.Cancel();
                return Err(format!("timed out after {}s", CHANNEL_TIMEOUT.as_secs()));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let channel = op
            .GetResults()
            .map_err(|error| format!("WinRT error: {error}"))?;
        let uri = channel
            .Uri()
            .map_err(|error| format!("read URI failed: {error}"))?
            .to_string();
        let expiration = channel
            .ExpirationTime()
            .map_err(|error| format!("read expiration failed: {error}"))?
            .UniversalTime;
        Ok((uri, expiration))
    }

    fn check_package_identity() -> Result<(), u32> {
        let mut len = 0u32;
        // SAFETY: null buffer with zero length queries the required buffer size.
        let code = unsafe { GetCurrentPackageFullName(&mut len, std::ptr::null_mut()) };
        if code == ERROR_INSUFFICIENT_BUFFER || code == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(code)
        }
    }

    fn remove_legacy_run_value() {
        let key = wide(RUN_KEY);
        let value = wide(LEGACY_RUN_VALUE);
        // SAFETY: NUL-terminated UTF-16 strings.
        let status = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), value.as_ptr()) };
        if status != ERROR_SUCCESS && status != ERROR_FILE_NOT_FOUND {
            tracing::warn!(
                "wns: remove legacy Run value failed: {}",
                std::io::Error::from_raw_os_error(status as i32)
            );
        }
    }

    fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
        text.as_ref().encode_wide().chain(Some(0)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_official_wns_channel_uris() {
        for uri in [
            "https://dm3p.notify.windows.com/?token=AwYAAABtest",
            "https://hk2.notify.windows.com:443/?token=abc_123-456",
            "https://sin.wns.windows.com/?token=xyz",
            "https://a.b.wns.windows.com/channel?token=1",
            "https://DM3P.NOTIFY.WINDOWS.COM/?token=upper",
        ] {
            assert_eq!(validate_wns_channel_uri(uri), Ok(uri), "uri={uri}");
        }
    }

    #[test]
    fn rejects_invalid_or_untrusted_wns_uris() {
        for uri in [
            "",
            " https://dm3p.notify.windows.com/?token=1",
            "http://dm3p.notify.windows.com/?token=1",
            "https://notify.windows.com/?token=1",
            "https://wns.windows.com/?token=1",
            "https://evilnotify.windows.com/?token=1",
            "https://dm3p.notify.windows.com.evil.example/?token=1",
            "https://user@dm3p.notify.windows.com/?token=1",
            "https://dm3p.notify.windows.com:8443/?token=1",
            "https://dm3p.notify.windows.com/?token=1#frag",
            "https://..notify.windows.com/?token=1",
            "https://dm3p.notify.windows.com/?token=1\n",
        ] {
            assert!(
                validate_wns_channel_uri(uri).is_err(),
                "must reject uri={uri}"
            );
        }
    }

    #[test]
    fn renewal_delay_schedules_before_expiration_and_bounds_minimum() {
        let now = 1_800_000_000i64;
        let to_ticks = |unix: i64| WINDOWS_TO_UNIX_EPOCH_TICKS + unix * TICKS_PER_SECOND;

        // 30 days out -> renew at 29 days.
        assert_eq!(
            renewal_delay(now, to_ticks(now + 30 * 86_400)),
            Some(Duration::from_secs(29 * 86_400))
        );
        // 2 hours out -> clamped to 1 hour minimum (no spin).
        assert_eq!(
            renewal_delay(now, to_ticks(now + 2 * 3_600)),
            Some(Duration::from_secs(3_600))
        );
        // Already expired or invalid -> None.
        assert_eq!(renewal_delay(now, to_ticks(now)), None);
        assert_eq!(renewal_delay(now, 0), None);
    }

    #[test]
    fn legacy_cleanup_removes_agent_files_and_keeps_install_and_token() {
        let dir = std::env::temp_dir().join(format!("ppvpn-wns-cleanup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for name in [
            "push-agent.json",
            "push-agent-cursor.json",
            "push-agent-shown.json",
            "installation.json",
            "push-token.json",
        ] {
            std::fs::write(dir.join(name), b"{}").unwrap();
        }
        remove_legacy_agent_files(dir.to_str().unwrap());
        assert!(!dir.join("push-agent.json").exists());
        assert!(!dir.join("push-agent-cursor.json").exists());
        assert!(!dir.join("push-agent-shown.json").exists());
        assert!(dir.join("installation.json").exists());
        assert!(dir.join("push-token.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
