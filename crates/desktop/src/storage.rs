//! Names of what the crate stores in `ClientConfig::data_dir`.
//!
//! Crate-owned entries: `client-settings.json`, `enhanced-connection.json`,
//! `entry-route-cache.json`, `ppvpn-core/` (standard-core state),
//! `installation.json`, `push-agent.json`, `push-agent-cursor.json`,
//! `push-agent.heartbeat`, `saved-profile.json`, `selection.json`,
//! `system-proxy-backup.json`. `settings.json`, `config.json`, `state.json`
//! and similar belong to the apps.

/// Connection mode, routing mode, and other crate settings.
pub(crate) const CLIENT_SETTINGS_FILE: &str = "client-settings.json";
/// Enhanced-mode connection state.
pub(crate) const ENHANCED_STATE_FILE: &str = "enhanced-connection.json";
/// Cached route dispatch plan per `(api_base, team_id)` ([`crate::route_dispatch_cache`]).
pub(crate) const ENTRY_ROUTE_CACHE_FILE: &str = "entry-route-cache.json";
/// The last profile a core accepted ([`crate::saved_profile`]).
pub(crate) const SAVED_PROFILE_FILE: &str = "saved-profile.json";
/// Standard-core runtime directory.
pub(crate) const CORE_DIR: &str = "ppvpn-core";
