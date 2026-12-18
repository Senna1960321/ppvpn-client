//! The instance handle (docs/host-integration.md, sections 3 and 4).
//!
//! The signatures are the contract hosts write against. Lifecycle calls
//! (apply, start, stop) run one at a time under `op`; what they leave is in
//! [`state::Live`], read by the queries under a short std lock, so a query
//! never waits on a lifecycle call. The runtime (sail, or the fake in tests)
//! sits behind [`Runtime`]. Calls not wired yet return
//! `CORE_OPERATION_FAILED` ("not implemented").

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use chrono::{DateTime, Utc};
use tokio::task::JoinHandle;

use crate::config::{EngineConfig, LogLevel, Role};
use crate::error::{codes, Error};
use crate::event::{Event, EventKind, EventReceiver, LogReceiver};
use crate::mobile::NetworkState;
use crate::request::{validate_request, ApplyRequest, ApplyResult, RoutingMode};
use crate::runtime::sail::SailRuntime;
use crate::runtime::{Runtime, RuntimeError};
use crate::state_dir::StateDirLock;
use crate::status::{FatalReason, Status, SystemProxyStatus, TunRouting};
use crate::translate;
use crate::types::{
    AvailabilityResult, Connection, EntranceResult, LocalProxyCredential, LocalProxyMetadata,
    NodeInfo, ProbeAvailabilityRequest, ProbeEntrancesRequest, ShutdownReport, Traffic,
    VersionInfo,
};

mod bus;
mod cleanup;
mod fatal;
mod lifecycle;
#[cfg(test)]
mod lifecycle_tests;
mod logs;
mod network;
mod outbound_log;
mod pinned;
mod probes;
#[cfg(test)]
mod probes_tests;
mod proxy;
#[cfg(test)]
mod proxy_tests;
mod reads;
mod routing;
mod rule_sets;
mod selection;
#[cfg(test)]
mod selection_tests;
mod sleep;
#[cfg(test)]
mod sleep_tests;
mod state;
mod switch;
mod tun;

use bus::Bus;
pub(crate) use bus::Subscription;
pub use logs::tracing_layer;
use logs::Logs;
use state::Live;
#[cfg(test)]
pub(crate) use state::TunRoutingSignal;

/// The version of the local proxy contract (users, ports, metadata).
pub const LOCAL_PROXY_CONTRACT_VERSION: u32 = 1;

/// An instance (section 3): a reference-counted handle; clones are the same
/// instance. `Send + Sync`; every method may be called from any task.
/// Lifecycle calls are serialised inside; queries never wait on them.
#[derive(Clone)]
pub struct Engine {
    inner: Arc<Inner>,
}

struct Inner {
    config: EngineConfig,
    runtime: Arc<dyn Runtime>,
    /// Serialises the lifecycle calls.
    op: tokio::sync::Mutex<()>,
    live: Mutex<Live>,
    bus: Bus,
    /// Follows the runtime: group switches, its state, health.
    watcher: Mutex<Option<JoinHandle<()>>>,
    /// Held from `new` to `shutdown` (or the last handle's drop).
    state_dir: Mutex<Option<StateDirLock>>,
    /// The local proxy's state and the system proxy listener (Standard).
    proxies: Option<Mutex<proxy::Proxies>>,
    /// The instance's log lines, to its sink (section 10).
    log: Logs,
    tun: tun::TunState,
    network: network::NetworkState,
    /// Itself, for the tasks it starts from a `&self` (the cleanup at Fatal).
    this: std::sync::Weak<Inner>,
    /// The runtime's stop when it failed or panicked (#208).
    fatal: fatal::FatalCleanup,
    /// The host's reads, which keep the runtime's figures fresh.
    reads: reads::Reads,
    /// Direct failures logged at most once per destination per window.
    outbound_log: outbound_log::Limiter,
    /// Counts the kernels of this instance (Go's `gen`): one per start or
    /// restart, one per reload switch.
    kernel_gen: std::sync::atomic::AtomicU64,
    /// The Linux desktop TUN's routing guard while it runs.
    routing: routing::RoutingGuard,
    pinned: pinned::PinnedChecks,
    /// The lease of the host's last `sleep` (sleep.rs).
    sleep_lease: sleep::SleepLease,
    /// The profile's rule sets: cache, downloads, refresh.
    rule_sets: crate::rulesets::Manager,
    /// Set when `shutdown` begins: rule set downloads under way give up.
    closing: rule_sets::Closing,
    rule_set_inputs: Mutex<rule_sets::RuleSetInputs>,
    /// Soft-degradation ingress failover state machine and 60s telemetry window.
    route_failover: Mutex<crate::route_failover::RouteFailoverTracker>,
}

impl Drop for Inner {
    /// The last handle went: what `shutdown` would do, bounded and off the
    /// caller's runtime; the state_dir lock goes after it.
    fn drop(&mut self) {
        if let Some(watcher) = self.watcher.get_mut().ok().and_then(Option::take) {
            watcher.abort();
        }
        // Before the TUN's cleanup.
        self.routing.stop();
        let running = self
            .live
            .get_mut()
            .map(|live| (live.running || live.needs_stop) && !live.shut_down)
            .unwrap_or(false);
        let shut_down = self
            .live
            .get_mut()
            .map(|live| live.shut_down)
            .unwrap_or(true);
        if !shut_down {
            // The lock goes with the teardown: released when it is done.
            let steps = if running && self.guards_routing() {
                cleanup::tun_teardown_steps(&self.config)
            } else {
                Vec::new()
            };
            let parts = cleanup::Parts {
                runtime: running.then(|| self.runtime.clone()),
                steps,
                state_dir: self.state_dir.get_mut().ok().and_then(Option::take),
                secrets: self
                    .live
                    .get_mut()
                    .ok()
                    .and_then(|live| live.applied.as_ref())
                    .map(|a| translate::secrets(&a.translation.json))
                    .unwrap_or_default(),
                earlier: self.fatal_leftovers_now(),
            };
            cleanup::cleanup_on_drop(parts);
        }
    }
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("role", &self.inner.config.role)
            .finish_non_exhaustive()
    }
}

impl Engine {
    /// Creates an instance (section 3): sweeps what a previous one left,
    /// locks `state_dir`, reads or creates the local proxy state. Applies
    /// nothing and starts nothing. Errors known at creation are returned
    /// here (`PERMISSION_DENIED`, `WINTUN_UNAVAILABLE`, `STATE_DIR_IN_USE`,
    /// `TUN_INSTANCE_EXISTS`), never as `Fatal` later.
    pub async fn new(config: EngineConfig) -> Result<Engine, Error> {
        // A panic in sail fails the instance and leaves the host running
        // (section 7, CORE_PANICKED) only when panics unwind.
        const _: () = assert!(
            sail::embed::PANICS_ARE_CAUGHT,
            "ppvpn-core needs panic = \"unwind\": sail's panics would end the process"
        );
        tun::check(&config)?;
        logs::install();
        let log = Logs::new(&config.log)?;
        let state_dir = StateDirLock::acquire(&config.state_dir)?;
        log.span().in_scope(|| cleanup::sweep(&config))?;
        log.span().in_scope(crate::fdlimit::raise_and_log);
        give_back_freed_memory();
        let options = sail_options(&config)?
            .run_dir(cleanup::run_dir(&config))
            .runtime(sail_runtime());
        let runtime = SailRuntime::new(options).map_err(|e| e.to_error_on(config.platform))?;
        let engine = Engine::assemble(config, Arc::new(runtime), log)?;
        #[cfg(test)]
        engine
            .inner
            .routing
            .enabled
            .store(true, std::sync::atomic::Ordering::SeqCst);
        *engine.inner.state_dir.lock().expect("state dir lock") = Some(state_dir);
        engine.inner.start_local_dns().await?;
        Ok(engine)
    }

    /// An instance on `runtime` (tests: the fake), without the state_dir
    /// lock. Panics when the local proxy state cannot be opened.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn with_runtime(config: EngineConfig, runtime: Arc<dyn Runtime>) -> Engine {
        let log = Logs::new(&config.log).unwrap_or_else(|_| Logs::discard());
        Engine::assemble(config, runtime, log).expect("local proxy state")
    }

    fn assemble(
        config: EngineConfig,
        runtime: Arc<dyn Runtime>,
        log: Logs,
    ) -> Result<Engine, Error> {
        Self::assemble_with_rule_sets(config, runtime, log, crate::rulesets::Options::default())
    }

    fn assemble_with_rule_sets(
        config: EngineConfig,
        runtime: Arc<dyn Runtime>,
        log: Logs,
        rule_set_options: crate::rulesets::Options,
    ) -> Result<Engine, Error> {
        let proxies = proxy::Proxies::open(&config)?;
        log.attach(&runtime);
        let inner = Arc::new_cyclic(|weak| Inner {
            this: weak.clone(),
            fatal: fatal::FatalCleanup::default(),
            rule_sets: rule_sets::manager(&config, weak.clone(), rule_set_options),
            rule_set_inputs: Mutex::default(),
            route_failover: Mutex::default(),
            closing: rule_sets::Closing::default(),
            tun: tun::TunState::new(&config),
            network: network::NetworkState::default(),
            outbound_log: outbound_log::Limiter::default(),
            reads: reads::Reads::new(),
            kernel_gen: std::sync::atomic::AtomicU64::new(0),
            routing: routing::RoutingGuard::default(),
            pinned: pinned::PinnedChecks::default(),
            sleep_lease: sleep::SleepLease::default(),
            config,
            runtime,
            op: tokio::sync::Mutex::new(()),
            live: Mutex::default(),
            bus: Bus::default(),
            watcher: Mutex::new(None),
            state_dir: Mutex::new(None),
            proxies,
            log,
        });
        *inner.watcher.lock().expect("watcher") = lifecycle::spawn_watcher(&inner);
        Ok(Engine { inner })
    }

    /// Stops the whole instance (any handle may call it; idempotent): stops
    /// accepting, closes listeners and the TUN, removes its routing and DNS.
    /// At most 10 s; what could not be cleaned up in time is returned and
    /// logged. Afterwards lifecycle calls return `ENGINE_SHUT_DOWN`.
    pub async fn shutdown(&self) -> Result<ShutdownReport, Error> {
        let inner = &self.inner;
        inner.closing.close();
        if let Some(watcher) = inner.watcher.lock().expect("watcher").take() {
            watcher.abort();
        }
        // An apply or start in flight finishes first, within the limit.
        let deadline = tokio::time::Instant::now() + cleanup::SHUTDOWN_LIMIT;
        let op = tokio::time::timeout_at(deadline, inner.op.lock())
            .await
            .ok();
        // A runtime that failed or panicked was stopped then (#208): that
        // stop finishes first, within the limit, and what it left is
        // reported.
        let earlier = inner.fatal_leftovers(deadline).await;
        // Also a runtime that failed or panicked and is not stopped yet:
        // stopping it takes down what it opened (the TUN, its filters).
        let running = {
            let live = inner.live();
            live.running || live.needs_stop
        };
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        let steps = if running && inner.guards_routing() {
            cleanup::tun_teardown_steps(&inner.config)
        } else {
            Vec::new()
        };
        let parts = cleanup::Parts {
            runtime: running.then(|| inner.runtime.clone()),
            steps,
            // Released by the teardown when it is done: another instance
            // may take the directory once it is free.
            state_dir: inner.state_dir.lock().expect("state dir lock").take(),
            secrets: inner
                .live()
                .applied
                .as_ref()
                .map(|a| translate::secrets(&a.translation.json))
                .unwrap_or_default(),
            earlier,
        };
        // A sleeping re-probe or local proxy retry goes first; one under
        // way held `op` and is done.
        inner.network_stopped();
        inner.local_proxy_stopped();
        // Before the TUN closes: sail's cleanup must not be undone.
        inner.guard_stopped();
        inner.stop_pinned_checks();
        inner.cancel_dns_queries();
        inner.rule_sets.close();
        let report = cleanup::cleanup(parts, left).await;
        // Shut down before the operation lock goes, so nothing queued on it
        // (a re-probe, a lifecycle call) acts on the torn-down runtime.
        {
            let mut live = inner.live();
            if !live.shut_down {
                live.shut_down = true;
                live.running = false;
                live.clear_runtime();
                inner.settle(&mut live);
            }
        }
        drop(op);
        inner.bus.close();
        Ok(report)
    }

    /// Validates a request as `apply` would, without an instance (4.1).
    pub fn validate(request: &ApplyRequest) -> Result<(), Error> {
        validate_request(request, Utc::now()).map(|_| ())
    }

    /// Applies a profile with the host's routing mode, selection and pins,
    /// atomically (4.1).
    pub async fn apply(&self, request: ApplyRequest) -> Result<ApplyResult, Error> {
        self.inner.apply(request).await
    }

    /// Starts the applied profile; `PROFILE_NOT_APPLIED` without one (D1).
    pub async fn start(&self) -> Result<(), Error> {
        self.inner.start().await
    }

    /// Stops; the profile stays applied (`Configured`). Idempotent.
    pub async fn stop(&self) -> Result<(), Error> {
        self.inner.stop().await
    }

    /// Selects the node of new connections; the host persists it (4.3).
    pub async fn select_node(&self, node_id: &str) -> Result<(), Error> {
        self.inner.select_node(node_id).await
    }

    /// Pins a node to one ingress, or back to automatic with `None` (4.3).
    pub async fn pin_ingress(
        &self,
        node_id: &str,
        endpoint_key: Option<&str>,
    ) -> Result<(), Error> {
        self.inner.pin_ingress(node_id, endpoint_key).await
    }

    /// The system goes to sleep (4.7): sail's timed checks and updates
    /// wait until `wake`. Nothing while not running. A `wake` that does not
    /// come within a minute awake is done by the instance itself.
    pub async fn sleep(&self) {
        self.inner.host_sleep();
    }

    /// The system woke (4.7): after a sleep of 2 minutes or more sail closes
    /// its idle carriers and the groups test their members again; a shorter
    /// one closes nothing. Nothing without a `sleep` of this run before it.
    pub async fn wake(&self) {
        self.inner.host_wake();
    }

    /// The network the host is on (section 11): mobile hosts push it at
    /// start and at each change, `NetworkState::offline()` included. Kept,
    /// and given to sail at each start of the runtime; sail then goes by it
    /// instead of its own detection, and a change is seen as sail's are
    /// (NetworkChanged, the offline state). `CORE_OPERATION_FAILED` on a
    /// desktop platform, where sail's own monitor is the source.
    pub fn set_network_state(&self, state: NetworkState) -> Result<(), Error> {
        self.inner.admit()?;
        if !crate::mobile::mobile(self.inner.config.platform) {
            return Err(Error::new(
                codes::CORE_OPERATION_FAILED,
                false,
                "only iOS and Android hosts push the network",
            ));
        }
        self.inner.set_host_network(&state);
        Ok(())
    }

    /// The authoritative snapshot (section 5).
    pub fn status(&self) -> Status {
        self.inner.host_read();
        let config = &self.inner.config;
        let rule_sets = self.inner.rule_set_statuses();
        let live = self.inner.live();
        let (local_proxy, system_proxy) = (
            self.inner.local_proxy_status(live.running),
            self.inner.system_proxy_status(live.running),
        );
        let applied = live.applied.as_ref();
        Status {
            state: live.state.clone(),
            revision: applied.map(|a| a.profile.revision.clone()),
            routing_mode: applied.map(|a| a.mode),
            selected_node_id: applied.map(|a| a.selected.clone()),
            node_count: applied.map_or(0, |a| a.profile.nodes.len() as u32),
            selected_ingress: live.selected_ingress(),
            nodes: live.node_statuses(),
            system_proxy,
            local_proxy,
            tun_routing: (config.role == Role::Tun)
                .then_some(live.tun_routing.unwrap_or(TunRouting::Ok)),
            replaced_routes: live.replaced_routes.clone(),
            dropped_log_lines: self.inner.log.dropped(),
            rule_sets,
            ..Status::default()
        }
    }

    /// The applied profile's nodes (`list-nodes`); empty without one.
    pub fn nodes(&self) -> Vec<NodeInfo> {
        let live = self.inner.live();
        live.applied
            .as_ref()
            .map(|a| a.profile.nodes.iter().map(selection::node_info).collect())
            .unwrap_or_default()
    }

    /// The selected node (`get-selected-node`); None without a profile.
    pub fn selected_node(&self) -> Option<NodeInfo> {
        let live = self.inner.live();
        let applied = live.applied.as_ref()?;
        applied.node(&applied.selected).map(selection::node_info)
    }

    /// Cumulative bytes as last read from the runtime (every second while
    /// running); `measured_at` is when. Never read yet: zero bytes at the
    /// Unix epoch, older than any moment a host compares it with, never a
    /// figure that looks fresh.
    pub fn traffic(&self) -> Traffic {
        self.inner.host_read();
        let live = self.inner.live();
        Traffic {
            upload_bytes: live.traffic.upload_bytes,
            download_bytes: live.traffic.download_bytes,
            measured_at: live.traffic_at.unwrap_or(DateTime::<Utc>::UNIX_EPOCH),
        }
    }

    /// The open connections as last read from the runtime (every second
    /// while running), each with the node its outbound chain goes through
    /// (empty: direct).
    pub fn connections(&self) -> Vec<Connection> {
        self.inner.host_read();
        let live = self.inner.live();
        let nodes = live.applied.as_ref().map(|a| &a.translation.outbound_nodes);
        live.connections
            .iter()
            .map(|c| Connection {
                id: c.id.to_string(),
                node_id: nodes
                    .and_then(|nodes| c.chain.iter().find_map(|tag| nodes.get(tag)))
                    .cloned()
                    .unwrap_or_default(),
                network: c.network.clone(),
                destination: c.destination.clone(),
                upload_bytes: c.upload_bytes,
                download_bytes: c.download_bytes,
                started_at: DateTime::<Utc>::from(c.started),
            })
            .collect()
    }

    /// Drains anonymized per-endpoint route telemetry aggregated since the
    /// previous drain (strictly zero IP/PII).
    pub fn drain_route_telemetry(&self) -> Vec<crate::route_failover::RouteTelemetrySample> {
        self.inner
            .route_failover
            .lock()
            .expect("route_failover")
            .drain_telemetry(now())
    }

    /// Versions; hosts show them in diagnostics.
    pub fn version() -> VersionInfo {
        VersionInfo {
            core_version: env!("CARGO_PKG_VERSION").into(),
            sail_version: sail::embed::BUILD.version.into(),
            sail_commit: sail::embed::BUILD.commit.into(),
            profile_schema_version: crate::profile::CURRENT_SCHEMA_VERSION as u32,
            local_proxy_contract_version: LOCAL_PROXY_CONTRACT_VERSION,
        }
    }

    /// Entrance probes (4.5), directly, of the applied profile's ingresses;
    /// `NO_DEFAULT_INTERFACE` (retryable) offline.
    pub async fn probe_entrances(
        &self,
        request: ProbeEntrancesRequest,
    ) -> Result<Vec<EntranceResult>, Error> {
        self.inner.admit()?;
        self.inner
            .probe_entrances(
                request,
                &crate::probe::SystemNet::protected(self.inner.config.socket_protect.clone()),
            )
            .await
    }

    /// An availability probe through the node's outbound (4.5):
    /// `LOCAL_PROXY_DISABLED` on an instance without a local proxy (a TUN
    /// instance too, as Go), then `PROFILE_NOT_APPLIED`, `CORE_NOT_RUNNING`.
    pub async fn probe_availability(
        &self,
        request: ProbeAvailabilityRequest,
    ) -> Result<AvailabilityResult, Error> {
        self.inner.admit()?;
        self.standard()?;
        self.inner.probe_availability(request).await
    }

    /// Local proxy endpoints without secrets (4.6): one per node of the
    /// applied profile, then the routed user.
    pub fn local_proxy_metadata(&self) -> Result<Vec<LocalProxyMetadata>, Error> {
        self.standard()?;
        self.inner.local_proxy_metadata()
    }

    /// A per-node credential (4.6); `NODE_NOT_FOUND` for a node the applied
    /// profile does not have (any before the first apply).
    pub fn local_proxy_credential(&self, node_id: &str) -> Result<LocalProxyCredential, Error> {
        self.standard()?;
        self.inner.local_proxy_credential(node_id)
    }

    /// The routed user's credential; its username is the bare prefix (4.6).
    /// Readable right after `new`.
    pub fn local_proxy_routed_credential(&self) -> Result<LocalProxyCredential, Error> {
        self.standard()?;
        self.inner.local_proxy_routed_credential()
    }

    /// Opens or closes the unauthenticated loopback listener for OS proxy
    /// settings (7891); the OS settings are the host's (4.6).
    pub async fn set_system_proxy_listener(
        &self,
        enabled: bool,
    ) -> Result<SystemProxyStatus, Error> {
        self.inner.admit()?;
        if self.inner.config.role != Role::Standard || !self.inner.config.system_proxy {
            return Err(proxy::system_proxy_unavailable());
        }
        self.inner.set_system_proxy_listener(enabled).await
    }

    /// Subscribes to `kinds` (section 6): one bounded buffer per kind, a
    /// `Lagged` item when this receiver fell behind on one.
    pub fn subscribe(&self, kinds: &[EventKind]) -> EventReceiver {
        EventReceiver {
            subscription: self.inner.bus.subscribe(kinds),
        }
    }

    /// The log lines, with `LogSink::Channel` (section 10): bounded, taken
    /// once; a second call, or another sink, gets a closed receiver.
    pub fn logs(&self) -> LogReceiver {
        self.inner.log.receiver()
    }

    /// Simulates a default-interface change (`None`: offline) in tests;
    /// live runs follow sail's network events via `on_network_change`.
    #[cfg(test)]
    pub(crate) fn on_network(&self, interface: Option<(&str, u32)>) {
        self.inner.on_network(interface);
    }

    /// The TUN routing guard's report, as the guard sends it (tests).
    #[cfg(test)]
    pub(crate) fn on_tun_routing(&self, signal: TunRoutingSignal) {
        self.inner.on_tun_routing(signal);
    }

    /// Turns the Linux TUN routing guard and teardown on for an engine built
    /// with `with_runtime` over a real `SailRuntime` (netns fault tests).
    #[cfg(all(test, target_os = "linux", feature = "fault-injection"))]
    pub(crate) fn enable_routing_for_test(&self) {
        self.inner
            .routing
            .enabled
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn standard(&self) -> Result<(), Error> {
        if self.inner.config.role != Role::Standard || self.inner.config.local_proxy.is_none() {
            return Err(proxy::local_proxy_disabled());
        }
        Ok(())
    }
}

impl Inner {
    fn live(&self) -> MutexGuard<'_, Live> {
        self.live.lock().expect("live")
    }

    fn publish(&self, event: Event) {
        self.bus.publish(event);
    }

    /// Reports the state `live` now makes, if it changed (StateChanged).
    fn settle(&self, live: &mut Live) {
        let state = live.state_now();
        if state != live.state {
            let previous = std::mem::replace(&mut live.state, state.clone());
            self.publish(Event::StateChanged {
                at: now(),
                state,
                previous,
            });
        }
    }

    /// Whether a lifecycle call may run.
    fn admit(&self) -> Result<(), Error> {
        let live = self.live();
        if live.shut_down {
            return Err(shut_down());
        }
        if live.fatal.is_some() {
            return Err(Error::new(
                codes::ENGINE_FATAL,
                false,
                "the instance is fatal: drop it and create another",
            ));
        }
        Ok(())
    }

    /// The Engine's error for a runtime's; a panic in sail makes the
    /// instance Fatal.
    fn runtime_error(&self, error: &RuntimeError) -> Error {
        if error.code == "panicked" {
            let mut live = self.live();
            live.running = false;
            live.run += 1;
            live.clear_runtime();
            live.fatal = Some(FatalReason::Panic);
            self.settle(&mut live);
            drop(live);
            self.guard_stopped();
            self.stop_pinned_checks();
            self.fatal_cleanup();
        }
        error.to_error_on(self.config.platform)
    }

    /// The translation inputs of this instance. The local proxy, the system
    /// proxy listener, rule sets and the TUN are wired by their own modules;
    /// until then they are left out.
    fn options(
        &self,
        mode: RoutingMode,
        selected: &str,
        pins: &BTreeMap<String, String>,
        ingress_order: &BTreeMap<String, Vec<String>>,
    ) -> translate::Options {
        translate::Options {
            mode,
            selected_node_id: Some(selected.to_owned()),
            pins: pins.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            ingress_order: ingress_order
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            local_proxy: self.local_proxy_options(),
            local_proxy_left_out: self.local_proxy_left_out(),
            system_proxy_port: self.system_proxy_options(),
            // sail's info writes a line per connection with its
            // destination (`handled … dst=`); the default level keeps
            // destinations out of the log (#214), as Go kept sing-box's
            // log off. Its warnings and errors stay.
            log_level: match self.config.log.level {
                LogLevel::Info => "warn",
                LogLevel::Debug => "debug",
            }
            .into(),
            tun: self.tun_options(),
            rule_sets: self.rule_set_files(),
            ..translate::Options::default()
        }
    }
}

fn shut_down() -> Error {
    Error::new(codes::ENGINE_SHUT_DOWN, false, "the instance was shut down")
}

fn not_applied() -> Error {
    Error::new(
        codes::PROFILE_NOT_APPLIED,
        false,
        "no profile has been applied",
    )
}

fn now() -> DateTime<Utc> {
    Utc::now()
}

/// Where sail runs the instance's tasks: on the host's runtime when `new`
/// is awaited on a multi-thread tokio runtime (one runtime for the
/// process, and memory a stopped instance freed is reused: sail
/// embed.md, "Memory"), else on a runtime of sail's own. sail refuses a
/// current-thread runtime, so that one keeps sail's own too.
fn sail_runtime() -> sail::embed::Runtime {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            sail::embed::Runtime::Host(handle)
        }
        _ => sail::embed::Runtime::Own,
    }
}

/// sail's options before the run directory and the runtime: the start
/// settings of [`sail_settings`], or in a lab build (`lab`) those in
/// PPVPN_LAB_SAIL_SETTINGS instead (`{"profile": .., "set":
/// ["relay.buffer_size=8"]}`), for ne-mem to measure tunings side by side
/// (#388; settings it refuses end the lab process); and the host's TUN and
/// socket protection on mobile.
fn sail_options(config: &EngineConfig) -> Result<sail::embed::Options, Error> {
    #[cfg(feature = "lab")]
    let lab = std::env::var("PPVPN_LAB_SAIL_SETTINGS").ok();
    #[cfg(not(feature = "lab"))]
    let lab: Option<String> = None;
    let mut options = sail::embed::Options::new();
    if let Some(json) = lab {
        options = options
            .settings_json(&json)
            .expect("PPVPN_LAB_SAIL_SETTINGS");
    } else if let Some(settings) = sail_settings(config) {
        options = options.settings_json(&settings.to_string()).map_err(|e| {
            Error::new(
                codes::CORE_OPERATION_FAILED,
                false,
                format!("sail settings: {e}"),
            )
        })?;
    }
    if let Some(platform) = crate::mobile::platform(config) {
        options = options.platform(Arc::new(platform));
    }
    Ok(options)
}

/// sail's start settings for `config`; None: its defaults (the desktop
/// profile, no cap on sessions). iOS and Android run sail's mobile profile
/// (one thread, small buffers and windows), which `sail::embed` leaves to
/// the embedder; the host's cap on live sessions (`max_connections`)
/// replaces the profile's.
fn sail_settings(config: &EngineConfig) -> Option<serde_json::Value> {
    let mut settings = serde_json::Map::new();
    if crate::mobile::mobile(config.platform) {
        settings.insert("profile".into(), "mobile".into());
    }
    let mut overrides = Vec::new();
    if let Some(max) = config.max_connections {
        overrides.push(format!("inbound.max_connections={max}"));
    }
    if config.platform == crate::Platform::Ios && config.role == crate::Role::Tun {
        // A completed DNS reply marks its UDP mapping expired, but the
        // mapping still holds its session permit until sail's sweep. Ten
        // seconds let DNS bursts exhaust the extension's 128-session cap.
        // Reclaim expired mappings sooner without changing idle timeouts,
        // the connection cap, or the treatment of active streams.
        overrides.push("udp.session_check_interval=1s".into());
    }
    if !overrides.is_empty() {
        settings.insert("set".into(), serde_json::json!(overrides));
    }
    (!settings.is_empty()).then_some(serde_json::Value::Object(settings))
}

/// glibc's malloc keeps what a load freed (a start, a reload, a rule
/// set's update parse a document and drop it) until later allocations;
/// sail runs this after each such load, so an idle instance gives the
/// peak back. Once per process; other allocators need nothing.
fn give_back_freed_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    sail::runtime::memory::on_memory_freed(|| {
        // SAFETY: malloc_trim only walks glibc's own arenas.
        unsafe {
            libc::malloc_trim(0);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{LocalProxyConfig, Platform};
    use crate::status::EngineState;

    fn assert_send_sync_clone<T: Send + Sync + Clone + 'static>() {}

    /// A fresh state directory for one test.
    fn state_dir(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("ppvpn-core-engine-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn engine_is_send_sync_clone() {
        assert_send_sync_clone::<Engine>();
    }

    #[tokio::test]
    async fn shut_down_instances_refuse_lifecycle_calls() {
        let engine = Engine::new(EngineConfig::new(
            Role::Standard,
            Platform::Linux,
            state_dir("shutdown"),
        ))
        .await
        .unwrap();
        let other = engine.clone();
        engine.shutdown().await.unwrap();
        assert_eq!(
            other.start().await.unwrap_err().code,
            codes::ENGINE_SHUT_DOWN
        );
        assert_eq!(other.shutdown().await, Ok(ShutdownReport::default()));
    }

    #[tokio::test]
    async fn a_tun_instance_has_no_local_proxy() {
        let engine = Engine::new(EngineConfig::new(
            Role::Tun,
            Platform::Linux,
            state_dir("tun"),
        ))
        .await
        .unwrap();
        assert_eq!(
            engine.local_proxy_metadata().unwrap_err().code,
            codes::LOCAL_PROXY_DISABLED
        );
        let standard = Engine::new(
            EngineConfig::new(Role::Standard, Platform::Linux, state_dir("standard"))
                .with_local_proxy(LocalProxyConfig::new()),
        )
        .await
        .unwrap();
        assert_eq!(
            standard
                .set_system_proxy_listener(true)
                .await
                .unwrap_err()
                .code,
            codes::SYSTEM_PROXY_UNAVAILABLE
        );
    }

    #[tokio::test]
    async fn state_dir_is_one_instances_until_shutdown() {
        let dir = state_dir("lock");
        let config = || EngineConfig::new(Role::Standard, Platform::Linux, dir.clone());
        let first = Engine::new(config()).await.unwrap();
        let err = Engine::new(config()).await.unwrap_err();
        assert_eq!((err.code, err.retryable), (codes::STATE_DIR_IN_USE, false));
        first.shutdown().await.unwrap();
        let second = Engine::new(config()).await.expect("free after shutdown");
        drop(second);
        Engine::new(config())
            .await
            .expect("free after the last handle's drop");
    }

    #[test]
    fn version_names_the_sail_it_links() {
        let version = Engine::version();
        assert!(!version.sail_version.is_empty());
        assert_eq!(version.sail_version, sail::embed::BUILD.version);
        // sail by git rev: its build.rs takes the commit Cargo checked out.
        assert!(!version.sail_commit.is_empty());
        assert_ne!(version.sail_commit, "unknown");
        assert!(
            version.sail_commit.len() >= 7
                && version.sail_commit.chars().all(|c| c.is_ascii_hexdigit()),
            "{}",
            version.sail_commit
        );
        assert_eq!(
            version.sail_version.split('.').count(),
            3,
            "{}",
            version.sail_version
        );
    }

    #[test]
    fn states_serialise_tagged_snake_case() {
        use crate::status::DegradedReason;
        let state = EngineState::Degraded {
            reasons: vec![
                DegradedReason::IngressUnavailable {
                    node_id: "jp".into(),
                },
                DegradedReason::NoDefaultInterface,
            ],
        };
        assert_eq!(
            serde_json::to_string(&state).unwrap(),
            r#"{"state":"degraded","reasons":[{"kind":"ingress_unavailable","node_id":"jp"},{"kind":"no_default_interface"}]}"#
        );
        let status = serde_json::to_value(Status::default()).unwrap();
        assert_eq!(status["state"], "stopped");
    }

    /// The whole `Status` JSON is a contract: the CLI's `--json` passes it
    /// through. The state's tag and its fields sit at the top level, beside
    /// the other fields (flatten); empty optional fields are left out.
    #[test]
    fn status_json_shape_is_fixed() {
        use crate::request::RoutingMode;
        use crate::status::{DegradedReason, FatalReason, IngressHealth, NodeStatus, TunRouting};
        let status = Status {
            state: EngineState::Degraded {
                reasons: vec![
                    DegradedReason::PinnedLineDown {
                        node_id: "jp".into(),
                        endpoint_key: "jp-2".into(),
                    },
                    DegradedReason::NoDefaultInterface,
                ],
            },
            revision: Some("r7".into()),
            routing_mode: Some(RoutingMode::Global),
            selected_node_id: Some("jp".into()),
            node_count: 1,
            nodes: vec![NodeStatus {
                node_id: "jp".into(),
                pinned_endpoint_key: Some("jp-2".into()),
                ingresses: vec![IngressHealth {
                    endpoint_key: "jp-2".into(),
                    role: "backup".into(),
                    label: String::new(),
                    healthy: Some(false),
                    last_check_at: None,
                    consecutive_failures: 3,
                    active: true,
                }],
            }],
            draining_kernels: 1,
            tun_routing: Some(TunRouting::Ok),
            ..Status::default()
        };
        assert_eq!(
            serde_json::to_string(&status).unwrap(),
            concat!(
                r#"{"state":"degraded","reasons":[{"kind":"pinned_line_down","node_id":"jp","endpoint_key":"jp-2"},{"kind":"no_default_interface"}],"#,
                r#""revision":"r7","routing_mode":"global","selected_node_id":"jp","node_count":1,"#,
                r#""nodes":[{"node_id":"jp","pinned_endpoint_key":"jp-2","ingresses":[{"endpoint_key":"jp-2","role":"backup","healthy":false,"consecutive_failures":3,"active":true}]}],"#,
                r#""system_proxy":{"available":false,"enabled":false,"listening":false},"#,
                r#""draining_kernels":1,"tun_routing":"ok","dropped_log_lines":0}"#
            )
        );
        let fatal = Status {
            state: EngineState::Fatal {
                reason: FatalReason::TunRoutingBroken {
                    missing: vec!["9101/v4 nop".into()],
                },
            },
            ..Status::default()
        };
        assert_eq!(
            serde_json::to_string(&fatal).unwrap(),
            concat!(
                r#"{"state":"fatal","reason":{"kind":"tun_routing_broken","missing":["9101/v4 nop"]},"node_count":0,"#,
                r#""system_proxy":{"available":false,"enabled":false,"listening":false},"draining_kernels":0,"dropped_log_lines":0}"#
            )
        );
        // And it reads back.
        let back: Status = serde_json::from_str(&serde_json::to_string(&status).unwrap()).unwrap();
        assert_eq!(back, status);
    }

    #[test]
    fn mobile_runs_sails_mobile_profile_and_the_hosts_cap() {
        let settings = |platform, max: Option<u32>| {
            let mut config = EngineConfig::new(Role::Tun, platform, "/x");
            if let Some(max) = max {
                config = config.with_max_connections(max);
            }
            sail_settings(&config)
        };
        // Desktop: sail's defaults.
        assert_eq!(settings(Platform::Macos, None), None);
        for platform in [Platform::Ios, Platform::Android] {
            assert_eq!(
                settings(platform, None),
                Some(if platform == Platform::Ios {
                    serde_json::json!({"profile": "mobile", "set": ["udp.session_check_interval=1s"]})
                } else {
                    serde_json::json!({"profile": "mobile"})
                })
            );
        }
        // The host's cap replaces the profile's; 0 lifts it.
        assert_eq!(
            settings(Platform::Ios, Some(128)),
            Some(
                serde_json::json!({"profile": "mobile", "set": ["inbound.max_connections=128", "udp.session_check_interval=1s"]})
            )
        );
        assert_eq!(
            settings(Platform::Android, Some(0)),
            Some(serde_json::json!({"profile": "mobile", "set": ["inbound.max_connections=0"]}))
        );
        assert_eq!(
            settings(Platform::Linux, Some(64)),
            Some(serde_json::json!({"set": ["inbound.max_connections=64"]}))
        );
        // Local proxy and desktop roles retain sail's default cleanup cadence.
        let config = EngineConfig::new(Role::Standard, Platform::Ios, "/x");
        assert_eq!(
            sail_settings(&config),
            Some(serde_json::json!({"profile": "mobile"}))
        );
        // sail takes them.
        for platform in [Platform::Ios, Platform::Android, Platform::Linux] {
            let config = EngineConfig::new(Role::Tun, platform, "/x").with_max_connections(64);
            sail_options(&config).unwrap();
        }
    }
}
