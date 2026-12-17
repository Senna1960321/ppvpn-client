//! Automatic ingress route dispatch and anonymized route report models.
//!
//! Covers:
//! - `GET /api/v1/teams/{team_id}/route-dispatch`
//! - `POST /api/v1/teams/{team_id}/route-reports`

use serde::{Deserialize, Serialize};

/// Maximum number of samples accepted in one `POST /route-reports` batch.
pub const MAX_ROUTE_REPORT_SAMPLES: usize = 16;

/// Client network classification sent as query/report metadata.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkType {
    Wifi,
    Cellular,
    Wired,
    #[default]
    #[serde(other)]
    Unknown,
}

impl NetworkType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Wifi => "wifi",
            Self::Cellular => "cellular",
            Self::Wired => "wired",
            Self::Unknown => "unknown",
        }
    }
}

/// Server-reported health state for an ingress entry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteHealthState {
    Healthy,
    Degraded,
    ThrottledSuspected,
    Unreachable,
    /// Forward-compatible fallback for unrecognized future states.
    #[default]
    #[serde(other)]
    Unknown,
}

/// Failover and degradation detection thresholds returned by route dispatch.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteDispatchPolicy {
    pub min_dwell_seconds: u64,
    pub recovery_hysteresis_seconds: u64,
    pub handshake_timeout_ms: u64,
    pub stall_window_seconds: u64,
    pub stall_min_bps: u64,
}

/// One ingress candidate in a route dispatch plan.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteDispatchEntry {
    pub endpoint_key: String,
    pub tier_rank: u32,
    pub entry_latency_threshold_ms: u32,
    pub health_state: RouteHealthState,
}

/// Per-instance primary and backup ingress ordering.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteDispatchInstance {
    pub instance_id: String,
    pub node_id: String,
    pub entry_key: String,
    pub ttl_seconds: u64,
    pub primary: RouteDispatchEntry,
    #[serde(default)]
    pub backups: Vec<RouteDispatchEntry>,
}

/// `GET /api/v1/teams/{team_id}/route-dispatch` response (`200 OK`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteDispatchResponse {
    pub schema_version: u32,
    pub generated_at: String,
    pub carrier: String,
    pub period: String,
    pub ttl_seconds: u64,
    pub policy: RouteDispatchPolicy,
    #[serde(default)]
    pub instances: Vec<RouteDispatchInstance>,
}

/// One anonymized ingress telemetry sample.
///
/// Contains only aggregate performance counters keyed by `endpoint_key`—never
/// client IP addresses, destination addresses, or user/device PII.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteReportSample {
    pub endpoint_key: String,
    pub sampled_at: String,
    pub window_seconds: u32,
    pub network_type: NetworkType,
    pub attempts: u32,
    pub successes: u32,
    pub handshake_timeouts: u32,
    pub rtt_p50_ms: u32,
    pub rtt_p90_ms: u32,
    pub loss_ppm: u32,
    pub download_bps_p50: u64,
    pub stall_events: u32,
}

/// `POST /api/v1/teams/{team_id}/route-reports` request body.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteReportsRequest {
    pub samples: Vec<RouteReportSample>,
}

impl RouteReportsRequest {
    /// Builds a request truncated to [`MAX_ROUTE_REPORT_SAMPLES`].
    pub fn from_samples_truncated(samples: &[RouteReportSample]) -> Self {
        Self {
            samples: samples
                .iter()
                .take(MAX_ROUTE_REPORT_SAMPLES)
                .cloned()
                .collect(),
        }
    }
}

/// `POST /api/v1/teams/{team_id}/route-reports` response (`202 Accepted`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteReportsResponse {
    #[serde(default)]
    pub accepted: u32,
    #[serde(default)]
    pub dropped: u32,
}

/// Validates a path segment (`team_id`) before inserting it into a URL path.
pub(crate) fn valid_team_id(team_id: &str) -> bool {
    !team_id.is_empty()
        && team_id.len() <= 128
        && team_id != "."
        && team_id != ".."
        && team_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(endpoint_key: &str) -> RouteReportSample {
        RouteReportSample {
            endpoint_key: endpoint_key.to_string(),
            sampled_at: "2026-12-17T12:00:00Z".to_string(),
            window_seconds: 60,
            network_type: NetworkType::Wifi,
            attempts: 10,
            successes: 9,
            handshake_timeouts: 1,
            rtt_p50_ms: 42,
            rtt_p90_ms: 88,
            loss_ppm: 1000,
            download_bps_p50: 12_500_000,
            stall_events: 0,
        }
    }

    #[test]
    fn route_dispatch_round_trips_and_accepts_unknown_health_state() {
        let json = r#"{
            "schema_version": 1,
            "generated_at": "2026-12-17T12:00:00Z",
            "carrier": "ct",
            "period": "evening_peak",
            "ttl_seconds": 300,
            "policy": {
                "min_dwell_seconds": 90,
                "recovery_hysteresis_seconds": 180,
                "handshake_timeout_ms": 2500,
                "stall_window_seconds": 15,
                "stall_min_bps": 65536
            },
            "instances": [
                {
                    "instance_id": "inst-1",
                    "node_id": "node-1",
                    "entry_key": "hk-entry",
                    "ttl_seconds": 120,
                    "primary": {
                        "endpoint_key": "ep-a",
                        "tier_rank": 1,
                        "entry_latency_threshold_ms": 120,
                        "health_state": "healthy"
                    },
                    "backups": [
                        {
                            "endpoint_key": "ep-b",
                            "tier_rank": 2,
                            "entry_latency_threshold_ms": 180,
                            "health_state": "throttled_suspected"
                        },
                        {
                            "endpoint_key": "ep-c",
                            "tier_rank": 3,
                            "entry_latency_threshold_ms": 250,
                            "health_state": "future_state_from_server"
                        }
                    ]
                }
            ]
        }"#;

        let parsed: RouteDispatchResponse = serde_json::from_str(json).unwrap();
        assert_eq!(parsed.schema_version, 1);
        assert_eq!(parsed.ttl_seconds, 300);
        assert_eq!(parsed.policy.min_dwell_seconds, 90);
        assert_eq!(parsed.policy.stall_min_bps, 65536);
        assert_eq!(parsed.instances.len(), 1);
        let inst = &parsed.instances[0];
        assert_eq!(inst.primary.health_state, RouteHealthState::Healthy);
        assert_eq!(
            inst.backups[0].health_state,
            RouteHealthState::ThrottledSuspected
        );
        assert_eq!(inst.backups[1].health_state, RouteHealthState::Unknown);

        let reencoded = serde_json::to_string(&parsed).unwrap();
        let reparsed: RouteDispatchResponse = serde_json::from_str(&reencoded).unwrap();
        assert_eq!(reparsed, parsed);
    }

    #[test]
    fn route_reports_truncates_to_16_and_contains_no_pii_fields() {
        let samples: Vec<RouteReportSample> = (0..25).map(|i| sample(&format!("ep-{i}"))).collect();
        let request = RouteReportsRequest::from_samples_truncated(&samples);
        assert_eq!(request.samples.len(), MAX_ROUTE_REPORT_SAMPLES);
        assert_eq!(request.samples[0].endpoint_key, "ep-0");
        assert_eq!(request.samples[15].endpoint_key, "ep-15");

        let value = serde_json::to_value(&request.samples[0]).unwrap();
        let obj = value.as_object().unwrap();
        let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec![
                "attempts",
                "download_bps_p50",
                "endpoint_key",
                "handshake_timeouts",
                "loss_ppm",
                "network_type",
                "rtt_p50_ms",
                "rtt_p90_ms",
                "sampled_at",
                "stall_events",
                "successes",
                "window_seconds",
            ]
        );
        for forbidden in ["ip", "client_ip", "user_id", "device_id", "email", "host"] {
            assert!(
                !obj.contains_key(forbidden),
                "unexpected PII key {forbidden}"
            );
        }
    }

    #[test]
    fn team_id_validation_rejects_path_traversal() {
        assert!(valid_team_id("team-123_abc"));
        assert!(valid_team_id("550e8400-e29b-41d4-a716-446655440000"));
        for bad in [
            "", ".", "..", "../other", "a/b", "a?x=1", "a#frag", "team 1",
        ] {
            assert!(!valid_team_id(bad), "expected rejection for {bad:?}");
        }
    }
}
