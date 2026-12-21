//! An in-memory [`Runtime`] for the Engine's tests: it runs nothing, keeps
//! the config it was given, records every call and fails on request. Its
//! groups are the config's selectors and fallbacks (selection kept across a
//! reload for the same tag, as sail does) unless a test sets them.

#![cfg_attr(not(test), allow(dead_code))]

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use super::*;

/// A call, as recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Call {
    Start(String),
    Reload(String),
    Stop,
    Select(String, String),
    Unfix(String),
    CheckGroup(String),
    CloseConnection(u64),
    DialTcp(String, Target),
    DialUdp(String, Target),
    ReplaceInboundUsers(String, Vec<(String, String)>),
    Sleep,
    Wake,
    NetworkState(String),
}

/// Which call the next failure is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Op {
    Start,
    Reload,
    Stop,
    Select,
    Dial,
    ReplaceInboundUsers,
}

const LOG_CAPACITY: usize = 64;

pub(crate) struct FakeRuntime {
    calls: Mutex<Vec<Call>>,
    config: Mutex<Option<String>>,
    failures: Mutex<HashMap<Op, RuntimeError>>,
    groups: Mutex<Vec<GroupInfo>>,
    /// Set by `set_groups`: the config no longer decides them.
    explicit_groups: AtomicBool,
    connections: Mutex<Vec<RuntimeConnection>>,
    /// The inbounds' tags: the configuration's at start, and each reload
    /// makes them the configuration's (as sail's); none after stop.
    inbounds: Mutex<Vec<String>>,
    /// Each running inbound as configured, by tag (reload compares them).
    inbound_json: Mutex<HashMap<String, serde_json::Value>>,
    traffic: Mutex<RuntimeTraffic>,
    /// How often `traffic` was read.
    traffic_reads: AtomicU64,
    tcp_route: Mutex<Option<SocketAddr>>,
    state: watch::Sender<RuntimeState>,
    switches: (
        mpsc::Sender<GroupSwitch>,
        Mutex<Option<mpsc::Receiver<GroupSwitch>>>,
    ),
    logs: (mpsc::Sender<String>, Mutex<Option<mpsc::Receiver<String>>>),
    failures_seen: (
        mpsc::Sender<DialFailed>,
        Mutex<Option<mpsc::Receiver<DialFailed>>>,
    ),
    connection_records_seen: (
        mpsc::Sender<ConnectionRecordSample>,
        Mutex<Option<mpsc::Receiver<ConnectionRecordSample>>>,
    ),
    record_interval: Mutex<Option<Duration>>,
    routes_seen: (mpsc::Sender<Routed>, Mutex<Option<mpsc::Receiver<Routed>>>),
    dns_seen: (
        mpsc::Sender<DnsExchange>,
        Mutex<Option<mpsc::Receiver<DnsExchange>>>,
    ),
    systems_seen: (
        mpsc::Sender<SystemChange>,
        Mutex<Option<mpsc::Receiver<SystemChange>>>,
    ),
    /// What the next reload's recheck closes (`recheck_next`).
    recheck: Mutex<Vec<(u64, Option<u32>)>>,
    /// What `replaced_routes` says while running.
    replaced: Mutex<Vec<String>>,
    /// What stop_leftovers says after the next stops.
    leftovers: Mutex<Vec<crate::types::Leftover>>,
    dropped: AtomicU64,
    network: Mutex<NetworkSnapshot>,
    network_changes: watch::Sender<Option<NetworkChange>>,
    generation: AtomicU64,
    /// Holds the next start in Starting (`hold_start`).
    start_gate: Mutex<Option<Arc<tokio::sync::Notify>>>,
    hang_dials: AtomicBool,
    pending_dials: Arc<AtomicU64>,
}

/// Counts a hung dial while it is not dropped.
struct Pending(Arc<AtomicU64>);

impl Pending {
    fn new(count: &Arc<AtomicU64>) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Pending(count.clone())
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Default for FakeRuntime {
    fn default() -> Self {
        let (switch_tx, switch_rx) = mpsc::channel(64);
        let (log_tx, log_rx) = mpsc::channel(LOG_CAPACITY);
        let (dial_tx, dial_rx) = mpsc::channel(64);
        let (conn_tx, conn_rx) = mpsc::channel(128);
        let (route_tx, route_rx) = mpsc::channel(64);
        let (dns_tx, dns_rx) = mpsc::channel(64);
        let (system_tx, system_rx) = mpsc::channel(64);
        Self {
            calls: Mutex::default(),
            config: Mutex::default(),
            failures: Mutex::default(),
            groups: Mutex::default(),
            explicit_groups: AtomicBool::new(false),
            connections: Mutex::default(),
            inbounds: Mutex::default(),
            inbound_json: Mutex::default(),
            traffic: Mutex::default(),
            traffic_reads: AtomicU64::new(0),
            tcp_route: Mutex::default(),
            state: watch::channel(RuntimeState::Idle).0,
            switches: (switch_tx, Mutex::new(Some(switch_rx))),
            logs: (log_tx, Mutex::new(Some(log_rx))),
            failures_seen: (dial_tx, Mutex::new(Some(dial_rx))),
            connection_records_seen: (conn_tx, Mutex::new(Some(conn_rx))),
            record_interval: Mutex::new(None),
            routes_seen: (route_tx, Mutex::new(Some(route_rx))),
            dns_seen: (dns_tx, Mutex::new(Some(dns_rx))),
            systems_seen: (system_tx, Mutex::new(Some(system_rx))),
            recheck: Mutex::default(),
            replaced: Mutex::default(),
            leftovers: Mutex::default(),
            dropped: AtomicU64::new(0),
            // Known at the start, as sail's start returns with its first
            // detection done; `set_network` makes it unknown for a test.
            network: Mutex::new(NetworkSnapshot {
                interface: Some("eth0".into()),
                index: Some(2),
                ..NetworkSnapshot::default()
            }),
            network_changes: watch::channel(None).0,
            hang_dials: AtomicBool::new(false),
            pending_dials: Arc::default(),
            start_gate: Mutex::new(None),
            generation: AtomicU64::new(0),
        }
    }
}

/// A configuration's inbounds, by tag, in order.
fn config_inbounds(config: &str) -> Vec<(String, serde_json::Value)> {
    let config: serde_json::Value = serde_json::from_str(config).unwrap_or_default();
    config["inbounds"]
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(|i| inbound_tag(i).map(|t| (t, i.clone())))
                .collect()
        })
        .unwrap_or_default()
}

/// A configuration without its inbounds and user_limits: what sail
/// compares to choose an inbounds-only reload.
fn without_inbounds(config: &str) -> serde_json::Value {
    let mut config: serde_json::Value = serde_json::from_str(config).unwrap_or_default();
    if let Some(map) = config.as_object_mut() {
        map.remove("inbounds");
        map.remove("user_limits");
    }
    config
}

/// An inbound without what a reload hands to a running one (its users,
/// certificate and key): what is left differing means a new listener.
fn listener_of(inbound: &serde_json::Value) -> serde_json::Value {
    let mut listener = inbound.clone();
    if let Some(map) = listener.as_object_mut() {
        map.remove("users");
        if let Some(tls) = map.get_mut("tls").and_then(|t| t.as_object_mut()) {
            for key in ["certificate", "certificate_path", "key", "key_path"] {
                tls.remove(key);
            }
        }
    }
    listener
}

impl FakeRuntime {
    /// The inbounds now, by tag.
    pub(crate) fn inbounds(&self) -> Vec<String> {
        self.inbounds.lock().unwrap().clone()
    }

    fn take_inbounds_of(&self, config: &str) {
        let list = config_inbounds(config);
        *self.inbounds.lock().unwrap() = list.iter().map(|(t, _)| t.clone()).collect();
        *self.inbound_json.lock().unwrap() = list.into_iter().collect();
    }

    pub(crate) fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }

    /// The config it runs (the last start or successful reload).
    pub(crate) fn config(&self) -> Option<String> {
        self.config.lock().unwrap().clone()
    }

    /// The connection-record sampling interval currently requested by the engine.
    pub(crate) fn record_interval(&self) -> Option<Duration> {
        *self.record_interval.lock().unwrap()
    }

    /// The next `op` fails with `error` (once).
    pub(crate) fn fail_next(&self, op: Op, error: RuntimeError) {
        self.failures.lock().unwrap().insert(op, error);
    }

    pub(crate) fn set_groups(&self, groups: Vec<GroupInfo>) {
        self.explicit_groups.store(true, Ordering::Relaxed);
        *self.groups.lock().unwrap() = groups;
    }

    /// The groups of `config` as sail would run them: a selector on its
    /// default, a fallback on its first member, never checked.
    fn take_groups_of(&self, config: &str) {
        if self.explicit_groups.load(Ordering::Relaxed) {
            return;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(config) else {
            return;
        };
        let mut groups = self.groups.lock().unwrap();
        let previous = std::mem::take(&mut *groups);
        for outbound in value["outbounds"].as_array().into_iter().flatten() {
            let kind = outbound["type"].as_str().unwrap_or("");
            if kind != "selector" && kind != "fallback" {
                continue;
            }
            let tag = outbound["tag"].as_str().unwrap_or("").to_owned();
            let members: Vec<String> = outbound["outbounds"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|m| m.as_str().map(str::to_owned))
                .collect();
            let kept = previous
                .iter()
                .find(|g| g.tag == tag && members.contains(&g.now));
            let now = match (kept, outbound["default"].as_str()) {
                (Some(g), _) => g.now.clone(),
                (None, Some(default)) => default.to_owned(),
                (None, None) => members.first().cloned().unwrap_or_default(),
            };
            groups.push(GroupInfo {
                tag,
                now,
                members: members
                    .into_iter()
                    .map(|tag| MemberInfo {
                        tag,
                        alive: None,
                        delay_ms: None,
                        last_check: None,
                        consecutive_failures: 0,
                    })
                    .collect(),
                fixed: kept.is_some_and(|g| g.fixed),
            });
        }
    }

    pub(crate) fn set_connections(&self, connections: Vec<RuntimeConnection>) {
        *self.connections.lock().unwrap() = connections;
    }

    /// How often the runtime's traffic was read.
    pub(crate) fn traffic_reads(&self) -> u64 {
        self.traffic_reads.load(Ordering::Relaxed)
    }

    pub(crate) fn set_traffic(&self, traffic: RuntimeTraffic) {
        *self.traffic.lock().unwrap() = traffic;
    }

    /// TCP dials from now on connect to `to` (a test's local listener),
    /// whatever their target; without it they get a stream that is closed.
    pub(crate) fn route_tcp_to(&self, to: SocketAddr) {
        *self.tcp_route.lock().unwrap() = Some(to);
    }

    /// As if sail moved on its own (a crash, a panic).
    pub(crate) fn set_state(&self, state: RuntimeState) {
        self.state.send_replace(state);
    }

    /// As if failover moved `group` to `to`.
    pub(crate) fn switch(&self, group: &str, to: &str, reason: &str) {
        let mut groups = self.groups.lock().unwrap();
        let group = groups
            .iter_mut()
            .find(|g| g.tag == group)
            .expect("no such group");
        let from = std::mem::replace(&mut group.now, to.to_owned());
        let _ = self.switches.0.try_send(GroupSwitch {
            group: group.tag.clone(),
            from,
            to: to.to_owned(),
            reason: reason.to_owned(),
        });
    }

    /// As if another program changed what sail set up for the TUN.
    #[allow(dead_code)] // for the Engine's tests
    pub(crate) fn system_changed(&self, kind: &str, resource: &str) {
        let _ = self.systems_seen.0.try_send(SystemChange {
            kind: kind.into(),
            resource: resource.into(),
        });
    }

    /// The next successful reload's recheck closes these connections (id,
    /// rule index), as sail's would those the new rules reject: they leave
    /// the connection list and the report lists them.
    #[allow(dead_code)] // for the Engine's tests
    pub(crate) fn recheck_next(&self, closed: Vec<(u64, Option<u32>)>) {
        *self.recheck.lock().unwrap() = closed;
    }

    /// The routes of others the TUN replaced, while running.
    #[allow(dead_code)] // for the Engine's tests
    pub(crate) fn set_replaced_routes(&self, routes: Vec<String>) {
        *self.replaced.lock().unwrap() = routes;
    }

    /// As if sail's stops left these tasks running.
    #[allow(dead_code)] // for the Engine's tests
    pub(crate) fn leave_after_stop(&self, leftovers: Vec<crate::types::Leftover>) {
        *self.leftovers.lock().unwrap() = leftovers;
    }

    /// A log line from sail; dropped and counted when the reader is behind.
    /// The network becomes `new`, as sail would publish it (`reason`:
    /// default_interface, state, host or wake).
    /// The network becomes `new` without a change being reported (sail
    /// learning its first default interface).
    pub(crate) fn set_network(&self, new: NetworkSnapshot) {
        *self.network.lock().unwrap() = new;
    }

    pub(crate) fn change_network(&self, new: NetworkSnapshot, reason: &str) {
        let old = std::mem::replace(&mut *self.network.lock().unwrap(), new.clone());
        let generation = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        let change = made_up_kind(&old, &new).into();
        self.network_changes.send_replace(Some(NetworkChange {
            generation,
            change,
            reason: reason.into(),
            old,
            new,
        }));
    }

    pub(crate) fn log(&self, line: &str) {
        if self.logs.0.try_send(line.to_owned()).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn record(&self, call: Call) {
        self.calls.lock().unwrap().push(call);
    }

    fn check(&self, op: Op) -> Result<(), RuntimeError> {
        match self.failures.lock().unwrap().remove(&op) {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// sail dials and reads its network from the Starting phase on (its
    /// outbounds are built then; 47a1cc34).
    fn dialable(&self) -> Result<(), RuntimeError> {
        match *self.state.borrow() {
            RuntimeState::Starting | RuntimeState::Running => Ok(()),
            _ => Err(RuntimeError::new("not_running", "not running")),
        }
    }

    /// Dials from now on never complete (a resolver that does not answer);
    /// `pending_dials` counts those not dropped yet.
    #[allow(dead_code)] // for the Engine's tests
    pub(crate) fn hang_dials(&self) {
        self.hang_dials.store(true, Ordering::SeqCst);
    }

    #[allow(dead_code)] // for the Engine's tests
    pub(crate) fn pending_dials(&self) -> u64 {
        self.pending_dials.load(Ordering::SeqCst)
    }

    /// The next `start` stays in Starting until the returned gate is
    /// notified (what runs during a start).
    #[allow(dead_code)] // for the Engine's tests
    pub(crate) fn hold_start(&self) -> Arc<tokio::sync::Notify> {
        let gate = Arc::new(tokio::sync::Notify::new());
        *self.start_gate.lock().unwrap() = Some(gate.clone());
        gate
    }

    fn running(&self) -> Result<(), RuntimeError> {
        if *self.state.borrow() == RuntimeState::Running {
            Ok(())
        } else {
            Err(RuntimeError::new("not_running", "not running"))
        }
    }
}

#[async_trait]
impl Runtime for FakeRuntime {
    async fn start(&self, config: &str) -> Result<(), RuntimeError> {
        self.record(Call::Start(config.to_owned()));
        if *self.state.borrow() == RuntimeState::Running {
            return Err(RuntimeError::new("state", "already running"));
        }
        self.state.send_replace(RuntimeState::Starting);
        let gate = self.start_gate.lock().unwrap().take();
        if let Some(gate) = gate {
            gate.notified().await;
        }
        if let Err(error) = self.check(Op::Start) {
            self.state.send_replace(RuntimeState::Failed {
                code: error.code.clone(),
                message: error.message.clone(),
            });
            return Err(error);
        }
        *self.config.lock().unwrap() = Some(config.to_owned());
        self.take_groups_of(config);
        self.take_inbounds_of(config);
        self.state.send_replace(RuntimeState::Running);
        Ok(())
    }

    /// As sail's: the configuration's inbounds are those that run after it,
    /// compared by tag with those running; a TUN
    /// added, removed or changed refuses the whole reload (`needs_restart`).
    async fn reload(&self, config: &str) -> Result<ReloadReport, RuntimeError> {
        self.record(Call::Reload(config.to_owned()));
        self.running()?;
        self.check(Op::Reload)?;
        let wanted = config_inbounds(config);
        let running = self.inbound_json.lock().unwrap().clone();
        let tun = |v: &serde_json::Value| v["type"] == "tun";
        let tuns_now: Vec<_> = running.iter().filter(|(_, v)| tun(v)).collect();
        let tuns_wanted: Vec<_> = wanted.iter().filter(|(_, v)| tun(v)).collect();
        let tun_changed = tuns_now.len() != tuns_wanted.len()
            || tuns_wanted
                .iter()
                .any(|(t, v)| running.get(t).map(listener_of) != Some(listener_of(v)));
        if tun_changed {
            return Err(RuntimeError::new(
                "needs_restart",
                "a TUN is set up only at a start: stop and start to apply",
            ));
        }
        let mut report = ReloadReport {
            path: if without_inbounds(config)
                == without_inbounds(&self.config().unwrap_or_default())
            {
                "inbounds_only"
            } else {
                "full"
            }
            .to_owned(),
            ..ReloadReport::default()
        };
        for (tag, inbound) in &wanted {
            let change = match running.get(tag) {
                None => "added",
                Some(old) if old == inbound => "untouched",
                Some(old) if listener_of(old) == listener_of(inbound) => "reloaded",
                Some(_) => "replaced",
            };
            report.inbounds.push((tag.clone(), change.to_owned()));
        }
        let gone: Vec<String> = self
            .inbounds()
            .into_iter()
            .filter(|t| !wanted.iter().any(|(w, _)| w == t))
            .collect();
        report.recheck_closed = std::mem::take(&mut *self.recheck.lock().unwrap());
        {
            let mut connections = self.connections.lock().unwrap();
            connections.retain(|c| {
                !report.recheck_closed.iter().any(|(id, _)| *id == c.id)
                    && !gone.contains(&c.inbound)
                    && !report
                        .inbounds
                        .iter()
                        .any(|(t, ch)| *t == c.inbound && ch == "replaced")
            });
        }
        report
            .inbounds
            .extend(gone.into_iter().map(|t| (t, "removed".to_owned())));
        *self.config.lock().unwrap() = Some(config.to_owned());
        self.take_groups_of(config);
        self.take_inbounds_of(config);
        Ok(report)
    }

    async fn stop(&self) -> Result<(), RuntimeError> {
        self.record(Call::Stop);
        self.check(Op::Stop)?;
        self.state.send_replace(RuntimeState::Stopping);
        self.connections.lock().unwrap().clear();
        self.state.send_replace(RuntimeState::Stopped);
        self.inbounds.lock().unwrap().clear();
        self.inbound_json.lock().unwrap().clear();
        Ok(())
    }

    fn states(&self) -> watch::Receiver<RuntimeState> {
        self.state.subscribe()
    }

    fn state(&self) -> RuntimeState {
        self.state.borrow().clone()
    }

    async fn groups(&self) -> Result<Vec<GroupInfo>, RuntimeError> {
        self.running()?;
        Ok(self.groups.lock().unwrap().clone())
    }

    async fn select(&self, group: &str, member: &str) -> Result<(), RuntimeError> {
        self.record(Call::Select(group.to_owned(), member.to_owned()));
        self.running()?;
        self.check(Op::Select)?;
        let mut groups = self.groups.lock().unwrap();
        let group = groups
            .iter_mut()
            .find(|g| g.tag == group)
            .ok_or_else(|| RuntimeError::new("not_found", format!("group {group}")))?;
        if !group.members.iter().any(|m| m.tag == member) {
            return Err(RuntimeError::new("not_found", format!("member {member}")));
        }
        group.now = member.to_owned();
        group.fixed = true;
        Ok(())
    }

    async fn unfix(&self, group: &str) -> Result<(), RuntimeError> {
        self.record(Call::Unfix(group.to_owned()));
        self.running()?;
        let mut groups = self.groups.lock().unwrap();
        let group = groups
            .iter_mut()
            .find(|g| g.tag == group)
            .ok_or_else(|| RuntimeError::new("not_found", format!("group {group}")))?;
        group.fixed = false;
        Ok(())
    }

    async fn check_group(&self, group: &str, _within: Duration) -> Result<(), RuntimeError> {
        self.record(Call::CheckGroup(group.to_owned()));
        self.running()
    }

    fn group_switches(&self) -> mpsc::Receiver<GroupSwitch> {
        self.switches.1.lock().unwrap().take().expect("taken once")
    }

    fn routes(&self) -> mpsc::Receiver<Routed> {
        self.routes_seen
            .1
            .lock()
            .unwrap()
            .take()
            .expect("taken once")
    }

    fn dns_exchanges(&self) -> mpsc::Receiver<DnsExchange> {
        self.dns_seen.1.lock().unwrap().take().expect("taken once")
    }

    fn stop_leftovers(&self) -> Vec<crate::types::Leftover> {
        self.leftovers.lock().unwrap().clone()
    }

    fn dial_failures(&self) -> mpsc::Receiver<DialFailed> {
        self.failures_seen
            .1
            .lock()
            .unwrap()
            .take()
            .expect("taken once")
    }

    fn connection_records(&self) -> mpsc::Receiver<ConnectionRecordSample> {
        self.connection_records_seen
            .1
            .lock()
            .unwrap()
            .take()
            .expect("taken once")
    }

    fn set_record_interval(&self, every: Option<Duration>) {
        *self.record_interval.lock().unwrap() = every;
    }

    async fn traffic(&self) -> Result<RuntimeTraffic, RuntimeError> {
        self.traffic_reads.fetch_add(1, Ordering::Relaxed);
        self.running()?;
        Ok(*self.traffic.lock().unwrap())
    }

    async fn connections(&self) -> Result<Vec<RuntimeConnection>, RuntimeError> {
        self.running()?;
        Ok(self.connections.lock().unwrap().clone())
    }

    async fn close_connection(&self, id: u64) -> Result<bool, RuntimeError> {
        self.record(Call::CloseConnection(id));
        self.running()?;
        let mut connections = self.connections.lock().unwrap();
        let before = connections.len();
        connections.retain(|c| c.id != id);
        Ok(connections.len() != before)
    }

    async fn dial_tcp(
        &self,
        outbound: &str,
        to: Target,
        _timeout: Duration,
    ) -> Result<Box<dyn AsyncReadWrite>, RuntimeError> {
        self.record(Call::DialTcp(outbound.to_owned(), to));
        self.dialable()?;
        self.check(Op::Dial)?;
        let route = *self.tcp_route.lock().unwrap();
        if let Some(route) = route {
            let stream = tokio::net::TcpStream::connect(route)
                .await
                .map_err(|e| RuntimeError::new("failed", e.to_string()))?;
            return Ok(Box::new(stream));
        }
        let (near, _far) = tokio::io::duplex(64);
        Ok(Box::new(near))
    }

    async fn dial_udp(
        &self,
        outbound: &str,
        to: Target,
        _timeout: Duration,
    ) -> Result<Box<dyn Datagram>, RuntimeError> {
        self.record(Call::DialUdp(outbound.to_owned(), to));
        self.dialable()?;
        if self.hang_dials.load(Ordering::SeqCst) {
            let _pending = Pending::new(&self.pending_dials);
            std::future::pending::<()>().await;
        }
        self.check(Op::Dial)?;
        Ok(Box::new(Echo::default()))
    }

    async fn replace_inbound_users(
        &self,
        inbound: &str,
        users: Vec<(String, String)>,
    ) -> Result<(), RuntimeError> {
        self.record(Call::ReplaceInboundUsers(inbound.to_owned(), users));
        self.running()?;
        self.check(Op::ReplaceInboundUsers)
    }

    fn logs(&self) -> mpsc::Receiver<String> {
        self.logs.1.lock().unwrap().take().expect("taken once")
    }

    fn dropped_log_lines(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    fn network(&self) -> Option<NetworkSnapshot> {
        self.dialable()
            .ok()
            .map(|()| self.network.lock().unwrap().clone())
    }

    fn network_changes(&self) -> watch::Receiver<Option<NetworkChange>> {
        self.network_changes.subscribe()
    }

    fn tun_name(&self) -> Option<String> {
        if *self.state.borrow() != RuntimeState::Running {
            return None;
        }
        super::configured_tun_name(self.config.lock().unwrap().as_deref()?)
    }

    fn system_changes(&self) -> mpsc::Receiver<SystemChange> {
        self.systems_seen
            .1
            .lock()
            .unwrap()
            .take()
            .expect("taken once")
    }

    fn replaced_routes(&self) -> Vec<String> {
        match self.running() {
            Ok(()) => self.replaced.lock().unwrap().clone(),
            Err(_) => Vec::new(),
        }
    }

    fn sleep(&self) -> Result<(), RuntimeError> {
        self.running()?;
        self.record(Call::Sleep);
        Ok(())
    }

    fn wake(&self) -> Result<(), RuntimeError> {
        self.running()?;
        self.record(Call::Wake);
        Ok(())
    }

    fn set_network_state(&self, json: &str) -> Result<(), RuntimeError> {
        self.running()?;
        self.record(Call::NetworkState(json.to_owned()));
        Ok(())
    }
}

/// A datagram association that answers what it is sent.
#[derive(Default)]
struct Echo {
    last: Mutex<Vec<u8>>,
}

#[async_trait]
impl Datagram for Echo {
    async fn send(&self, data: &[u8]) -> std::io::Result<()> {
        *self.last.lock().unwrap() = data.to_vec();
        Ok(())
    }

    async fn recv(&self, buf: &mut [u8]) -> std::io::Result<usize> {
        let last = self.last.lock().unwrap();
        let n = last.len().min(buf.len());
        buf[..n].copy_from_slice(&last[..n]);
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[tokio::test]
    async fn inbounds_follow_the_config_and_the_calls() {
        let fake = FakeRuntime::default();
        fake.start(r#"{"inbounds":[{"type":"mixed","tag":"local"},{"type":"tun"}]}"#)
            .await
            .unwrap();
        assert_eq!(fake.inbounds(), ["local", "tun"]);
    }

    #[tokio::test]
    async fn network_changes_are_injected() {
        let fake = FakeRuntime::default();
        let mut changes = fake.network_changes();
        assert_eq!(fake.network(), None, "not running");
        fake.start("{}").await.unwrap();
        let wifi = NetworkSnapshot {
            interface: Some("en0".into()),
            index: Some(6),
            ..Default::default()
        };
        fake.change_network(wifi.clone(), "default_interface");
        changes.changed().await.unwrap();
        let change = changes.borrow_and_update().clone().unwrap();
        assert_eq!(
            (change.generation, change.reason.as_str(), &change.new),
            (1, "default_interface", &wifi)
        );
        assert_eq!(fake.network(), Some(wifi.clone()));
        fake.change_network(
            NetworkSnapshot {
                offline: true,
                ..Default::default()
            },
            "state",
        );
        let change = changes.borrow_and_update().clone().unwrap();
        assert_eq!((change.generation, change.old), (2, wifi));
    }

    fn group(tag: &str, members: &[&str]) -> GroupInfo {
        GroupInfo {
            tag: tag.into(),
            now: members[0].into(),
            members: members
                .iter()
                .map(|m| MemberInfo {
                    tag: (*m).into(),
                    alive: None,
                    delay_ms: None,
                    last_check: None,
                    consecutive_failures: 0,
                })
                .collect(),
            fixed: false,
        }
    }

    #[tokio::test]
    async fn a_failed_reload_changes_nothing() {
        let runtime = FakeRuntime::default();
        runtime.start("a").await.unwrap();
        runtime.fail_next(Op::Reload, RuntimeError::new("config", "bad"));
        let error = runtime.reload("b").await.unwrap_err();
        assert_eq!(error.code, "config");
        assert_eq!(runtime.config().as_deref(), Some("a"));
        assert_eq!(runtime.state(), RuntimeState::Running);
        runtime.reload("c").await.unwrap();
        assert_eq!(runtime.config().as_deref(), Some("c"));
    }

    #[tokio::test]
    async fn a_reload_that_changes_the_inbounds_alone_keeps_the_rest() {
        let runtime = FakeRuntime::default();
        let base = r#"{"inbounds":[{"type":"mixed","tag":"local"}],"route":{"final":"a"}}"#;
        let more = r#"{"inbounds":[{"type":"mixed","tag":"local"},{"type":"mixed","tag":"system"}],"route":{"final":"a"}}"#;
        let other = r#"{"inbounds":[{"type":"mixed","tag":"local"}],"route":{"final":"b"}}"#;
        runtime.start(base).await.unwrap();
        assert_eq!(runtime.reload(more).await.unwrap().path, "inbounds_only");
        assert_eq!(runtime.reload(base).await.unwrap().path, "inbounds_only");
        assert_eq!(runtime.reload(other).await.unwrap().path, "full");
    }

    #[tokio::test]
    async fn a_reload_runs_the_configuration_s_inbounds() {
        let runtime = FakeRuntime::default();
        let local = r#"{"inbounds":[{"type":"mixed","tag":"local"}]}"#;
        runtime
            .start(
                r#"{"inbounds":[{"type":"mixed","tag":"local"},{"type":"mixed","tag":"system"}]}"#,
            )
            .await
            .unwrap();
        // Left out of the configuration: removed, the rest untouched.
        let report = runtime.reload(local).await.unwrap();
        assert_eq!(
            report.inbounds,
            [
                ("local".into(), "untouched".into()),
                ("system".into(), "removed".into())
            ]
        );
        assert_eq!(runtime.inbounds(), ["local"]);
        // Users alone: reloaded; another port: replaced; a new one: added.
        let next = r#"{"inbounds":[
            {"type":"mixed","tag":"local","users":[{"username":"u","password":"p"}]},
            {"type":"mixed","tag":"extra","listen_port":1080}]}"#;
        let report = runtime.reload(next).await.unwrap();
        assert_eq!(
            report.inbounds,
            [
                ("local".into(), "reloaded".into()),
                ("extra".into(), "added".into())
            ]
        );
        let moved = r#"{"inbounds":[
            {"type":"mixed","tag":"local","users":[{"username":"u","password":"p"}]},
            {"type":"mixed","tag":"extra","listen_port":1081}]}"#;
        let report = runtime.reload(moved).await.unwrap();
        assert_eq!(report.inbounds[1], ("extra".into(), "replaced".into()));
    }

    #[tokio::test]
    async fn a_reload_that_changes_a_tun_needs_a_restart() {
        let runtime = FakeRuntime::default();
        let with_tun = r#"{"inbounds":[{"type":"tun","tag":"tun","mtu":1500}]}"#;
        runtime.start(with_tun).await.unwrap();
        for next in [
            r#"{"inbounds":[]}"#,
            r#"{"inbounds":[{"type":"tun","tag":"tun","mtu":9000}]}"#,
        ] {
            assert_eq!(
                runtime.reload(next).await.unwrap_err().code,
                "needs_restart"
            );
            assert_eq!(
                runtime.config().as_deref(),
                Some(with_tun),
                "nothing changed"
            );
        }
        runtime.reload(with_tun).await.unwrap();
    }

    #[tokio::test]
    async fn states_are_seen_after_subscribing() {
        let runtime = FakeRuntime::default();
        let mut states = runtime.states();
        assert_eq!(*states.borrow_and_update(), RuntimeState::Idle);
        runtime.fail_next(Op::Start, RuntimeError::new("config", "bad"));
        runtime.start("a").await.unwrap_err();
        states.changed().await.unwrap();
        assert!(matches!(
            &*states.borrow_and_update(),
            RuntimeState::Failed { code, .. } if code == "config"
        ));
    }

    #[tokio::test]
    async fn select_fixes_and_switches_are_reported() {
        let runtime: Arc<dyn Runtime> = Arc::new(FakeRuntime::default());
        let fake = FakeRuntime::default();
        fake.set_groups(vec![group("jp", &["jp-1", "jp-2"])]);
        fake.start("a").await.unwrap();
        let mut switches = fake.group_switches();
        fake.select("jp", "jp-2").await.unwrap();
        let groups = fake.groups().await.unwrap();
        assert_eq!((groups[0].now.as_str(), groups[0].fixed), ("jp-2", true));
        assert_eq!(
            fake.select("jp", "jp-9").await.unwrap_err().code,
            "not_found"
        );
        fake.unfix("jp").await.unwrap();
        fake.switch("jp", "jp-1", "down");
        let switch = switches.recv().await.unwrap();
        assert_eq!((switch.from.as_str(), switch.to.as_str()), ("jp-2", "jp-1"));
        assert_eq!(
            runtime.groups().await.unwrap_err().code,
            "not_running",
            "a runtime is usable as a trait object"
        );
    }

    #[tokio::test]
    async fn groups_follow_the_config_and_keep_their_selection() {
        let runtime = FakeRuntime::default();
        let config = |default: &str| {
            serde_json::json!({ "outbounds": [
                { "type": "direct", "tag": "a" },
                { "type": "direct", "tag": "b" },
                { "type": "selector", "tag": "pick", "outbounds": ["a", "b"], "default": default },
                { "type": "fallback", "tag": "auto", "outbounds": ["b", "a"] },
            ]})
            .to_string()
        };
        runtime.start(&config("a")).await.unwrap();
        let groups = runtime.groups().await.unwrap();
        assert_eq!(
            groups
                .iter()
                .map(|g| (g.tag.as_str(), g.now.as_str()))
                .collect::<Vec<_>>(),
            [("pick", "a"), ("auto", "b")]
        );
        runtime.select("pick", "b").await.unwrap();
        runtime.reload(&config("a")).await.unwrap();
        let groups = runtime.groups().await.unwrap();
        assert_eq!((groups[0].now.as_str(), groups[0].fixed), ("b", true));
    }

    #[tokio::test]
    async fn logs_never_wait() {
        let runtime = FakeRuntime::default();
        let mut logs = runtime.logs();
        for i in 0..LOG_CAPACITY + 3 {
            runtime.log(&format!("line {i}"));
        }
        assert_eq!(runtime.dropped_log_lines(), 3);
        assert_eq!(logs.recv().await.unwrap(), "line 0");
    }
}
