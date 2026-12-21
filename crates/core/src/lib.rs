//! The Rust ppvpn-core (#214): a library hosts link and run in process. Its
//! public API and semantics are the contract in docs/host-integration.md;
//! every public change goes with that document in the same PR.
//!
//! Entry point: [`Engine`]. Values are serialisable (serde) for the future
//! FFI; enums and structs are `non_exhaustive` and only grow.

pub mod config;
mod engine;
pub mod error;
pub mod event;
mod fdlimit;
mod hostipv6;
pub(crate) mod localdns;
mod localproxy;
mod logfmt;
pub mod mobile;
mod probe;
pub(crate) mod profile;
pub mod request;
pub mod route_failover;
mod rulesets;
mod runtime;
mod state_dir;
pub mod status;
mod tls;
mod translate;
mod tunrules;
pub mod types;

pub use config::{
    EngineConfig, LocalProxyConfig, LogConfig, LogLevel, LogSink, Platform, Role, SocketProtect,
    TunConfig,
};
pub use engine::{tracing_layer, Engine, LOCAL_PROXY_CONTRACT_VERSION};
pub use error::{codes, Error};
pub use event::{Event, EventItem, EventKind, EventReceiver, LogReceiver};
pub use mobile::{bind_ios_socket, tun_settings, NetworkKind, NetworkState, TunSettings};
pub use request::{
    ApplyRequest, ApplyResult, ClearedPin, Pin, PinClearReason, RouteFailoverPolicy, RoutingMode,
    SwitchKind,
};
pub use route_failover::RouteTelemetrySample;
pub use status::{
    CredentialsResetReason, DegradedReason, EngineState, FatalReason, IngressHealth, IngressStatus,
    LocalProxyStatus, NodeStatus, RuleSetStatus, Status, SystemProxyStatus, TunRouting,
};
pub use types::{
    AvailabilityResult, Connection, EntranceResult, IngressInfo, IngressProbeResult, Leftover,
    LeftoverKind, LocalProxyCredential, LocalProxyKind, LocalProxyMetadata, NodeInfo,
    ProbeAvailabilityRequest, ProbeEntrancesRequest, ProbeMethod, ShutdownReport, Traffic,
    VersionInfo,
};

/// Unstable: for this crate's own tests and `ppvpn-core-lab` only. Hosts
/// must not use it; it changes in any release without notice. The public
/// API is [`Engine`] and the value types above (docs/host-integration.md).
#[doc(hidden)]
pub mod internal {
    use chrono::{DateTime, Utc};

    pub use crate::profile::{Profile, SUPPORTED_PROTOCOLS};
    use crate::{ApplyRequest, Error};

    /// What `apply` checks before it changes anything (the contract golden).
    pub fn validate_request(request: &ApplyRequest, now: DateTime<Utc>) -> Result<Profile, Error> {
        crate::request::validate_request(request, now)
    }

    /// An Engine on an in-memory runtime that runs nothing: the contract
    /// golden drives lifecycle, selection and pins on it without sail. Only
    /// with the `testing` feature (tests), never in a host's build.
    #[cfg(feature = "testing")]
    pub fn engine_on_fake_runtime(config: crate::EngineConfig) -> crate::Engine {
        crate::Engine::with_runtime(
            config,
            std::sync::Arc::new(crate::runtime::fake::FakeRuntime::default()),
        )
    }
}

/// Whether a sail runtime with this id runs in this process. Here so that
/// the shell links sail (and CI builds and caches it, BoringSSL included).
pub fn sail_runtime_running(id: sail::RuntimeId) -> bool {
    sail::is_running(id)
}

// Linux: as golden_routing_tests, whose helpers they share.
#[cfg(all(test, target_os = "linux"))]
mod parity_sail_tests;

// Linux: the outbounds bound to loopback fail their dials at once.
#[cfg(all(test, target_os = "linux"))]
mod golden_routing_tests;
#[cfg(all(test, target_os = "linux"))]
mod local_proxy_routing_tests;

#[cfg(test)]
mod tests {
    #[test]
    fn no_sail_runtime_runs_by_itself() {
        assert!(!super::sail_runtime_running(0));
    }
}
