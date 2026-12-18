//! The apply request and its validation (docs/host-integration.md, 4.1).
//! `validate_request` is everything `apply` checks before it touches the
//! running instance; it needs no instance and no network.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::error::{codes, Error};
use crate::profile::{self, Profile};

/// Which profile rules apply.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum RoutingMode {
    /// Every profile rule and the profile's final action.
    #[default]
    Rules,
    /// Only the baseline rules; the final action proxies the selected node.
    Global,
}

impl RoutingMode {
    /// Reads a host-supplied mode: empty means rules.
    pub fn parse(value: &str) -> Result<Self, Error> {
        match value {
            "" | "rules" => Ok(Self::Rules),
            "global" => Ok(Self::Global),
            _ => Err(Error::invalid(
                codes::ROUTING_MODE_INVALID,
                "routing_mode",
                "routing_mode must be rules or global",
            )),
        }
    }
}

/// A host-persisted ingress pin.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Pin {
    pub node_id: String,
    pub endpoint_key: String,
}

impl Pin {
    pub fn new(node_id: impl Into<String>, endpoint_key: impl Into<String>) -> Self {
        Self {
            node_id: node_id.into(),
            endpoint_key: endpoint_key.into(),
        }
    }
}

/// Soft degradation detection and failover hysteresis thresholds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteFailoverPolicy {
    #[serde(default = "default_min_dwell_seconds")]
    pub min_dwell_seconds: u64,
    #[serde(default = "default_recovery_hysteresis_seconds")]
    pub recovery_hysteresis_seconds: u64,
    #[serde(default = "default_handshake_timeout_ms")]
    pub handshake_timeout_ms: u64,
    #[serde(default = "default_stall_window_seconds")]
    pub stall_window_seconds: u64,
    #[serde(default = "default_stall_min_bps")]
    pub stall_min_bps: u64,
    /// Per-endpoint RTT threshold in milliseconds (`endpoint_key -> threshold_ms`).
    #[serde(default)]
    pub entry_latency_thresholds_ms: HashMap<String, u32>,
}

const fn default_min_dwell_seconds() -> u64 {
    90
}

const fn default_recovery_hysteresis_seconds() -> u64 {
    180
}

const fn default_handshake_timeout_ms() -> u64 {
    2500
}

const fn default_stall_window_seconds() -> u64 {
    15
}

const fn default_stall_min_bps() -> u64 {
    65_536
}

/// Default RTT threshold (ms) when a policy does not specify one for an endpoint.
pub const DEFAULT_ENTRY_LATENCY_THRESHOLD_MS: u32 = 200;

impl Default for RouteFailoverPolicy {
    fn default() -> Self {
        Self {
            min_dwell_seconds: default_min_dwell_seconds(),
            recovery_hysteresis_seconds: default_recovery_hysteresis_seconds(),
            handshake_timeout_ms: default_handshake_timeout_ms(),
            stall_window_seconds: default_stall_window_seconds(),
            stall_min_bps: default_stall_min_bps(),
            entry_latency_thresholds_ms: HashMap::new(),
        }
    }
}

impl RouteFailoverPolicy {
    /// Returns a normalized policy replacing any zero thresholds with safe defaults.
    pub fn normalized(&self) -> Self {
        Self {
            min_dwell_seconds: if self.min_dwell_seconds == 0 {
                default_min_dwell_seconds()
            } else {
                self.min_dwell_seconds
            },
            recovery_hysteresis_seconds: if self.recovery_hysteresis_seconds == 0 {
                default_recovery_hysteresis_seconds()
            } else {
                self.recovery_hysteresis_seconds
            },
            handshake_timeout_ms: if self.handshake_timeout_ms == 0 {
                default_handshake_timeout_ms()
            } else {
                self.handshake_timeout_ms
            },
            stall_window_seconds: if self.stall_window_seconds == 0 {
                default_stall_window_seconds()
            } else {
                self.stall_window_seconds
            },
            stall_min_bps: if self.stall_min_bps == 0 {
                default_stall_min_bps()
            } else {
                self.stall_min_bps
            },
            entry_latency_thresholds_ms: self.entry_latency_thresholds_ms.clone(),
        }
    }

    /// RTT threshold (ms) for `endpoint_key`, falling back to the safe default.
    pub fn latency_threshold_ms(&self, endpoint_key: &str) -> u32 {
        self.entry_latency_thresholds_ms
            .get(endpoint_key)
            .copied()
            .filter(|ms| *ms > 0)
            .unwrap_or(DEFAULT_ENTRY_LATENCY_THRESHOLD_MS)
    }
}

/// What `apply` takes: the raw profile and the host-persisted state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ApplyRequest {
    /// The profile JSON as fetched; unknown fields are ignored.
    #[serde(with = "serde_bytes_as_json")]
    pub profile: Vec<u8>,
    /// Default `rules`.
    #[serde(default)]
    pub routing_mode: RoutingMode,
    /// `None` (the default): the profile's `default_node_id`.
    #[serde(default)]
    pub selected_node_id: Option<String>,
    /// Default none.
    #[serde(default)]
    pub pins: Vec<Pin>,
    /// Optional per-node ingress failover order (`node_id -> endpoint_key[]`).
    /// Unlisted ingresses keep their profile order behind listed ones; manual
    /// `pins` still take precedence. Default empty (profile order unchanged).
    #[serde(default)]
    pub ingress_order: HashMap<String, Vec<String>>,
    /// Optional soft-degradation failover policy supplied by route dispatch.
    /// When absent, the engine uses safe defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_failover_policy: Option<RouteFailoverPolicy>,
    /// The hosts rule sets may be downloaded from (the API the profile came
    /// from). Default none: nothing is downloaded, only verified cached
    /// copies are used (`RULE_SET_HOST_NOT_PINNED`); when given, every rule
    /// set URL of the profile must be on one of them.
    #[serde(default)]
    pub allowed_rule_set_hosts: Vec<String>,
}

impl ApplyRequest {
    pub fn new(profile: impl Into<Vec<u8>>) -> Self {
        Self {
            profile: profile.into(),
            ..Self::default()
        }
    }
    pub fn with_routing_mode(mut self, routing_mode: RoutingMode) -> Self {
        self.routing_mode = routing_mode;
        self
    }
    pub fn with_selected_node_id(mut self, node_id: impl Into<String>) -> Self {
        self.selected_node_id = Some(node_id.into());
        self
    }
    pub fn with_pins(mut self, pins: Vec<Pin>) -> Self {
        self.pins = pins;
        self
    }
    pub fn with_ingress_order(mut self, ingress_order: HashMap<String, Vec<String>>) -> Self {
        self.ingress_order = ingress_order;
        self
    }
    pub fn with_route_failover_policy(mut self, policy: RouteFailoverPolicy) -> Self {
        self.route_failover_policy = Some(policy);
        self
    }
    pub fn with_allowed_rule_set_hosts(mut self, hosts: Vec<String>) -> Self {
        self.allowed_rule_set_hosts = hosts;
        self
    }
}

/// What `apply` did (section 4.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ApplyResult {
    /// false: (revision, routing_mode, selected_node_id, pins) equal the live
    /// values, nothing was done.
    pub applied: bool,
    pub revision: String,
    /// The node now selected.
    pub selected_node_id: String,
    /// The requested `selected_node_id` is not in the new profile; the
    /// profile's `default_node_id` is selected instead.
    pub selection_reset: bool,
    /// Pins whose node or ingress the new profile no longer has (also sent
    /// as `NodeIngressPinCleared`).
    pub cleared_pins: Vec<ClearedPin>,
    /// How a running instance took it; `None` when not running.
    pub switch: Option<SwitchKind>,
    /// With `KernelSwitch`: the listeners added, removed or replaced in
    /// place (a removed or replaced one's connections were closed; the
    /// others kept theirs). Empty otherwise: a `FullRestart` restarts them
    /// all.
    pub listeners: Vec<ListenerChange>,
}

/// One listener a hot switch changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ListenerChange {
    /// The inbound's tag (`local-proxy`, `system-proxy`, ...).
    pub tag: String,
    pub change: ListenerChangeKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ListenerChangeKind {
    Added,
    /// Its connections were closed.
    Removed,
    /// Listens anew (another address or port, other options); its
    /// connections were closed.
    Replaced,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ClearedPin {
    pub node_id: String,
    pub endpoint_key: String,
    pub reason: PinClearReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum PinClearReason {
    NodeRemoved,
    IngressRemoved,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum SwitchKind {
    /// A new kernel took over; listeners and open connections were kept.
    KernelSwitch,
    /// A listener itself changed: stop and start (connections closed).
    FullRestart { reasons: Vec<String> },
}

/// Decodes and validates `request` at `now`, as `apply` does before it
/// changes anything: the profile as given (D3: a stale `default_node_id` is
/// rejected even when the host's selection would replace it), the allowed
/// rule set hosts, then the pins.
pub(crate) fn validate_request(
    request: &ApplyRequest,
    now: DateTime<Utc>,
) -> Result<Profile, Error> {
    let profile = profile::parse(&request.profile)?;
    profile::validate(&profile, now)?;
    if !request.allowed_rule_set_hosts.is_empty() {
        profile::validate_rule_set_hosts(&profile, &request.allowed_rule_set_hosts)?;
    }
    let mut pinned = HashSet::new();
    for (i, pin) in request.pins.iter().enumerate() {
        if !pinned.insert(pin.node_id.as_str()) {
            return Err(Error::invalid(
                codes::PINS_INVALID,
                format!("pins[{i}].node_id"),
                "a node may be pinned at most once",
            ));
        }
    }
    Ok(profile)
}

/// The profile travels as JSON text inside a serialised request (FFI), not as
/// a byte array.
mod serde_bytes_as_json {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        let value: serde_json::Value =
            serde_json::from_slice(bytes).unwrap_or(serde_json::Value::Null);
        serde::Serialize::serialize(&value, serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        if value.is_null() {
            return Ok(Vec::new());
        }
        serde_json::to_vec(&value).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A host (or the FFI) decoding a request from JSON may leave out every
    /// field but the profile.
    #[test]
    fn only_the_profile_is_required_in_json() {
        let request: ApplyRequest =
            serde_json::from_str(r#"{"profile": {"schema_version": 1}}"#).unwrap();
        assert_eq!(request.routing_mode, RoutingMode::Rules);
        assert_eq!(request.selected_node_id, None);
        assert!(request.pins.is_empty());
        assert!(request.ingress_order.is_empty());
        assert!(request.allowed_rule_set_hosts.is_empty());
        assert_eq!(request.profile, br#"{"schema_version":1}"#.to_vec());
        // And it round-trips.
        let again: ApplyRequest =
            serde_json::from_str(&serde_json::to_string(&request).unwrap()).unwrap();
        assert_eq!(again, request);
    }
}
