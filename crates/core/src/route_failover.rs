//! Soft-degradation ingress failover state machine and anonymized 60s telemetry
//! aggregation.
//!
//! Works purely on top of Sail's existing runtime signals (`Kinds::CONNECTION`
//! interim/closed records, `Kinds::DIAL` failures, and `groups()` health
//! snapshots) without modifying Sail. Manual `pins` always keep highest
//! priority; failover switches only the node's fallback group while keeping
//! `interrupt_exist_connections: false` so healthy long-lived connections are
//! never torn down.

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};

use crate::request::RouteFailoverPolicy;
use crate::runtime::{ConnectionRecordSample, DialFailed, GroupInfo};

/// Minimum cumulative download bytes before a connection is treated as an
/// active transfer eligible for soft throughput-stall detection. Tiny
/// keepalive/heartbeat streams stay below this threshold and never trigger
/// false stall failovers.
const ACTIVE_TRANSFER_MIN_BYTES: u64 = 32 * 1024;
/// Single-interval download burst that immediately qualifies a connection as
/// an active transfer.
const ACTIVE_TRANSFER_BURST_BYTES: u64 = 16 * 1024;
/// Minimum bytes moved within a sampling interval for a previously active
/// connection to be treated as actively transferring rather than sitting idle
/// on HTTP keep-alive / HTTP/2 / WebSocket between requests.
const MIN_ACTIVE_INTERVAL_BYTES: u64 = 1024;
/// Consecutive handshake timeouts (within [`HANDSHAKE_WINDOW`]) required to
/// declare an ingress degraded.
const HANDSHAKE_TIMEOUT_TRIGGER: u32 = 2;
/// Sliding window for counting consecutive handshake timeouts.
const HANDSHAKE_WINDOW: Duration = Duration::from_secs(30);
/// Consecutive high-RTT group health samples required to declare degradation.
const HIGH_RTT_TRIGGER: u32 = 2;
/// Maximum tracked in-flight connections in memory.
const MAX_TRACKED_CONNECTIONS: usize = 2048;
/// Maximum stored RTT/throughput samples per endpoint per telemetry window.
const MAX_TELEMETRY_SAMPLES_PER_ENDPOINT: usize = 512;

/// Anonymized per-endpoint aggregate counters drained by the host for
/// `POST /api/v1/teams/{team_id}/route-reports`. Contains zero IP addresses,
/// destinations, or user/device identifiers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteTelemetrySample {
    pub endpoint_key: String,
    pub sampled_at: String,
    pub window_seconds: u32,
    pub attempts: u32,
    pub successes: u32,
    pub handshake_timeouts: u32,
    pub rtt_p50_ms: u32,
    pub rtt_p90_ms: u32,
    pub loss_ppm: u32,
    pub download_bps_p50: u64,
    pub stall_events: u32,
}

/// Action requested by [`RouteFailoverTracker`] for the Engine to execute on
/// the runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FailoverAction {
    /// Switch the node's fallback group to the next ordered backup member
    /// (`runtime.select(&group_tag, &member_tag)`).
    SelectBackup {
        node_id: String,
        group_tag: String,
        member_tag: String,
        endpoint_key: String,
        previous_endpoint_key: String,
    },
    /// Return the node's fallback group to automatic primary selection
    /// (`runtime.unfix(&group_tag)`), either after recovery hysteresis elapsed
    /// or when all backups were exhausted so Sail's automatic health check can
    /// take over without deadlocking on a failed fixed backup.
    Unfix {
        node_id: String,
        group_tag: String,
        recovered_primary: bool,
    },
}

/// One multi-ingress node's fallback group topology fed into the tracker.
#[derive(Debug, Clone)]
pub(crate) struct NodeFailoverTopology {
    pub node_id: String,
    pub group_tag: String,
    /// Ordered `(member_tag, endpoint_key)` pairs (`[primary, ...backups]`).
    pub members: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
struct NodeState {
    node_id: String,
    group_tag: String,
    /// Ordered `(member_tag, endpoint_key)` pairs.
    members: Vec<(String, String)>,
    /// Current active index in `members`.
    active_index: usize,
    /// Whether the fallback group is currently `fixed` via `runtime.select`.
    fixed: bool,
    /// When the last switch (failover or recovery) occurred.
    last_switched_at: Option<Instant>,
    /// When `members[0]` (primary) continuously became healthy enough for
    /// recovery while we are failed over (`active_index > 0`).
    primary_healthy_since: Option<Instant>,
}

impl NodeState {
    fn active_endpoint(&self) -> Option<&str> {
        self.members
            .get(self.active_index)
            .map(|(_, key)| key.as_str())
    }
}

#[derive(Debug, Default)]
struct EndpointHealthState {
    handshake_timeouts: u32,
    last_handshake_timeout: Option<Instant>,
    consecutive_high_rtt: u32,
    stalled_since: Option<Instant>,
}

#[derive(Debug, Clone)]
struct ConnProgress {
    up_total: u64,
    down_total: u64,
    last_at: SystemTime,
    active_transfer: bool,
}

#[derive(Debug, Default)]
struct EndpointTelemetryBucket {
    attempts: u32,
    successes: u32,
    handshake_timeouts: u32,
    rtt_ms: Vec<u32>,
    download_bps: Vec<u64>,
    stall_events: u32,
}

impl EndpointTelemetryBucket {
    fn push_rtt(&mut self, rtt: u32) {
        if self.rtt_ms.len() < MAX_TELEMETRY_SAMPLES_PER_ENDPOINT {
            self.rtt_ms.push(rtt);
        }
    }

    fn push_download_bps(&mut self, bps: u64) {
        if self.download_bps.len() < MAX_TELEMETRY_SAMPLES_PER_ENDPOINT {
            self.download_bps.push(bps);
        }
    }

    fn is_empty(&self) -> bool {
        self.attempts == 0
            && self.successes == 0
            && self.handshake_timeouts == 0
            && self.rtt_ms.is_empty()
            && self.download_bps.is_empty()
            && self.stall_events == 0
    }
}

/// Deterministic soft-degradation failover state machine + anonymized
/// per-endpoint telemetry aggregator.
pub(crate) struct RouteFailoverTracker {
    policy: RouteFailoverPolicy,
    /// `node_id` -> failover state (only multi-ingress nodes with >= 2 members).
    nodes: HashMap<String, NodeState>,
    /// `group_tag` -> `node_id` reverse index.
    group_to_node: HashMap<String, String>,
    /// `member_tag` -> `(node_id, endpoint_key)` reverse index.
    member_to_endpoint: HashMap<String, (String, String)>,
    /// `endpoint_key` -> `node_id` (for endpoints belonging to multi-ingress nodes).
    endpoint_to_node: HashMap<String, String>,
    /// Manually pinned `node_id` -> `endpoint_key`. Pinned nodes are never
    /// touched by automatic failover.
    pins: BTreeMap<String, String>,
    /// Per-endpoint degradation counters.
    health: HashMap<String, EndpointHealthState>,
    /// Active connection byte trackers keyed by `(run_ms, conn_id)`.
    conns: HashMap<(u64, u64), ConnProgress>,
    /// Current telemetry aggregation window start.
    window_started_at: DateTime<Utc>,
    /// Per-endpoint telemetry buckets for the current window.
    telemetry: BTreeMap<String, EndpointTelemetryBucket>,
}

impl Default for RouteFailoverTracker {
    fn default() -> Self {
        Self::new(RouteFailoverPolicy::default(), Utc::now())
    }
}

impl RouteFailoverTracker {
    pub(crate) fn new(policy: RouteFailoverPolicy, now_utc: DateTime<Utc>) -> Self {
        Self {
            policy: policy.normalized(),
            nodes: HashMap::new(),
            group_to_node: HashMap::new(),
            member_to_endpoint: HashMap::new(),
            endpoint_to_node: HashMap::new(),
            pins: BTreeMap::new(),
            health: HashMap::new(),
            conns: HashMap::new(),
            window_started_at: now_utc,
            telemetry: BTreeMap::new(),
        }
    }

    /// Reconfigures the tracker after a profile apply or policy update.
    pub(crate) fn configure(
        &mut self,
        policy: RouteFailoverPolicy,
        topologies: Vec<NodeFailoverTopology>,
        pins: BTreeMap<String, String>,
    ) {
        self.policy = policy.normalized();
        self.pins = pins;
        self.nodes.clear();
        self.group_to_node.clear();
        self.member_to_endpoint.clear();
        self.endpoint_to_node.clear();
        self.health.clear();
        self.conns.clear();

        for topo in topologies {
            if topo.members.len() < 2 {
                continue;
            }
            self.group_to_node
                .insert(topo.group_tag.clone(), topo.node_id.clone());
            for (member_tag, endpoint_key) in &topo.members {
                self.member_to_endpoint.insert(
                    member_tag.clone(),
                    (topo.node_id.clone(), endpoint_key.clone()),
                );
                self.endpoint_to_node
                    .insert(endpoint_key.clone(), topo.node_id.clone());
            }
            self.nodes.insert(
                topo.node_id.clone(),
                NodeState {
                    node_id: topo.node_id,
                    group_tag: topo.group_tag,
                    members: topo.members,
                    active_index: 0,
                    fixed: false,
                    last_switched_at: None,
                    primary_healthy_since: None,
                },
            );
        }
    }

    /// Updates the manual pin map without resetting healthy failover state.
    pub(crate) fn set_pins(&mut self, pins: BTreeMap<String, String>) {
        self.pins = pins;
    }

    /// Clears transient per-connection/degradation state on stop or network move.
    pub(crate) fn reset_runtime_state(&mut self) {
        self.health.clear();
        self.conns.clear();
        for node in self.nodes.values_mut() {
            node.active_index = 0;
            node.fixed = false;
            node.last_switched_at = None;
            node.primary_healthy_since = None;
        }
    }

    /// Synchronizes active index when Sail's own fallback group switches.
    pub(crate) fn on_group_switched(&mut self, group_tag: &str, to_member_tag: &str) {
        let Some(node_id) = self.group_to_node.get(group_tag).cloned() else {
            return;
        };
        if let Some(node) = self.nodes.get_mut(&node_id) {
            if let Some(idx) = node.members.iter().position(|(m, _)| m == to_member_tag) {
                node.active_index = idx;
            }
        }
    }

    /// Processes a `DialFailed` event from Sail (`Kinds::DIAL`).
    pub(crate) fn on_dial_failed(
        &mut self,
        failed: &DialFailed,
        now: Instant,
    ) -> Option<FailoverAction> {
        // Post-connect relay closes/resets (`DialStage::Transfer`) are normal
        // application or remote-origin tear-downs, not ingress dial failures.
        if failed.stage == "transfer" {
            return None;
        }
        let (node_id, endpoint_key) = self.resolve_chain_str(&failed.chain)?;
        let count = u32::try_from(failed.count.max(1)).unwrap_or(u32::MAX);
        let is_handshake_timeout = failed.stage == "handshake"
            || failed.error.eq_ignore_ascii_case("TimedOut")
            || failed.error.contains("TimedOut");

        let bucket = self.telemetry.entry(endpoint_key.clone()).or_default();
        bucket.attempts = bucket.attempts.saturating_add(count);
        if is_handshake_timeout {
            bucket.handshake_timeouts = bucket.handshake_timeouts.saturating_add(count);
        }

        let health = self.health.entry(endpoint_key.clone()).or_default();
        if is_handshake_timeout {
            let within_window = health
                .last_handshake_timeout
                .is_some_and(|last| now.saturating_duration_since(last) <= HANDSHAKE_WINDOW);
            health.handshake_timeouts = if within_window {
                health.handshake_timeouts.saturating_add(count)
            } else {
                count
            };
            health.last_handshake_timeout = Some(now);
            if health.handshake_timeouts >= HANDSHAKE_TIMEOUT_TRIGGER {
                health.handshake_timeouts = 0;
                return self.evaluate_degradation(&node_id, &endpoint_key, true, now);
            }
        } else if !failed.more_to_try && count >= 2 {
            return self.evaluate_degradation(&node_id, &endpoint_key, true, now);
        }
        None
    }

    /// Processes an interim or closed `ConnectionRecordSample` (`Kinds::CONNECTION`).
    pub(crate) fn on_connection_record(
        &mut self,
        sample: &ConnectionRecordSample,
        now: Instant,
    ) -> Option<FailoverAction> {
        let (node_id, endpoint_key) = self.resolve_chain_slice(&sample.chain)?;
        let key = (sample.run_ms, sample.id);

        if sample.is_closed {
            let bucket = self.telemetry.entry(endpoint_key.clone()).or_default();
            if sample.outcome_ok {
                bucket.attempts = bucket.attempts.saturating_add(1);
                bucket.successes = bucket.successes.saturating_add(1);
            } else if sample.outcome_dial_failed {
                bucket.attempts = bucket.attempts.saturating_add(1);
            }
        }

        let prev = self.conns.get(&key).cloned();
        let mut active_transfer = prev.as_ref().is_some_and(|p| p.active_transfer);
        let mut interval_bps: Option<u64> = None;

        let total_bytes = sample.down_total.saturating_add(sample.up_total);
        if let Some(prev) = &prev {
            let delta_down = sample.down_total.saturating_sub(prev.down_total);
            let delta_up = sample.up_total.saturating_sub(prev.up_total);
            let delta_bytes = delta_down.saturating_add(delta_up);
            if total_bytes >= ACTIVE_TRANSFER_MIN_BYTES
                || delta_bytes >= ACTIVE_TRANSFER_BURST_BYTES
            {
                active_transfer = true;
            }
            if let Ok(dt) = sample.at.duration_since(prev.last_at) {
                if dt.as_millis() >= 500 && active_transfer {
                    if delta_down >= MIN_ACTIVE_INTERVAL_BYTES {
                        let down_bps = ((delta_down as u128) * 1000) / dt.as_millis();
                        let down_bps = u64::try_from(down_bps).unwrap_or(u64::MAX);
                        self.telemetry
                            .entry(endpoint_key.clone())
                            .or_default()
                            .push_download_bps(down_bps);
                    }
                    // Only evaluate throughput collapse while bytes are actively
                    // trickling (`delta_bytes >= MIN_ACTIVE_INTERVAL_BYTES`);
                    // an idle keep-alive connection sitting at 0 B/s between
                    // requests is not an active transfer collapsing.
                    if delta_bytes >= MIN_ACTIVE_INTERVAL_BYTES {
                        let bps = ((delta_bytes as u128) * 1000) / dt.as_millis();
                        interval_bps = Some(u64::try_from(bps).unwrap_or(u64::MAX));
                    }
                }
            }
        } else if total_bytes >= ACTIVE_TRANSFER_MIN_BYTES {
            active_transfer = true;
        }

        if sample.is_closed {
            self.conns.remove(&key);
        } else {
            if self.conns.len() >= MAX_TRACKED_CONNECTIONS && !self.conns.contains_key(&key) {
                // Evict one arbitrary entry to keep memory strictly bounded.
                if let Some(evict) = self.conns.keys().next().copied() {
                    self.conns.remove(&evict);
                }
            }
            self.conns.insert(
                key,
                ConnProgress {
                    up_total: sample.up_total,
                    down_total: sample.down_total,
                    last_at: sample.at,
                    active_transfer,
                },
            );
        }

        // WriteStall on an active connection is an unambiguous degradation signal.
        if sample.is_write_stall {
            self.telemetry
                .entry(endpoint_key.clone())
                .or_default()
                .stall_events = self
                .telemetry
                .entry(endpoint_key.clone())
                .or_default()
                .stall_events
                .saturating_add(1);
            return self.evaluate_degradation(&node_id, &endpoint_key, true, now);
        }

        // Soft throughput collapse: only evaluated for active transfers, never
        // for idle or low-byte keepalive/heartbeat connections.
        if let Some(bps) = interval_bps {
            let health = self.health.entry(endpoint_key.clone()).or_default();
            if bps < self.policy.stall_min_bps {
                let started = *health.stalled_since.get_or_insert(now);
                let window = Duration::from_secs(self.policy.stall_window_seconds);
                if now.saturating_duration_since(started) >= window {
                    health.stalled_since = None;
                    self.telemetry
                        .entry(endpoint_key.clone())
                        .or_default()
                        .stall_events = self
                        .telemetry
                        .entry(endpoint_key.clone())
                        .or_default()
                        .stall_events
                        .saturating_add(1);
                    return self.evaluate_degradation(&node_id, &endpoint_key, false, now);
                }
            } else {
                health.stalled_since = None;
            }
        }
        None
    }

    /// Processes a runtime `groups()` health snapshot, recording RTT telemetry
    /// and checking both high-RTT degradation and primary recovery hysteresis.
    pub(crate) fn on_groups_snapshot(
        &mut self,
        groups: &[GroupInfo],
        now: Instant,
    ) -> Vec<FailoverAction> {
        let mut actions = Vec::new();
        for group in groups {
            let Some(node_id) = self.group_to_node.get(&group.tag).cloned() else {
                continue;
            };
            // Record RTT telemetry for every tested member of this group.
            for member in &group.members {
                if let Some((_, ep)) = self.member_to_endpoint.get(&member.tag) {
                    if let Some(delay_ms) = member.delay_ms {
                        self.telemetry
                            .entry(ep.clone())
                            .or_default()
                            .push_rtt(delay_ms);
                    }
                }
            }
            if self.pins.contains_key(&node_id) {
                continue;
            }
            let Some(node) = self.nodes.get(&node_id).cloned() else {
                continue;
            };
            let Some((active_tag, active_ep)) = node.members.get(node.active_index) else {
                continue;
            };

            // 1. Check active ingress health (unhealthy or sustained high RTT).
            if let Some(member) = group.members.iter().find(|m| &m.tag == active_tag) {
                if member.alive == Some(false) {
                    if let Some(action) = self.evaluate_degradation(&node_id, active_ep, true, now)
                    {
                        actions.push(action);
                        continue;
                    }
                } else if let Some(delay_ms) = member.delay_ms {
                    let threshold = self.policy.latency_threshold_ms(active_ep);
                    let health = self.health.entry(active_ep.clone()).or_default();
                    if delay_ms > threshold {
                        health.consecutive_high_rtt = health.consecutive_high_rtt.saturating_add(1);
                        if health.consecutive_high_rtt >= HIGH_RTT_TRIGGER {
                            health.consecutive_high_rtt = 0;
                            if let Some(action) =
                                self.evaluate_degradation(&node_id, active_ep, false, now)
                            {
                                actions.push(action);
                                continue;
                            }
                        }
                    } else {
                        health.consecutive_high_rtt = 0;
                    }
                }
            }

            // 2. If failed over to a backup, check primary recovery hysteresis.
            if node.active_index > 0 {
                let (primary_tag, primary_ep) = &node.members[0];
                let primary_threshold = self.policy.latency_threshold_ms(primary_ep);
                // Recovery threshold is strictly tighter (80% of switch-away
                // threshold) to prevent oscillation.
                let recover_threshold = (primary_threshold.saturating_mul(80) / 100).max(1);
                let primary_ok = group
                    .members
                    .iter()
                    .find(|m| &m.tag == primary_tag)
                    .is_some_and(|m| {
                        m.alive == Some(true)
                            && m.delay_ms.is_some_and(|ms| ms <= recover_threshold)
                    });
                let hysteresis = Duration::from_secs(self.policy.recovery_hysteresis_seconds);
                let dwell_ok = node
                    .last_switched_at
                    .is_none_or(|at| now.saturating_duration_since(at) >= hysteresis);

                if let Some(node_mut) = self.nodes.get_mut(&node_id) {
                    if primary_ok {
                        let healthy_since = *node_mut.primary_healthy_since.get_or_insert(now);
                        if dwell_ok && now.saturating_duration_since(healthy_since) >= hysteresis {
                            node_mut.active_index = 0;
                            node_mut.fixed = false;
                            node_mut.last_switched_at = Some(now);
                            node_mut.primary_healthy_since = None;
                            actions.push(FailoverAction::Unfix {
                                node_id: node_id.clone(),
                                group_tag: node_mut.group_tag.clone(),
                                recovered_primary: true,
                            });
                        }
                    } else {
                        node_mut.primary_healthy_since = None;
                    }
                }
            }
        }
        actions
    }

    /// Drains anonymized per-endpoint telemetry samples for the completed
    /// window and starts a fresh window.
    pub(crate) fn drain_telemetry(&mut self, now_utc: DateTime<Utc>) -> Vec<RouteTelemetrySample> {
        let elapsed_secs = (now_utc - self.window_started_at)
            .num_seconds()
            .clamp(1, 3600) as u32;
        let sampled_at = now_utc.to_rfc3339_opts(SecondsFormat::Secs, true);
        self.window_started_at = now_utc;

        let buckets = std::mem::take(&mut self.telemetry);
        buckets
            .into_iter()
            .filter(|(_, bucket)| !bucket.is_empty())
            .map(|(endpoint_key, mut bucket)| {
                let rtt_p50_ms = percentile_u32(&mut bucket.rtt_ms, 50);
                let rtt_p90_ms = percentile_u32(&mut bucket.rtt_ms, 90);
                let download_bps_p50 = percentile_u64(&mut bucket.download_bps, 50);
                let loss_ppm = if bucket.attempts == 0 {
                    0
                } else {
                    let failed = bucket.attempts.saturating_sub(bucket.successes);
                    let ppm = (u64::from(failed) * 1_000_000) / u64::from(bucket.attempts);
                    u32::try_from(ppm.min(1_000_000)).unwrap_or(1_000_000)
                };
                RouteTelemetrySample {
                    endpoint_key,
                    sampled_at: sampled_at.clone(),
                    window_seconds: elapsed_secs,
                    attempts: bucket.attempts,
                    successes: bucket.successes,
                    handshake_timeouts: bucket.handshake_timeouts,
                    rtt_p50_ms,
                    rtt_p90_ms,
                    loss_ppm,
                    download_bps_p50,
                    stall_events: bucket.stall_events,
                }
            })
            .collect()
    }

    fn evaluate_degradation(
        &mut self,
        node_id: &str,
        endpoint_key: &str,
        hard: bool,
        now: Instant,
    ) -> Option<FailoverAction> {
        // Manual pin keeps 100% priority.
        if self.pins.contains_key(node_id) {
            return None;
        }
        let node = self.nodes.get_mut(node_id)?;
        if node.active_endpoint() != Some(endpoint_key) {
            return None;
        }
        let min_dwell = Duration::from_secs(self.policy.min_dwell_seconds);
        let in_cooldown = node
            .last_switched_at
            .is_some_and(|at| now.saturating_duration_since(at) < min_dwell);

        // Soft degradations strictly respect `min_dwell_seconds` to prevent
        // flapping. Hard failures on a `fixed` backup are allowed to advance
        // immediately so we never deadlock on a broken fixed backup.
        if in_cooldown && !(hard && node.fixed) {
            return None;
        }

        let next_index = node.active_index + 1;
        if let Some((next_member_tag, next_endpoint_key)) = node.members.get(next_index).cloned() {
            let previous_endpoint_key = endpoint_key.to_string();
            node.active_index = next_index;
            node.fixed = true;
            node.last_switched_at = Some(now);
            node.primary_healthy_since = None;
            return Some(FailoverAction::SelectBackup {
                node_id: node.node_id.clone(),
                group_tag: node.group_tag.clone(),
                member_tag: next_member_tag,
                endpoint_key: next_endpoint_key,
                previous_endpoint_key,
            });
        }

        // All backups exhausted while fixed: unfix so Sail's automatic health
        // check takes over rather than staying stuck on the last broken backup.
        if node.fixed {
            node.active_index = 0;
            node.fixed = false;
            node.last_switched_at = Some(now);
            node.primary_healthy_since = None;
            return Some(FailoverAction::Unfix {
                node_id: node.node_id.clone(),
                group_tag: node.group_tag.clone(),
                recovered_primary: false,
            });
        }
        None
    }

    fn resolve_chain_str(&self, chain: &str) -> Option<(String, String)> {
        chain
            .rsplit('>')
            .find_map(|tag| self.member_to_endpoint.get(tag.trim()).cloned())
    }

    fn resolve_chain_slice(&self, chain: &[String]) -> Option<(String, String)> {
        chain
            .iter()
            .rev()
            .find_map(|tag| self.member_to_endpoint.get(tag).cloned())
    }
}

fn percentile_u32(values: &mut [u32], pct: usize) -> u32 {
    if values.is_empty() {
        return 0;
    }
    values.sort_unstable();
    let idx = ((values.len() - 1) * pct) / 100;
    values[idx]
}

fn percentile_u64(values: &mut [u64], pct: usize) -> u64 {
    if values.is_empty() {
        return 0;
    }
    values.sort_unstable();
    let idx = ((values.len() - 1) * pct) / 100;
    values[idx]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::MemberInfo;

    fn tracker_with_three_ingresses() -> RouteFailoverTracker {
        let mut thresholds = HashMap::new();
        thresholds.insert("ep-1".into(), 120);
        thresholds.insert("ep-2".into(), 150);
        thresholds.insert("ep-3".into(), 180);
        let policy = RouteFailoverPolicy {
            min_dwell_seconds: 90,
            recovery_hysteresis_seconds: 180,
            handshake_timeout_ms: 2500,
            stall_window_seconds: 15,
            stall_min_bps: 65_536,
            entry_latency_thresholds_ms: thresholds,
        };
        let mut tracker = RouteFailoverTracker::new(policy, Utc::now());
        tracker.configure(
            tracker.policy.clone(),
            vec![NodeFailoverTopology {
                node_id: "node-1".into(),
                group_tag: "node-1:auto".into(),
                members: vec![
                    ("node-1:ep-1".into(), "ep-1".into()),
                    ("node-1:ep-2".into(), "ep-2".into()),
                    ("node-1:ep-3".into(), "ep-3".into()),
                ],
            }],
            BTreeMap::new(),
        );
        tracker
    }

    fn group_info(members: &[(&str, bool, Option<u32>)]) -> GroupInfo {
        GroupInfo {
            tag: "node-1:auto".into(),
            now: members[0].0.into(),
            members: members
                .iter()
                .map(|(tag, alive, delay_ms)| MemberInfo {
                    tag: (*tag).into(),
                    alive: Some(*alive),
                    delay_ms: *delay_ms,
                    last_check: None,
                    consecutive_failures: if *alive { 0 } else { 1 },
                })
                .collect(),
            fixed: false,
        }
    }

    fn conn_record(
        id: u64,
        member: &str,
        down_total: u64,
        at: SystemTime,
        is_closed: bool,
        is_write_stall: bool,
    ) -> ConnectionRecordSample {
        ConnectionRecordSample {
            id,
            run_ms: 1,
            chain: vec!["selected".into(), "node-1".into(), member.into()],
            up_total: 1024,
            down_total,
            at,
            is_closed,
            is_write_stall,
            outcome_ok: is_closed && !is_write_stall,
            outcome_dial_failed: false,
        }
    }

    #[test]
    fn sustained_high_rtt_switches_to_backup_and_respects_dwell_and_recovery_hysteresis() {
        let mut tracker = tracker_with_three_ingresses();
        let t0 = Instant::now();

        // Single high-RTT spike does not trigger failover.
        let g_high = group_info(&[
            ("node-1:ep-1", true, Some(260)),
            ("node-1:ep-2", true, Some(60)),
            ("node-1:ep-3", true, Some(80)),
        ]);
        assert!(tracker
            .on_groups_snapshot(std::slice::from_ref(&g_high), t0)
            .is_empty());

        // Second consecutive high-RTT sample triggers failover to ep-2.
        let actions = tracker.on_groups_snapshot(&[g_high], t0 + Duration::from_secs(5));
        assert_eq!(
            actions,
            vec![FailoverAction::SelectBackup {
                node_id: "node-1".into(),
                group_tag: "node-1:auto".into(),
                member_tag: "node-1:ep-2".into(),
                endpoint_key: "ep-2".into(),
                previous_endpoint_key: "ep-1".into(),
            }]
        );

        // During min_dwell_seconds (90s), soft high RTT on ep-2 does NOT flap.
        let g_ep2_high = group_info(&[
            ("node-1:ep-1", true, Some(50)),
            ("node-1:ep-2", true, Some(220)),
            ("node-1:ep-3", true, Some(70)),
        ]);
        assert!(tracker
            .on_groups_snapshot(
                std::slice::from_ref(&g_ep2_high),
                t0 + Duration::from_secs(20)
            )
            .is_empty());
        assert!(tracker
            .on_groups_snapshot(&[g_ep2_high], t0 + Duration::from_secs(25))
            .is_empty());

        // Primary at 110ms is below 120ms switch-away threshold, but ABOVE 80%
        // recovery threshold (96ms) -> must NOT recover.
        let g_primary_borderline = group_info(&[
            ("node-1:ep-1", true, Some(110)),
            ("node-1:ep-2", true, Some(70)),
            ("node-1:ep-3", true, Some(80)),
        ]);
        assert!(tracker
            .on_groups_snapshot(&[g_primary_borderline], t0 + Duration::from_secs(300))
            .is_empty());

        // Primary clearly healthy (60ms <= 96ms): starts hysteresis timer, does
        // not recover until recovery_hysteresis_seconds (180s) elapse.
        let g_primary_good = group_info(&[
            ("node-1:ep-1", true, Some(60)),
            ("node-1:ep-2", true, Some(70)),
            ("node-1:ep-3", true, Some(80)),
        ]);
        assert!(tracker
            .on_groups_snapshot(
                std::slice::from_ref(&g_primary_good),
                t0 + Duration::from_secs(310)
            )
            .is_empty());
        assert!(tracker
            .on_groups_snapshot(
                std::slice::from_ref(&g_primary_good),
                t0 + Duration::from_secs(489)
            )
            .is_empty());
        let recover = tracker.on_groups_snapshot(&[g_primary_good], t0 + Duration::from_secs(490));
        assert_eq!(
            recover,
            vec![FailoverAction::Unfix {
                node_id: "node-1".into(),
                group_tag: "node-1:auto".into(),
                recovered_primary: true,
            }]
        );
    }

    #[test]
    fn active_transfer_stall_switches_but_idle_heartbeat_never_triggers() {
        let mut tracker = tracker_with_three_ingresses();
        let t0 = Instant::now();
        let sys0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);

        // Low-byte keepalive/heartbeat connection (200 B every 5s for 30s) must
        // NEVER trigger a stall failover.
        for i in 0..7u64 {
            let rec = conn_record(
                10,
                "node-1:ep-1",
                200 * (i + 1),
                sys0 + Duration::from_secs(5 * i),
                false,
                false,
            );
            assert_eq!(
                tracker.on_connection_record(&rec, t0 + Duration::from_secs(5 * i)),
                None
            );
        }

        // Active download: starts fast (1 MiB in 5s), then collapses to 10 KiB/5s
        // (2 KiB/s < 64 KiB/s) for 15s -> triggers failover to ep-2.
        let base_t = t0 + Duration::from_secs(40);
        let base_sys = sys0 + Duration::from_secs(40);
        assert_eq!(
            tracker.on_connection_record(
                &conn_record(20, "node-1:ep-1", 1_048_576, base_sys, false, false),
                base_t
            ),
            None
        );
        // 5s, 10s, 15s, 20s stalled (dt=5s each, 10 KiB/5s = 2048 B/s < 65536 B/s).
        for step in 1..=3u64 {
            let rec = conn_record(
                20,
                "node-1:ep-1",
                1_048_576 + step * 10_240,
                base_sys + Duration::from_secs(5 * step),
                false,
                false,
            );
            assert_eq!(
                tracker.on_connection_record(&rec, base_t + Duration::from_secs(5 * step)),
                None
            );
        }
        let rec = conn_record(
            20,
            "node-1:ep-1",
            1_048_576 + 4 * 10_240,
            base_sys + Duration::from_secs(20),
            false,
            false,
        );
        assert_eq!(
            tracker.on_connection_record(&rec, base_t + Duration::from_secs(20)),
            Some(FailoverAction::SelectBackup {
                node_id: "node-1".into(),
                group_tag: "node-1:auto".into(),
                member_tag: "node-1:ep-2".into(),
                endpoint_key: "ep-2".into(),
                previous_endpoint_key: "ep-1".into(),
            })
        );
    }

    #[test]
    fn consecutive_handshake_timeouts_advance_backups_and_unfix_when_exhausted() {
        let mut tracker = tracker_with_three_ingresses();
        let t0 = Instant::now();
        let timeout = |member: &str| DialFailed {
            chain: format!("selected>node-1>{member}"),
            destination: "redacted".into(),
            stage: "handshake".into(),
            error: "TimedOut".into(),
            count: 1,
            more_to_try: false,
        };

        assert_eq!(tracker.on_dial_failed(&timeout("node-1:ep-1"), t0), None);
        assert_eq!(
            tracker.on_dial_failed(&timeout("node-1:ep-1"), t0 + Duration::from_secs(2)),
            Some(FailoverAction::SelectBackup {
                node_id: "node-1".into(),
                group_tag: "node-1:auto".into(),
                member_tag: "node-1:ep-2".into(),
                endpoint_key: "ep-2".into(),
                previous_endpoint_key: "ep-1".into(),
            })
        );

        // Even within min_dwell_seconds, a hard failure on the fixed backup
        // advances to ep-3 rather than deadlocking on ep-2.
        assert_eq!(
            tracker.on_dial_failed(&timeout("node-1:ep-2"), t0 + Duration::from_secs(5)),
            None
        );
        assert_eq!(
            tracker.on_dial_failed(&timeout("node-1:ep-2"), t0 + Duration::from_secs(6)),
            Some(FailoverAction::SelectBackup {
                node_id: "node-1".into(),
                group_tag: "node-1:auto".into(),
                member_tag: "node-1:ep-3".into(),
                endpoint_key: "ep-3".into(),
                previous_endpoint_key: "ep-2".into(),
            })
        );

        // When the last backup also hard-fails, unfix so Sail's automatic
        // health check takes over.
        assert_eq!(
            tracker.on_dial_failed(&timeout("node-1:ep-3"), t0 + Duration::from_secs(8)),
            None
        );
        assert_eq!(
            tracker.on_dial_failed(&timeout("node-1:ep-3"), t0 + Duration::from_secs(9)),
            Some(FailoverAction::Unfix {
                node_id: "node-1".into(),
                group_tag: "node-1:auto".into(),
                recovered_primary: false,
            })
        );
    }

    #[test]
    fn manual_pin_has_highest_priority_and_blocks_automatic_failover() {
        let mut tracker = tracker_with_three_ingresses();
        tracker.set_pins(BTreeMap::from([("node-1".into(), "ep-1".into())]));
        let t0 = Instant::now();

        let timeout = DialFailed {
            chain: "selected>node-1>node-1:ep-1".into(),
            destination: "redacted".into(),
            stage: "handshake".into(),
            error: "TimedOut".into(),
            count: 3,
            more_to_try: false,
        };
        assert_eq!(tracker.on_dial_failed(&timeout, t0), None);
        let g = group_info(&[
            ("node-1:ep-1", false, None),
            ("node-1:ep-2", true, Some(40)),
        ]);
        assert!(tracker.on_groups_snapshot(&[g], t0).is_empty());
    }

    #[test]
    fn telemetry_aggregates_percentiles_loss_and_contains_no_pii() {
        let mut tracker = tracker_with_three_ingresses();
        let t0 = Instant::now();
        let sys0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);

        for rtt in [20, 40, 60, 80, 100] {
            let g = group_info(&[
                ("node-1:ep-1", true, Some(rtt)),
                ("node-1:ep-2", true, Some(50)),
            ]);
            tracker.on_groups_snapshot(&[g], t0);
        }
        // 3 successful closed connections + 1 handshake timeout -> 4 attempts, 3 successes -> 250_000 loss_ppm.
        for id in 1..=3 {
            tracker.on_connection_record(
                &conn_record(id, "node-1:ep-1", 100_000, sys0, false, false),
                t0,
            );
            tracker.on_connection_record(
                &conn_record(
                    id,
                    "node-1:ep-1",
                    200_000,
                    sys0 + Duration::from_secs(1),
                    true,
                    false,
                ),
                t0 + Duration::from_secs(1),
            );
        }
        tracker.on_dial_failed(
            &DialFailed {
                chain: "selected>node-1>node-1:ep-1".into(),
                destination: "redacted".into(),
                stage: "handshake".into(),
                error: "TimedOut".into(),
                count: 1,
                more_to_try: false,
            },
            t0,
        );

        let drained = tracker.drain_telemetry(Utc::now() + chrono::Duration::seconds(60));
        let ep1 = drained.iter().find(|s| s.endpoint_key == "ep-1").unwrap();
        assert_eq!(ep1.attempts, 4);
        assert_eq!(ep1.successes, 3);
        assert_eq!(ep1.handshake_timeouts, 1);
        assert_eq!(ep1.loss_ppm, 250_000);
        assert_eq!(ep1.rtt_p50_ms, 60);
        assert_eq!(ep1.rtt_p90_ms, 80);
        assert_eq!(ep1.download_bps_p50, 100_000);

        // Drain clears buckets.
        assert!(tracker
            .drain_telemetry(Utc::now() + chrono::Duration::seconds(120))
            .is_empty());
    }

    #[test]
    fn post_connect_transfer_stage_errors_do_not_trigger_dial_failover() {
        let mut tracker = tracker_with_three_ingresses();
        let t0 = Instant::now();

        // Speedtest / browser closing or timing out parallel established streams
        // emits `stage == "transfer"`; this must never count as a dial failure.
        for error in ["ConnectionReset", "TimedOut", "BrokenPipe"] {
            let transfer_err = DialFailed {
                chain: "selected>node-1>node-1:ep-1".into(),
                destination: "redacted".into(),
                stage: "transfer".into(),
                error: error.into(),
                count: 8,
                more_to_try: false,
            };
            assert_eq!(tracker.on_dial_failed(&transfer_err, t0), None);
        }
        assert!(tracker
            .drain_telemetry(Utc::now() + chrono::Duration::seconds(60))
            .is_empty());
    }

    #[test]
    fn idle_keepalive_and_upload_after_download_do_not_trigger_stall_failover() {
        let mut tracker = tracker_with_three_ingresses();
        let t0 = Instant::now();
        let sys0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);

        // Connection downloads 2 MiB, then sits idle on HTTP keep-alive for 30s,
        // then uploads 1 MiB/5s for 20s (e.g. Speedtest upload phase): neither
        // idle keep-alive nor upload-only intervals may trigger stall failover.
        assert_eq!(
            tracker.on_connection_record(
                &conn_record(42, "node-1:ep-1", 2 * 1024 * 1024, sys0, false, false),
                t0
            ),
            None
        );
        for step in 1..=6u64 {
            let idle = conn_record(
                42,
                "node-1:ep-1",
                2 * 1024 * 1024,
                sys0 + Duration::from_secs(5 * step),
                false,
                false,
            );
            assert_eq!(
                tracker.on_connection_record(&idle, t0 + Duration::from_secs(5 * step)),
                None
            );
        }
        for step in 7..=10u64 {
            let mut upload = conn_record(
                42,
                "node-1:ep-1",
                2 * 1024 * 1024,
                sys0 + Duration::from_secs(5 * step),
                false,
                false,
            );
            upload.up_total = 1024 + (step - 6) * 1_048_576;
            assert_eq!(
                tracker.on_connection_record(&upload, t0 + Duration::from_secs(5 * step)),
                None
            );
        }
    }
}
