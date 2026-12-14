//! End-to-end test switch: `PPVPN_TEST_TRUST_LOCAL_BACKEND=1` lets a debug or
//! CI test build talk to a local mock backend. Shipping release builds ignore
//! it at compile time. It applies only when the configured API base is a
//! loopback host (`127.0.0.1`, `::1`, `localhost`); then, and only then:
//!
//! - plain `http` is allowed (and a self-signed certificate on `https`);
//! - the backend's own loopback verification URL is trusted;
//! - the device-code minimum length is relaxed.
//!
//! Non-loopback hosts are never relaxed, whatever the variable says.

/// The opt-in environment variable.
pub(crate) const ENV: &str = "PPVPN_TEST_TRUST_LOCAL_BACKEND";

const fn option_eq(value: Option<&str>, expected: &[u8]) -> bool {
    let Some(s) = value else {
        return false;
    };
    let bytes = s.as_bytes();
    if bytes.len() != expected.len() {
        return false;
    }
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != expected[i] {
            return false;
        }
        i += 1;
    }
    true
}

const fn eval_test_env_allowed(
    release_channel: Option<&str>,
    debug_assertions: bool,
    explicit_test_env: Option<&str>,
    github_workflow: Option<&str>,
) -> bool {
    let is_release_channel = match release_channel {
        Some(ch) => !ch.is_empty(),
        None => false,
    };
    let opt_in = option_eq(explicit_test_env, b"1") || option_eq(github_workflow, b"ci");
    !is_release_channel && (debug_assertions || opt_in)
}

pub(crate) const TEST_ENV_ALLOWED: bool = eval_test_env_allowed(
    option_env!("PPVPN_RELEASE_CHANNEL"),
    cfg!(debug_assertions),
    option_env!("PPVPN_FLUTTER_TEST_ENV"),
    option_env!("GITHUB_WORKFLOW"),
);

/// Whether legacy `api_base: None` credential seeds may be restored against a
/// loopback test backend (`smoke-installer.ps1`, `linux_enhanced.sh`, unit tests).
pub(crate) const fn loopback_legacy_seed_allowed() -> bool {
    eval_test_env_allowed(
        option_env!("PPVPN_RELEASE_CHANNEL"),
        cfg!(test),
        option_env!("PPVPN_FLUTTER_TEST_ENV"),
        option_env!("GITHUB_WORKFLOW"),
    )
}

/// The variable is set to `1` in a build that permits test switches.
pub(crate) fn env_enabled() -> bool {
    TEST_ENV_ALLOWED && std::env::var(ENV).is_ok_and(|value| value.trim() == "1")
}

/// Logs once per client when the switch is set.
pub(crate) fn log_startup(base: &str) {
    if !env_enabled() {
        return;
    }
    if ppvpn_account::api::is_loopback_base(base) {
        tracing::warn!(
            "{ENV}=1: TEST MODE - trusting the local backend {base} (http, self-signed TLS, loopback verification URL, short device codes)"
        );
    } else {
        tracing::warn!("{ENV}=1 ignored: the API base is not a loopback host");
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_loopback_hosts_with_the_switch_are_trusted() {
        let trusted = |enabled: bool, base: &str| {
            crate::api::client_api_with_test_mode(base, enabled).trusts_local_backend()
        };
        for base in [
            "http://127.0.0.1:8080",
            "https://127.0.0.1",
            "http://[::1]:9000/api",
            "http://localhost:3000",
            "http://LOCALHOST",
        ] {
            assert!(trusted(true, base), "{base}");
            assert!(!trusted(false, base), "unset: {base}");
        }
        for base in [
            "https://www.example.com",
            "http://staging.example.com",
            "http://192.0.2.10:8080",
            "http://127.0.0.1.nip.io",
            "http://localhost.example.com",
            "not a url",
        ] {
            assert!(!trusted(true, base), "{base}");
        }
    }

    #[test]
    fn release_channels_and_default_release_builds_disable_test_env() {
        use super::eval_test_env_allowed;
        // Shipping release channels lock out every test switch even if a flag is set.
        assert!(!eval_test_env_allowed(
            Some("stable"),
            false,
            Some("1"),
            Some("ci")
        ));
        assert!(!eval_test_env_allowed(
            Some("dev"),
            true,
            Some("1"),
            Some("ci")
        ));
        // release.yml (`GITHUB_WORKFLOW=release`) and default `--release` builds are locked.
        assert!(!eval_test_env_allowed(None, false, None, Some("release")));
        assert!(!eval_test_env_allowed(Some(""), false, None, None));
        // Debug builds, explicit `PPVPN_FLUTTER_TEST_ENV=1`, and `ci.yml` non-channel builds allow it.
        assert!(eval_test_env_allowed(None, true, None, None));
        assert!(eval_test_env_allowed(Some(""), false, Some("1"), None));
        assert!(eval_test_env_allowed(None, false, None, Some("ci")));
    }
}
