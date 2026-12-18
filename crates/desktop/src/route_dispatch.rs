//! Session lifecycle wiring for automatic ingress route dispatch and
//! anonymized 60s `route-reports` batch submission.
//!
//! - Loads `entry-route-cache.json` immediately on launch, sign-in, team
//!   switch, and profile load (stale cache stays usable for offline fallback).
//! - Refreshes `GET /api/v1/teams/{team_id}/route-dispatch` asynchronously on
//!   `ttl_seconds`, network changes, and soft-degradation failover switches.
//! - Triggers a throttled `proxy-profile` refresh whenever the dispatch plan
//!   references an `endpoint_key` absent from the current profile.
//! - Keeps manual `ingress_pins` at 100% priority (pins are never overwritten).
//! - Drains anonymized telemetry from active standard + enhanced/tunnel cores
//!   every 60s and submits up to 16 samples per batch via
//!   `POST /api/v1/teams/{team_id}/route-reports`, honoring `429 Retry-After`
//!   and exponential backoff while dropping old windows without accumulation.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use ppvpn_account::api::ApiError;
use ppvpn_account::route_dispatch::{
    NetworkType, RouteDispatchResponse, RouteReportSample, MAX_ROUTE_REPORT_SAMPLES,
};
use ppvpn_core::{RouteFailoverPolicy, RouteTelemetrySample};
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use crate::route_dispatch_cache::{self, CachedRouteDispatch};
use crate::session::ClientRef;
use crate::Client;

/// Minimum spacing between `proxy-profile` refreshes triggered by unknown
/// `endpoint_key`s in a route-dispatch plan.
const UNKNOWN_ENDPOINT_REFRESH_COOLDOWN: Duration = Duration::from_secs(60);
/// Minimum spacing between route-dispatch refreshes triggered by ingress
/// failover switches.
const FAILOVER_REFRESH_COOLDOWN: Duration = Duration::from_secs(15);
/// Minimum / maximum sleep interval for the background route-dispatch loop.
const MIN_DISPATCH_TTL: Duration = Duration::from_secs(30);
const MAX_DISPATCH_TTL: Duration = Duration::from_secs(3600);
const DEFAULT_DISPATCH_RETRY: Duration = Duration::from_secs(60);
/// Periodic `route-reports` flush window.
const REPORT_WINDOW_INTERVAL: Duration = Duration::from_secs(60);
/// Exponential backoff bounds for `route-reports` on `429` or offline errors.
const REPORT_BACKOFF_INITIAL_SECS: u64 = 60;
const REPORT_BACKOFF_MAX_SECS: u64 = 600;

/// Effective ordered ingress map and failover policy pushed into every core
/// `ApplyProfile` call.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct AppliedRouteDispatch {
    pub(crate) ingress_order: HashMap<String, Vec<String>>,
    pub(crate) policy: Option<RouteFailoverPolicy>,
}

/// Shared cell holding the active [`AppliedRouteDispatch`] across `Client`,
/// `StandardCore`, `Enhanced`, and `TunnelMode` (mirrors `PinsCell`).
#[derive(Clone, Debug, Default)]
pub(crate) struct RouteDispatchCell(Arc<Mutex<AppliedRouteDispatch>>);

impl RouteDispatchCell {
    pub(crate) fn get(&self) -> AppliedRouteDispatch {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Replaces the value and returns `true` if it actually changed.
    pub(crate) fn set(&self, next: AppliedRouteDispatch) -> bool {
        let mut guard = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *guard == next {
            return false;
        }
        *guard = next;
        true
    }
}

/// Internal state owned by [`Client`] for route dispatch refresh & telemetry
/// reporting.
pub(crate) struct RouteDispatchController {
    cached: Option<CachedRouteDispatch>,
    last_unknown_profile_refresh: Option<Instant>,
    last_failover_refresh: Option<Instant>,
    network_type: NetworkType,
    report_backoff_until: Option<Instant>,
    report_backoff_secs: u64,
    refresh_notify: Arc<Notify>,
    refresh_task: Option<JoinHandle<()>>,
    report_task: Option<JoinHandle<()>>,
}

impl Default for RouteDispatchController {
    fn default() -> Self {
        Self {
            cached: None,
            last_unknown_profile_refresh: None,
            last_failover_refresh: None,
            network_type: NetworkType::Unknown,
            report_backoff_until: None,
            report_backoff_secs: 0,
            refresh_notify: Arc::new(Notify::new()),
            refresh_task: None,
            report_task: None,
        }
    }
}

/// Converts a backend [`RouteDispatchResponse`] into the core's normalized
/// [`RouteFailoverPolicy`] including per-endpoint latency thresholds.
pub(crate) fn to_core_policy(dispatch: &RouteDispatchResponse) -> RouteFailoverPolicy {
    let mut thresholds = HashMap::new();
    for instance in &dispatch.instances {
        if instance.primary.entry_latency_threshold_ms > 0 {
            thresholds.insert(
                instance.primary.endpoint_key.clone(),
                instance.primary.entry_latency_threshold_ms,
            );
        }
        for backup in &instance.backups {
            if backup.entry_latency_threshold_ms > 0 {
                thresholds.insert(
                    backup.endpoint_key.clone(),
                    backup.entry_latency_threshold_ms,
                );
            }
        }
    }
    RouteFailoverPolicy {
        min_dwell_seconds: dispatch.policy.min_dwell_seconds,
        recovery_hysteresis_seconds: dispatch.policy.recovery_hysteresis_seconds,
        handshake_timeout_ms: dispatch.policy.handshake_timeout_ms,
        stall_window_seconds: dispatch.policy.stall_window_seconds,
        stall_min_bps: dispatch.policy.stall_min_bps,
        entry_latency_thresholds_ms: thresholds,
    }
    .normalized()
}

/// Maps `ppvpn_core::NetworkKind` (from OS/mobile network notifications) to
/// `ppvpn_account::route_dispatch::NetworkType`.
pub(crate) fn map_network_kind(kind: Option<ppvpn_core::NetworkKind>) -> NetworkType {
    match kind {
        Some(ppvpn_core::NetworkKind::Wifi) => NetworkType::Wifi,
        Some(ppvpn_core::NetworkKind::Cellular) => NetworkType::Cellular,
        Some(ppvpn_core::NetworkKind::Ethernet) => NetworkType::Wired,
        _ => NetworkType::Unknown,
    }
}

/// Computes the next backoff interval for `route-reports` after a `429` or
/// transient/offline error. Honors server `Retry-After` when present.
pub(crate) fn next_report_backoff(
    current_secs: u64,
    retry_after: Option<Duration>,
) -> (u64, Duration) {
    let exp = if current_secs == 0 {
        REPORT_BACKOFF_INITIAL_SECS
    } else {
        current_secs.saturating_mul(2).min(REPORT_BACKOFF_MAX_SECS)
    };
    let wait = match retry_after {
        Some(server) if server.as_secs() > 0 => {
            Duration::from_secs(server.as_secs().clamp(1, REPORT_BACKOFF_MAX_SECS))
        }
        _ => Duration::from_secs(exp),
    };
    (exp, wait)
}

/// Merges anonymized telemetry drained from standard and enhanced/tunnel cores
/// by `endpoint_key`, attaches `network_type`, and truncates to the 16-sample
/// batch cap. Strictly zero IP/PII.
pub(crate) fn merge_telemetry_samples(
    samples: Vec<RouteTelemetrySample>,
    network_type: NetworkType,
) -> Vec<RouteReportSample> {
    let mut merged: BTreeMap<String, RouteReportSample> = BTreeMap::new();
    for sample in samples {
        merged
            .entry(sample.endpoint_key.clone())
            .and_modify(|existing| {
                existing.attempts = existing.attempts.saturating_add(sample.attempts);
                existing.successes = existing.successes.saturating_add(sample.successes);
                existing.handshake_timeouts = existing
                    .handshake_timeouts
                    .saturating_add(sample.handshake_timeouts);
                existing.stall_events = existing.stall_events.saturating_add(sample.stall_events);
                existing.rtt_p50_ms = if existing.rtt_p50_ms == 0 {
                    sample.rtt_p50_ms
                } else if sample.rtt_p50_ms == 0 {
                    existing.rtt_p50_ms
                } else {
                    existing.rtt_p50_ms.max(sample.rtt_p50_ms)
                };
                existing.rtt_p90_ms = existing.rtt_p90_ms.max(sample.rtt_p90_ms);
                existing.download_bps_p50 = if existing.download_bps_p50 == 0 {
                    sample.download_bps_p50
                } else if sample.download_bps_p50 == 0 {
                    existing.download_bps_p50
                } else {
                    existing.download_bps_p50.min(sample.download_bps_p50)
                };
                existing.window_seconds = existing.window_seconds.max(sample.window_seconds);
                existing.loss_ppm = if existing.attempts == 0 {
                    0
                } else {
                    let failed = existing.attempts.saturating_sub(existing.successes);
                    let ppm = (u64::from(failed) * 1_000_000) / u64::from(existing.attempts);
                    u32::try_from(ppm.min(1_000_000)).unwrap_or(1_000_000)
                };
            })
            .or_insert_with(|| RouteReportSample {
                endpoint_key: sample.endpoint_key,
                sampled_at: sample.sampled_at,
                window_seconds: sample.window_seconds,
                network_type,
                attempts: sample.attempts,
                successes: sample.successes,
                handshake_timeouts: sample.handshake_timeouts,
                rtt_p50_ms: sample.rtt_p50_ms,
                rtt_p90_ms: sample.rtt_p90_ms,
                loss_ppm: sample.loss_ppm,
                download_bps_p50: sample.download_bps_p50,
                stall_events: sample.stall_events,
            });
    }
    merged
        .into_values()
        .take(MAX_ROUTE_REPORT_SAMPLES)
        .collect()
}

impl Client {
    fn route_dispatch_ctrl(&self) -> std::sync::MutexGuard<'_, RouteDispatchController> {
        self.route_dispatch_ctrl
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn current_team_id(&self) -> Option<String> {
        self.snapshot
            .lock()
            .ok()
            .and_then(|s| s.team.as_ref().map(|t| t.id.clone()))
    }

    /// Loads cached `entry-route-cache.json` (even if expired, for offline
    /// fallback), projects ordered ingress keys onto the current profile's
    /// nodes, and updates `route_dispatch_cell`. Returns `true` if the cache
    /// exists and is still within its TTL.
    pub(crate) fn sync_route_dispatch_from_cache(&self, session: u64) -> bool {
        let Some(team_id) = self.current_team_id() else {
            return false;
        };
        let cached = {
            let mut ctrl = self.route_dispatch_ctrl();
            let reuse = ctrl
                .cached
                .as_ref()
                .is_some_and(|c| c.api_base == self.config.api_base && c.team_id == team_id);
            if !reuse {
                ctrl.cached = route_dispatch_cache::load(
                    &self.config.data_dir,
                    &self.config.api_base,
                    &team_id,
                );
            }
            ctrl.cached.clone()
        };
        let Some(cached) = cached else {
            if self
                .route_dispatch_cell
                .set(AppliedRouteDispatch::default())
            {
                self.spawn_reapply_route_dispatch();
            }
            return false;
        };
        let is_fresh = cached.is_fresh(SystemTime::now());
        self.apply_cached_route_dispatch(session, &cached);
        is_fresh
    }

    fn apply_cached_route_dispatch(&self, session: u64, cached: &CachedRouteDispatch) {
        let nodes = self.profile_nodes();
        if nodes.is_empty() {
            return;
        }
        let plan = cached.ordered_ingress_keys_for_nodes(&nodes);
        let policy = to_core_policy(&cached.dispatch);
        let changed = self.route_dispatch_cell.set(AppliedRouteDispatch {
            ingress_order: plan.ingress_order,
            policy: Some(policy),
        });
        if changed {
            self.spawn_reapply_route_dispatch();
        }
        if plan.has_unknown_endpoint {
            self.maybe_refresh_profile_for_unknown_endpoint(session);
        }
    }

    fn spawn_reapply_route_dispatch(&self) {
        let weak = self.this.clone();
        self.runtime.spawn(async move {
            let Some(client) = ClientRef::upgrade(&weak) else {
                return;
            };
            if client.is_shut_down() {
                return;
            }
            if let Err(error) = client.standard.reapply().await {
                tracing::debug!("route dispatch: standard core reapply: {error:?}");
            }
            let tunnel_res = match &client.tunnel {
                Some(tunnel) => tunnel.reapply().await,
                None => client.enhanced.reapply().await,
            };
            if let Err(error) = tunnel_res {
                tracing::debug!("route dispatch: enhanced core reapply: {error:?}");
            }
        });
    }

    fn maybe_refresh_profile_for_unknown_endpoint(&self, session: u64) {
        let should_refresh = {
            let mut ctrl = self.route_dispatch_ctrl();
            let now = Instant::now();
            let cooled = ctrl.last_unknown_profile_refresh.is_none_or(|last| {
                now.saturating_duration_since(last) >= UNKNOWN_ENDPOINT_REFRESH_COOLDOWN
            });
            if cooled {
                ctrl.last_unknown_profile_refresh = Some(now);
            }
            cooled
        };
        if !should_refresh {
            return;
        }
        let weak = self.this.clone();
        self.runtime.spawn(async move {
            let Some(client) = ClientRef::upgrade(&weak) else {
                return;
            };
            if !client.session_is(session) || client.is_shut_down() {
                return;
            }
            tracing::info!(
                "route dispatch: unknown endpoint_key detected, refreshing proxy-profile"
            );
            let _ = client.refresh_profile_now().await;
        });
    }

    /// Fetches `GET /api/v1/teams/{team_id}/route-dispatch`, persists the
    /// cache, and projects the updated ingress order onto active cores. On
    /// network failure or error, keeps any existing stale cache intact.
    pub(crate) async fn refresh_route_dispatch_once(&self, session: u64, force: bool) -> Duration {
        if !self.session_is(session) || self.is_shut_down() {
            return DEFAULT_DISPATCH_RETRY;
        }
        let Some(team_id) = self.current_team_id() else {
            return DEFAULT_DISPATCH_RETRY;
        };
        let (is_fresh, ttl_secs, network_type) = {
            let ctrl = self.route_dispatch_ctrl();
            let fresh = ctrl
                .cached
                .as_ref()
                .filter(|c| c.api_base == self.config.api_base && c.team_id == team_id)
                .map(|c| (c.is_fresh(SystemTime::now()), c.dispatch.ttl_seconds));
            match fresh {
                Some((true, ttl)) => (true, ttl, ctrl.network_type),
                Some((false, ttl)) => (false, ttl, ctrl.network_type),
                None => (false, DEFAULT_DISPATCH_RETRY.as_secs(), ctrl.network_type),
            }
        };
        if !force && is_fresh {
            return Duration::from_secs(ttl_secs).clamp(MIN_DISPATCH_TTL, MAX_DISPATCH_TTL);
        }
        let team_for_req = team_id.clone();
        let result = self
            .bearer_api(session, move |token| {
                let team = team_for_req.clone();
                async move {
                    self.auth
                        .api()
                        .route_dispatch(&token, &team, None, Some(network_type))
                        .await
                }
            })
            .await;
        match result {
            Ok(dispatch) => {
                let now = SystemTime::now();
                let ttl = Duration::from_secs(dispatch.ttl_seconds)
                    .clamp(MIN_DISPATCH_TTL, MAX_DISPATCH_TTL);
                route_dispatch_cache::save(
                    &self.config.data_dir,
                    &self.config.api_base,
                    &team_id,
                    &dispatch,
                    now,
                );
                let cached = route_dispatch_cache::load(
                    &self.config.data_dir,
                    &self.config.api_base,
                    &team_id,
                );
                if let Some(cached) = cached {
                    self.route_dispatch_ctrl().cached = Some(cached.clone());
                    self.apply_cached_route_dispatch(session, &cached);
                }
                ttl
            }
            Err(error) => {
                // Keep stale cache intact for offline fallback.
                let retry = match &error {
                    crate::session::BearerApiError::Api(ApiError::Status {
                        retry_after: Some(d),
                        ..
                    }) => (*d).clamp(MIN_DISPATCH_TTL, MAX_DISPATCH_TTL),
                    _ => DEFAULT_DISPATCH_RETRY,
                };
                tracing::debug!(
                    retry_secs = retry.as_secs(),
                    "route dispatch: refresh failed, keeping cached order ({error:?})"
                );
                retry
            }
        }
    }

    /// Starts the session's background `route-dispatch` TTL refresh loop and
    /// 60s `route-reports` batch submission loop.
    pub(crate) fn spawn_route_dispatch_tasks(&self, session: u64) {
        // Sequential mock servers in unrelated session/cores unit tests only
        // script profile/team endpoints; route-dispatch unit tests drive
        // `refresh_route_dispatch_once` and `flush_route_reports_once` directly.
        if cfg!(test) {
            return;
        }
        let notify = self.route_dispatch_ctrl().refresh_notify.clone();

        let weak_refresh = self.this.clone();
        let notify_refresh = notify.clone();
        let refresh_task = self.runtime.spawn(async move {
            loop {
                let Some(client) = ClientRef::upgrade(&weak_refresh) else {
                    return;
                };
                if !client.session_is(session) || client.is_shut_down() {
                    return;
                }
                let sleep_for = client.refresh_route_dispatch_once(session, false).await;
                drop(client);
                tokio::select! {
                    () = tokio::time::sleep(sleep_for) => {}
                    () = notify_refresh.notified() => {
                        let Some(client) = ClientRef::upgrade(&weak_refresh) else {
                            return;
                        };
                        if !client.session_is(session) || client.is_shut_down() {
                            return;
                        }
                        let _ = client.refresh_route_dispatch_once(session, true).await;
                    }
                }
            }
        });

        let weak_report = self.this.clone();
        let report_task = self.runtime.spawn(async move {
            loop {
                tokio::time::sleep(REPORT_WINDOW_INTERVAL).await;
                let Some(client) = ClientRef::upgrade(&weak_report) else {
                    return;
                };
                if !client.session_is(session) || client.is_shut_down() {
                    return;
                }
                client.flush_route_reports_once(session).await;
            }
        });

        let mut ctrl = self.route_dispatch_ctrl();
        if let Some(prev) = ctrl.refresh_task.replace(refresh_task) {
            prev.abort();
        }
        if let Some(prev) = ctrl.report_task.replace(report_task) {
            prev.abort();
        }
    }

    /// Drains anonymized route telemetry from active standard + enhanced/tunnel
    /// cores and posts one batch (up to 16 samples) to `route-reports`. Drops
    /// samples when in backoff or on error so memory never accumulates.
    pub(crate) async fn flush_route_reports_once(&self, session: u64) {
        let Some(team_id) = self.current_team_id() else {
            return;
        };
        let (in_backoff, network_type) = {
            let ctrl = self.route_dispatch_ctrl();
            let now = Instant::now();
            let blocked = ctrl.report_backoff_until.is_some_and(|until| now < until);
            (blocked, ctrl.network_type)
        };

        // Always drain active cores so old windows are discarded even while
        // backed off or offline (prevents unbounded backlog).
        let mut raw_samples = Vec::new();
        if let Ok(transport) = self.standard.transport() {
            if let Ok(samples) = crate::core_ipc::drain_route_telemetry(transport.as_ref()).await {
                raw_samples.extend(samples);
            }
        }
        let enhanced_samples = match &self.tunnel {
            Some(tunnel) => tunnel.drain_route_telemetry().await,
            None => self.enhanced.drain_route_telemetry().await,
        };
        raw_samples.extend(enhanced_samples);

        if in_backoff || raw_samples.is_empty() {
            return;
        }
        let batch = merge_telemetry_samples(raw_samples, network_type);
        if batch.is_empty() {
            return;
        }

        let team_for_req = team_id.clone();
        let result = self
            .bearer_api(session, move |token| {
                let team = team_for_req.clone();
                let batch = batch.clone();
                async move { self.auth.api().route_reports(&token, &team, &batch).await }
            })
            .await;

        let mut ctrl = self.route_dispatch_ctrl();
        match result {
            Ok(_) => {
                ctrl.report_backoff_secs = 0;
                ctrl.report_backoff_until = None;
            }
            Err(error) => {
                let (retry_after, rate_limited) = match &error {
                    crate::session::BearerApiError::Api(api_err) => {
                        (api_err.retry_after(), api_err.is_rate_limited())
                    }
                    crate::session::BearerApiError::Session(_) => (None, false),
                };
                let (next_secs, wait) = next_report_backoff(ctrl.report_backoff_secs, retry_after);
                ctrl.report_backoff_secs = next_secs;
                ctrl.report_backoff_until = Some(Instant::now() + wait);
                tracing::debug!(
                    backoff_secs = wait.as_secs(),
                    rate_limited,
                    "route reports: submission failed, dropping window and backing off ({error:?})"
                );
            }
        }
    }

    /// Called when the host reports an OS network change; refreshes
    /// `route-dispatch` asynchronously with the updated `NetworkType`.
    pub(crate) fn on_route_dispatch_network_change(&self, network_type: NetworkType) {
        let notify = {
            let mut ctrl = self.route_dispatch_ctrl();
            ctrl.network_type = network_type;
            ctrl.refresh_notify.clone()
        };
        notify.notify_one();
    }

    /// Called when the monitor observes an automatic ingress failover switch on
    /// a non-pinned node; triggers a throttled async `route-dispatch` refresh.
    pub(crate) fn on_ingress_failover_detected(&self) {
        let notify = {
            let mut ctrl = self.route_dispatch_ctrl();
            let now = Instant::now();
            let cooled = ctrl.last_failover_refresh.is_none_or(|last| {
                now.saturating_duration_since(last) >= FAILOVER_REFRESH_COOLDOWN
            });
            if !cooled {
                return;
            }
            ctrl.last_failover_refresh = Some(now);
            ctrl.refresh_notify.clone()
        };
        notify.notify_one();
    }

    /// Wakes the refresh loop immediately (e.g. after team switch or profile
    /// load).
    pub(crate) fn trigger_route_dispatch_refresh(&self) {
        let notify = self.route_dispatch_ctrl().refresh_notify.clone();
        notify.notify_one();
    }

    /// Clears route dispatch state on session end or team switch.
    pub(crate) fn clear_route_dispatch(&self, remove_file: bool) {
        {
            let mut ctrl = self.route_dispatch_ctrl();
            if let Some(task) = ctrl.refresh_task.take() {
                task.abort();
            }
            if let Some(task) = ctrl.report_task.take() {
                task.abort();
            }
            ctrl.cached = None;
            ctrl.last_unknown_profile_refresh = None;
            ctrl.last_failover_refresh = None;
            ctrl.report_backoff_until = None;
            ctrl.report_backoff_secs = 0;
        }
        self.route_dispatch_cell
            .set(AppliedRouteDispatch::default());
        if remove_file {
            route_dispatch_cache::remove(&self.config.data_dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use ppvpn_account::route_dispatch::{
        RouteDispatchEntry, RouteDispatchInstance, RouteDispatchPolicy, RouteHealthState,
        RouteReportsRequest,
    };

    use super::*;

    fn telemetry(ep: &str, attempts: u32, successes: u32, rtt_p50: u32) -> RouteTelemetrySample {
        RouteTelemetrySample {
            endpoint_key: ep.into(),
            sampled_at: "2026-12-18T12:00:00Z".into(),
            window_seconds: 60,
            attempts,
            successes,
            handshake_timeouts: attempts.saturating_sub(successes),
            rtt_p50_ms: rtt_p50,
            rtt_p90_ms: rtt_p50 + 20,
            loss_ppm: 0,
            download_bps_p50: 500_000,
            stall_events: 1,
        }
    }

    #[test]
    fn merge_telemetry_combines_cores_enforces_16_cap_and_contains_zero_pii() {
        let mut raw = vec![telemetry("ep-00", 4, 3, 40), telemetry("ep-00", 6, 5, 60)];
        for i in 1..25 {
            raw.push(telemetry(&format!("ep-{i:02}"), 2, 2, 30));
        }
        let batch = merge_telemetry_samples(raw, NetworkType::Wifi);
        assert_eq!(batch.len(), MAX_ROUTE_REPORT_SAMPLES);
        assert_eq!(batch[0].endpoint_key, "ep-00");
        assert_eq!(batch[0].attempts, 10);
        assert_eq!(batch[0].successes, 8);
        assert_eq!(batch[0].handshake_timeouts, 2);
        assert_eq!(batch[0].loss_ppm, 200_000);
        assert_eq!(batch[0].stall_events, 2);
        assert_eq!(batch[0].network_type, NetworkType::Wifi);

        let req = RouteReportsRequest::from_samples_truncated(&batch);
        let value = serde_json::to_value(&req.samples[0]).unwrap();
        let obj = value.as_object().unwrap();
        for forbidden in ["ip", "client_ip", "user_id", "device_id", "email", "host"] {
            assert!(
                !obj.contains_key(forbidden),
                "unexpected PII field {forbidden}"
            );
        }
    }

    #[test]
    fn report_backoff_honors_retry_after_and_exponentially_caps_at_600s() {
        let (s1, w1) = next_report_backoff(0, None);
        assert_eq!((s1, w1), (60, Duration::from_secs(60)));
        let (s2, w2) = next_report_backoff(s1, None);
        assert_eq!((s2, w2), (120, Duration::from_secs(120)));
        let (s3, w3) = next_report_backoff(s2, Some(Duration::from_secs(45)));
        assert_eq!((s3, w3), (240, Duration::from_secs(45)));
        let (s4, w4) = next_report_backoff(480, None);
        assert_eq!((s4, w4), (600, Duration::from_secs(600)));
        // Excessive Retry-After is capped to 600s.
        let (_, w5) = next_report_backoff(60, Some(Duration::from_secs(9999)));
        assert_eq!(w5, Duration::from_secs(600));
    }

    #[test]
    fn to_core_policy_maps_thresholds_and_fills_safe_defaults_for_zeroes() {
        let dispatch = RouteDispatchResponse {
            schema_version: 1,
            generated_at: "2026-12-18T12:00:00Z".into(),
            carrier: "ct".into(),
            period: "peak".into(),
            ttl_seconds: 300,
            policy: RouteDispatchPolicy {
                min_dwell_seconds: 0,
                recovery_hysteresis_seconds: 240,
                handshake_timeout_ms: 3000,
                stall_window_seconds: 15,
                stall_min_bps: 65536,
            },
            instances: vec![RouteDispatchInstance {
                instance_id: "inst-1".into(),
                node_id: "node-1".into(),
                entry_key: "hk".into(),
                ttl_seconds: 300,
                primary: RouteDispatchEntry {
                    endpoint_key: "ep-1".into(),
                    tier_rank: 1,
                    entry_latency_threshold_ms: 110,
                    health_state: RouteHealthState::Healthy,
                },
                backups: vec![RouteDispatchEntry {
                    endpoint_key: "ep-2".into(),
                    tier_rank: 2,
                    entry_latency_threshold_ms: 160,
                    health_state: RouteHealthState::Degraded,
                }],
            }],
        };
        let policy = to_core_policy(&dispatch);
        assert_eq!(policy.min_dwell_seconds, 90);
        assert_eq!(policy.recovery_hysteresis_seconds, 240);
        assert_eq!(policy.handshake_timeout_ms, 3000);
        assert_eq!(policy.stall_window_seconds, 15);
        assert_eq!(policy.stall_min_bps, 65536);
        assert_eq!(policy.latency_threshold_ms("ep-1"), 110);
        assert_eq!(policy.latency_threshold_ms("ep-2"), 160);
        assert_eq!(policy.latency_threshold_ms("ep-unknown"), 200);
    }
}
