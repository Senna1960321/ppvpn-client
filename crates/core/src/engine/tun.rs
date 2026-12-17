//! The TUN instance's translation inputs (docs/host-integration.md, section
//! 2) and the host's IPv6 state they follow (Go: runtime.hostIPv6State and
//! reprobeHostIPv6).
//!
//! The host's IPv6 is probed on every apply and start (an administrator can
//! toggle it between two starts), and again when the default interface
//! changes ([`Engine::reprobe_host_ipv6`]): a host that loses or gains its
//! IPv6 path switches kernels to the build that hands direct IPv6 its domain
//! (see `translate::Tun::no_host_ipv6_route`), or back. On mobile the
//! tunnel always has IPv6 (#511) and the path is read from the network the
//! host pushed, which sail reports as a change like its own.

use std::sync::{Arc, Mutex};

use super::{Engine, Error, Inner};
use crate::config::{EngineConfig, Platform, Role};
use crate::error::codes;
use crate::hostipv6;
use crate::localdns::{self, listener, Cache, Change, Hosts, Interface, Server};
use crate::runtime::NetworkSnapshot;
use crate::translate::{self, LocalDns, Tun};

/// What the host says about its IPv6.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct HostIpv6 {
    /// IPv6 is enabled ([`hostipv6::available`]).
    pub available: bool,
    /// It has an IPv6 path of its own ([`hostipv6::route`]); `Err` when that
    /// cannot be read.
    pub route: Result<bool, String>,
}

/// Reads the host's IPv6; tests replace it.
pub(super) type Probe = Arc<dyn Fn() -> HostIpv6 + Send + Sync>;

/// The host's IPv6 as a TUN build uses it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Ipv6State {
    pub ipv6: bool,
    pub no_host_ipv6_route: bool,
}

/// What a TUN instance keeps besides `Live`.
pub(super) struct TunState {
    /// The host's override of dns-local's servers, those outside the
    /// tunnel (zones kept); empty: the system's.
    local_dns: Vec<Server>,
    probe: Mutex<Probe>,
    /// The last probe's result, which the next translation uses.
    host: Mutex<Ipv6State>,
    /// The core's own dns-local, serving sail on loopback (desktop TUN
    /// instances, from `Engine::new`): sail's dns-local server points here.
    listener: Mutex<Option<listener::Listener>>,
    /// The default interface as sail last reported it: what dns-local reads
    /// the resolvers of.
    interface: Arc<Mutex<Option<Interface>>>,
}

impl TunState {
    pub(super) fn new(config: &EngineConfig) -> Self {
        Self {
            // `Engine::new` refused one that does not parse.
            local_dns: local_dns(config).unwrap_or_default(),
            probe: Mutex::new(Arc::new(system_probe)),
            host: Mutex::default(),
            listener: Mutex::new(None),
            interface: Arc::default(),
        }
    }
}

/// What `Engine::new` refuses in a configuration: a TUN instance's bad
/// dns-local servers, a mobile TUN descriptor elsewhere, and mobile socket
/// protection on a desktop platform. Standard mobile probes need protection too.
pub(super) fn check(config: &EngineConfig) -> Result<(), Error> {
    let fd = config.tun.as_ref().and_then(|tun| tun.fd);
    let mobile_tun = config.role == Role::Tun && crate::mobile::mobile(config.platform);
    if fd.is_some() && !mobile_tun {
        return Err(Error::invalid(
            codes::CORE_OPERATION_FAILED,
            "tun.fd",
            "only a TUN instance on iOS or Android takes the host's TUN",
        ));
    }
    if fd.is_some_and(|fd| fd < 0) {
        return Err(Error::invalid(
            codes::CORE_OPERATION_FAILED,
            "tun.fd",
            "not a file descriptor",
        ));
    }
    if config.socket_protect.is_some() && !crate::mobile::mobile(config.platform) {
        return Err(Error::invalid(
            codes::CORE_OPERATION_FAILED,
            "socket_protect",
            "only iOS or Android instances protect their sockets",
        ));
    }
    if config.role == Role::Tun {
        local_dns(config)?;
    }
    Ok(())
}

/// The host's override of dns-local's servers, those outside the tunnel;
/// with none left (or none given) dns-local reads the default interface's.
fn local_dns(config: &EngineConfig) -> Result<Vec<Server>, Error> {
    let servers = config
        .tun
        .as_ref()
        .map(|tun| tun.local_dns_servers.as_slice())
        .unwrap_or_default();
    translate::local_dns_servers(servers)
        .map_err(|e| Error::invalid(codes::CORE_OPERATION_FAILED, "tun.local_dns_servers", e))
}

/// dns-local as sail's own servers, where the core runs no dns-local of
/// its own (mobile): the host's override, else the system's. sail's DNS
/// servers take a bare IP and dial it without a scope, so a server with a
/// zone (the one way to reach a link-local resolver) is left out, as the
/// core's dns-local leaves out one it cannot reach.
fn sail_local_dns(servers: &[Server]) -> LocalDns {
    let servers: Vec<_> = servers
        .iter()
        .filter(|s| s.zone.is_none())
        .map(|s| std::net::SocketAddr::new(s.ip, s.port))
        .collect();
    if servers.is_empty() {
        LocalDns::System
    } else {
        LocalDns::Servers(servers)
    }
}

/// Desktop TUNs own the default route (auto_route); mobile hosts build the
/// tunnel themselves.
fn desktop(platform: Platform) -> bool {
    matches!(
        platform,
        Platform::Linux | Platform::Macos | Platform::Windows
    )
}

fn system_probe() -> HostIpv6 {
    let available = hostipv6::available();
    HostIpv6 {
        available,
        route: if available {
            hostipv6::route()
        } else {
            Ok(false)
        },
    }
}

/// Names what a build does with IPv6 (Go's hostIPv6Policy).
fn policy(state: Ipv6State) -> &'static str {
    match state {
        Ipv6State { ipv6: false, .. } => "tun_ipv4_only",
        Ipv6State {
            no_host_ipv6_route: true,
            ..
        } => "tun_ipv6_direct_ipv4",
        _ => "tun_ipv6",
    }
}

impl Engine {
    /// Re-probes the host's IPv6 path and, when it differs from the running
    /// build's, reloads (`KernelSwitched`). Nothing while offline: the path
    /// looks lost only because every path is; the change that brings the
    /// network back probes again. Live runs trigger `Inner::reprobe_host_ipv6`
    /// from sail's network events (`engine/network.rs`).
    #[cfg(test)]
    pub(crate) async fn reprobe_host_ipv6(&self) {
        self.inner.reprobe_host_ipv6().await;
    }
}

/// dns-local's interface of `snapshot`: none offline.
fn interface_of(snapshot: &NetworkSnapshot) -> Option<Interface> {
    if snapshot.offline {
        return None;
    }
    snapshot.interface.as_ref().map(|name| Interface {
        index: snapshot.index.unwrap_or(0),
        name: name.clone(),
    })
}

/// The interface dns-local asks the resolvers of: the network the run last
/// reported, else, before it reported one (sail resolving its nodes during
/// its first start), sail's snapshot, readable from the Starting phase on.
fn local_dns_interface(
    current: &Mutex<Option<Interface>>,
    runtime: &dyn crate::runtime::Runtime,
) -> Option<Interface> {
    let known = current.lock().unwrap_or_else(|e| e.into_inner()).clone();
    known.or_else(|| runtime.network().as_ref().and_then(interface_of))
}

impl Inner {
    /// The TUN of a TUN instance (None otherwise), with the host's IPv6 as
    /// last probed.
    pub(super) fn tun_options(&self) -> Option<Tun> {
        if self.config.role != Role::Tun {
            return None;
        }
        let host = *self.tun.host.lock().expect("host ipv6");
        Some(Tun {
            desktop: desktop(self.config.platform),
            ipv6: host.ipv6,
            no_host_ipv6_route: host.no_host_ipv6_route,
            interface_name: translate::interface_name(self.config.platform).into(),
            local_dns: match self.tun.listener.lock().expect("dns-local").as_ref() {
                Some(listener) => LocalDns::Listener(listener.addr()),
                None => sail_local_dns(&self.tun.local_dns),
            },
        })
    }

    /// Starts the core's own dns-local (Go: internal/localdns) on a desktop
    /// TUN instance: a loopback listener sail's dns-local server points to.
    /// It reads the default interface's resolvers (or the host's override)
    /// and asks them through sail's direct outbound, which binds the
    /// physical interface; sail's network events make it read them again.
    pub(super) async fn start_local_dns(&self) -> Result<(), Error> {
        if self.config.role != Role::Tun || !desktop(self.config.platform) {
            return Ok(());
        }
        // Zones kept: a link-local resolver of the default interface is
        // dialled with its index, one of another interface left out
        // (localdns::servers::usable).
        let overridden = self.tun.local_dns.clone();
        let current = self.tun.interface.clone();
        let runtime = self.runtime.clone();
        let started = std::time::Instant::now();
        let cache = Cache::new(
            move |iface: &Interface| {
                if overridden.is_empty() {
                    localdns::source::system(iface)
                } else {
                    localdns::source::overridden(&overridden)
                }
            },
            move || local_dns_interface(&current, runtime.as_ref()),
            localdns::servers::tunnel_prefixes(),
            move || started.elapsed(),
            |change: &Change| {
                tracing::info!(
                    interface = change.interface.as_str(),
                    source = change.source.as_str(),
                    servers = change.servers_field(),
                    error = change.error.as_deref(),
                    "local dns servers"
                );
            },
        );
        let dns = localdns::LocalDns::new(
            Arc::new(cache),
            Arc::new(Hosts::system()),
            Arc::new(localdns::RuntimeDial {
                runtime: self.runtime.clone(),
                outbound: translate::DIRECT_TAG.into(),
            }),
        );
        let listener = listener::start(Arc::new(dns)).await.map_err(|e| {
            Error::new(
                codes::CORE_OPERATION_FAILED,
                false,
                format!("dns-local: {e}"),
            )
        })?;
        tracing::info!(addr = %listener.addr(), "dns-local listening");
        *self.tun.listener.lock().expect("dns-local") = Some(listener);
        Ok(())
    }

    /// sail reported the network: dns-local follows the default interface
    /// and reads its resolvers again at the next query.
    /// Before the runtime stops (stop, restart, shutdown): dns-local's
    /// queries under way end, so that sail's stop waits for none of their
    /// dials (#221).
    pub(super) fn cancel_dns_queries(&self) {
        if let Some(listener) = self.tun.listener.lock().expect("dns-local").as_ref() {
            listener.cancel_queries();
        }
    }

    pub(super) fn local_dns_network(&self, snapshot: &NetworkSnapshot) {
        let interface = interface_of(snapshot);
        *self.tun.interface.lock().unwrap_or_else(|e| e.into_inner()) = interface;
        if let Some(listener) = self.tun.listener.lock().expect("dns-local").as_ref() {
            listener.invalidate();
        }
    }

    /// Probes the host's IPv6 for the next translation (apply and start).
    pub(super) fn probe_host_ipv6(&self) {
        if self.config.role != Role::Tun {
            return;
        }
        let state = self.read_host_ipv6();
        *self.tun.host.lock().expect("host ipv6") = state;
    }

    /// Pre-enables per-interface IPv6 on the Linux desktop TUN before sail
    /// opens it when `net.ipv6.conf.default.disable_ipv6 != 0`. Returns `false`
    /// if pre-enabling failed and `tun.host` was downgraded to IPv4-only (the
    /// caller re-translates so sail's `strict_route` installs `9091/v6
    /// unreachable` instead of failing start or leaking IPv6).
    pub(super) fn prepare_linux_tun_ipv6(&self) -> bool {
        if !self.guards_routing() {
            return true;
        }
        let host = *self.tun.host.lock().expect("host ipv6");
        if !host.ipv6 || !hostipv6::linux::default_disabled() {
            return true;
        }
        let interface = translate::interface_name(self.config.platform);
        if let Err(e) = crate::tunrules::prepare_tun_ipv6(interface) {
            tracing::warn!(
                interface,
                error = %e,
                "cannot enable ipv6 on persistent tun before start; falling back to ipv4-only tun with strict ipv6 block"
            );
            *self.tun.host.lock().expect("host ipv6") = Ipv6State {
                ipv6: false,
                no_host_ipv6_route: false,
            };
            return false;
        }
        true
    }

    /// Best-effort preparation when putting a previously built configuration
    /// back after a failed full restart.
    pub(super) fn prepare_linux_tun_ipv6_for(&self, config_json: &str) {
        if !self.guards_routing()
            || !config_json.contains(translate::TUN_INET6_ADDRESS)
            || !hostipv6::linux::default_disabled()
        {
            return;
        }
        let interface = translate::interface_name(self.config.platform);
        if let Err(e) = crate::tunrules::prepare_tun_ipv6(interface) {
            tracing::warn!(
                interface,
                error = %e,
                "cannot prepare persistent tun ipv6 for rollback"
            );
        }
    }

    /// Best-effort cleanup of an unattached persistent TUN and the scope's
    /// routing tables after the runtime stops or fails to start.
    pub(super) fn cleanup_linux_tun_best_effort(&self) {
        if !self.guards_routing() {
            return;
        }
        let scope =
            crate::tunrules::Scope::desktop(translate::interface_name(self.config.platform));
        if let Err(e) = crate::tunrules::teardown_after_stop(&scope) {
            tracing::warn!(error = %e, "tun routing teardown after stop");
        }
    }

    /// The host's IPv6 now, logged. A route that cannot be read keeps IPv6
    /// as before (no hand-off). Mobile: the tunnel's IPv6 is always on, and
    /// the path is the pushed network's; none pushed yet, or offline, is
    /// read as a path (no hand-off): the next network probes again.
    fn read_host_ipv6(&self) -> Ipv6State {
        if !desktop(self.config.platform) {
            let route = self.host_ipv6_route();
            let state = Ipv6State {
                ipv6: true,
                no_host_ipv6_route: route == Some(false),
            };
            tracing::info!(host_ipv6_route = route, policy = policy(state), "host ipv6");
            return state;
        }
        let probe = self.tun.probe.lock().expect("host ipv6 probe").clone();
        let host = probe();
        let route = host.route.clone().unwrap_or(true);
        let state = Ipv6State {
            ipv6: host.available,
            no_host_ipv6_route: host.available && !route,
        };
        tracing::info!(
            host_ipv6_enabled = host.available,
            host_ipv6_route = route,
            policy = policy(state),
            error = host.route.as_ref().err().map(String::as_str),
            "host ipv6"
        );
        state
    }

    pub(super) async fn reprobe_host_ipv6(self: &Arc<Self>) {
        if self.config.role != Role::Tun {
            return;
        }
        if self.admit().is_err() {
            return;
        }
        // Like a lifecycle call: an apply that ran in between built for the
        // state now, and then nothing changes here.
        let _op = self.op.lock().await;
        let (profile, mode, selected, pins, ingress_order, handed_off) = {
            let live = self.live();
            if live.offline {
                tracing::debug!(
                    reason = "no default interface",
                    "host ipv6 re-probe skipped"
                );
                return;
            }
            if !live.running || live.shut_down || live.fatal.is_some() {
                return;
            }
            let Some(a) = &live.applied else {
                return;
            };
            (
                a.profile.clone(),
                a.mode,
                a.selected.clone(),
                a.pins.clone(),
                a.ingress_order.clone(),
                a.translation.direct_ipv6_hand_off,
            )
        };
        let previous = *self.tun.host.lock().expect("host ipv6");
        let state = self.read_host_ipv6();
        if !state.ipv6 || (previous.ipv6 && state.no_host_ipv6_route == handed_off) {
            // Unchanged; a host that disabled IPv6 changes the TUN itself and
            // is left to the next apply or start.
            return;
        }
        // An expired profile is not built again (contract 4.1).
        if let Some(error) = super::rule_sets::expired(&profile) {
            self.rebuild_failed(error, "host ipv6 rebuild failed");
            return;
        }
        *self.tun.host.lock().expect("host ipv6") = state;
        let build = || {
            translate::translate(
                &profile,
                &self.options(mode, &selected, &pins, &ingress_order),
            )
        };
        let translation = match build() {
            Ok(translation) => translation,
            Err(e) => {
                tracing::error!(previous_policy = policy(previous), policy = policy(state),
                        rebuilt = false, error = %e, "host ipv6 changed");
                return;
            }
        };
        // The selection and the pins are as applied: sail keeps them across
        // a reload. The TUN itself does not change here, so this is a
        // reload; should it ever change, the switch restarts instead.
        let Some(running) = self.live().applied.as_ref().map(|a| a.translation.clone()) else {
            return;
        };
        let (switch, translation, closed, kept) =
            match self.switch_to(&running, translation, &build).await {
                Ok(switched) => (
                    switched.kind,
                    switched.translation,
                    switched.closed,
                    switched.kept,
                ),
                Err(error) => {
                    tracing::error!(previous_policy = policy(previous), policy = policy(state),
                    rebuilt = false, error = %error, "host ipv6 changed");
                    return;
                }
            };
        tracing::info!(
            previous_policy = policy(previous),
            policy = policy(state),
            rebuilt = true,
            "host ipv6 changed"
        );
        {
            let mut live = self.live();
            let Some(applied) = live.applied.as_mut() else {
                return;
            };
            applied.translation = translation;
            let revision = applied.profile.revision.clone();
            drop(live);
            if switch == crate::request::SwitchKind::KernelSwitch {
                self.kernel_switched(&revision, closed, kept);
            }
        }
        self.refresh().await;
    }

    /// Replaces the host IPv6 probe.
    #[cfg(test)]
    pub(super) fn set_host_ipv6_probe(&self, probe: impl Fn() -> HostIpv6 + Send + Sync + 'static) {
        *self.tun.probe.lock().expect("host ipv6 probe") = Arc::new(probe);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::{json, Value};

    use super::super::lifecycle_tests::{drain, kinds, running, R1};
    use super::*;
    use crate::config::TunConfig;
    use crate::event::{Event, EventKind};
    use crate::runtime::fake::{Call, FakeRuntime};

    /// What the injected probe answers, and how often it was asked.
    #[derive(Default)]
    struct Host {
        answer: Mutex<Option<HostIpv6>>,
        asked: AtomicUsize,
    }

    impl Host {
        fn set(&self, available: bool, route: Result<bool, String>) {
            *self.answer.lock().unwrap() = Some(HostIpv6 { available, route });
        }
        fn asked(&self) -> usize {
            self.asked.load(Ordering::SeqCst)
        }
    }

    fn instance(role: Role, platform: Platform) -> (Engine, Arc<FakeRuntime>, Arc<Host>) {
        let fake = Arc::new(FakeRuntime::default());
        let engine = Engine::with_runtime(
            EngineConfig::new(role, platform, "/nonexistent"),
            fake.clone(),
        );
        let host = Arc::new(Host::default());
        host.set(true, Ok(true));
        let probe = host.clone();
        engine.inner.set_host_ipv6_probe(move || {
            probe.asked.fetch_add(1, Ordering::SeqCst);
            probe.answer.lock().unwrap().clone().expect("an answer")
        });
        (engine, fake, host)
    }

    fn tun_inbounds(config: &str) -> Vec<Value> {
        let config: Value = serde_json::from_str(config).unwrap();
        config["inbounds"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|inbound| inbound["type"] == "tun")
            .cloned()
            .collect()
    }

    fn hands_off(fake: &FakeRuntime) -> bool {
        fake.config().unwrap().contains("proxy_and_direct")
    }

    fn reloads(fake: &FakeRuntime) -> usize {
        fake.calls()
            .iter()
            .filter(|call| matches!(call, Call::Reload(_)))
            .count()
    }

    #[tokio::test]
    async fn a_tun_instance_runs_a_tun_inbound_a_standard_one_does_not() {
        let (engine, fake, host) = instance(Role::Tun, Platform::Linux);
        running(&engine).await;
        let inbounds = tun_inbounds(&fake.config().unwrap());
        assert_eq!(inbounds.len(), 1, "{inbounds:?}");
        assert_eq!(inbounds[0]["interface_name"], "ppvpn0");
        assert_eq!(inbounds[0]["auto_route"], true);
        assert_eq!(inbounds[0]["address"].as_array().unwrap().len(), 2, "IPv6");
        assert_eq!(host.asked(), 2, "probed on apply and on start");

        let (standard, fake, host) = instance(Role::Standard, Platform::Linux);
        running(&standard).await;
        assert!(tun_inbounds(&fake.config().unwrap()).is_empty());
        assert_eq!(host.asked(), 0);
    }

    #[tokio::test]
    async fn mobile_tun_has_no_auto_route_and_no_probe() {
        let (engine, fake, host) = instance(Role::Tun, Platform::Android);
        running(&engine).await;
        let inbounds = tun_inbounds(&fake.config().unwrap());
        assert_eq!(inbounds.len(), 1);
        assert_eq!(inbounds[0].get("auto_route"), None);
        assert_eq!(inbounds[0].get("interface_name"), None);
        assert_eq!(host.asked(), 0);
        // The tunnel the host built from tun_settings.
        let settings = crate::tun_settings(Platform::Android).unwrap();
        assert_eq!(
            inbounds[0]["address"],
            json!([settings.ipv4_address, settings.ipv6_address])
        );
        assert_eq!(inbounds[0]["mtu"], settings.mtu);
    }

    /// Mobile (#511): the network the host pushed decides the hand-off, at
    /// start and when it changes; the system probe is never asked.
    #[tokio::test]
    async fn a_mobile_tun_follows_the_pushed_networks_ipv6() {
        let wifi = |addresses: &[&str]| {
            crate::NetworkState::new("wlan0", crate::NetworkKind::Wifi)
                .with_addresses(addresses.iter().map(|a| a.to_string()).collect())
        };
        let (engine, fake, host) = instance(Role::Tun, Platform::Android);
        engine
            .set_network_state(wifi(&["192.168.1.2/24", "fe80::2/64"]))
            .unwrap();
        running(&engine).await;
        assert!(hands_off(&fake), "no global IPv6 at start");
        let mut rx = engine.subscribe(&[EventKind::KernelSwitched]);

        engine
            .set_network_state(wifi(&["192.168.1.2/24", "2001:db8::2/64"]))
            .unwrap();
        engine.reprobe_host_ipv6().await;
        assert_eq!(reloads(&fake), 1);
        assert!(!hands_off(&fake));
        assert_eq!(kinds(&drain(&mut rx)), [EventKind::KernelSwitched]);

        // Unchanged: nothing.
        engine.reprobe_host_ipv6().await;
        assert_eq!(reloads(&fake), 1);

        engine.set_network_state(wifi(&["10.0.0.2/24"])).unwrap();
        engine.reprobe_host_ipv6().await;
        assert_eq!(reloads(&fake), 2);
        assert!(hands_off(&fake));
        assert_eq!(host.asked(), 0);
    }

    #[test]
    fn mobile_instances_take_protection_but_only_tun_takes_the_hosts_tun() {
        let protect = || crate::SocketProtect::new(|_| Ok(()));
        let field = |config: EngineConfig| check(&config).unwrap_err().field;
        for platform in [Platform::Ios, Platform::Android] {
            let tun = EngineConfig::new(Role::Tun, platform, "/x");
            check(
                &tun.clone()
                    .with_tun(TunConfig::new().with_fd(3))
                    .with_socket_protect(protect()),
            )
            .unwrap();
            // Without them sail opens the device (lab hosts).
            check(&tun.clone().with_tun(TunConfig::new())).unwrap();
            assert_eq!(
                field(tun.with_tun(TunConfig::new().with_fd(-1))).as_deref(),
                Some("tun.fd")
            );
            let standard = EngineConfig::new(Role::Standard, platform, "/x");
            assert_eq!(
                field(standard.clone().with_tun(TunConfig::new().with_fd(3))).as_deref(),
                Some("tun.fd")
            );
            check(&standard.with_socket_protect(protect())).unwrap();
        }
        let desktop = EngineConfig::new(Role::Tun, Platform::Linux, "/x");
        assert_eq!(
            field(desktop.clone().with_tun(TunConfig::new().with_fd(3))).as_deref(),
            Some("tun.fd")
        );
        assert_eq!(
            field(desktop.with_socket_protect(protect())).as_deref(),
            Some("socket_protect")
        );
    }

    #[tokio::test]
    async fn the_probe_decides_the_tun_ipv6_and_the_hand_off() {
        let (engine, fake, host) = instance(Role::Tun, Platform::Linux);
        host.set(true, Ok(false));
        running(&engine).await;
        assert!(hands_off(&fake));

        // IPv6 disabled: an IPv4-only TUN, no hand-off.
        let (engine, fake, host) = instance(Role::Tun, Platform::Linux);
        host.set(false, Ok(false));
        running(&engine).await;
        let inbounds = tun_inbounds(&fake.config().unwrap());
        assert_eq!(inbounds[0]["address"].as_array().unwrap().len(), 1);
        assert!(!hands_off(&fake));

        // A route that cannot be read: IPv6 as before.
        let (engine, fake, host) = instance(Role::Tun, Platform::Linux);
        host.set(true, Err("cannot read".into()));
        running(&engine).await;
        assert!(!hands_off(&fake));

        // Started IPv4-only (e.g. default.disable_ipv6=1 with no IPv6 link),
        // then a newly connected interface brings IPv6 up: re-probe restarts
        // the TUN with IPv6 enabled so IPv6 cannot bypass it.
        let (engine, fake, host) = instance(Role::Tun, Platform::Linux);
        host.set(false, Ok(false));
        running(&engine).await;
        assert_eq!(
            tun_inbounds(&fake.config().unwrap())[0]["address"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        host.set(true, Ok(true));
        engine.reprobe_host_ipv6().await;
        assert_eq!(
            tun_inbounds(&fake.config().unwrap())[0]["address"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }

    #[tokio::test]
    async fn local_dns_servers_override_the_system_and_bad_ones_fail_new() {
        let config = EngineConfig::new(Role::Tun, Platform::Linux, "/nonexistent")
            .with_tun(TunConfig::new().with_local_dns_servers(vec!["192.0.2.53".into()]));
        let engine = Engine::with_runtime(config, Arc::new(FakeRuntime::default()));
        assert_eq!(
            engine.inner.tun_options().unwrap().local_dns,
            LocalDns::Servers(vec!["192.0.2.53:53".parse().unwrap()])
        );
        let (engine, _, _) = engine_default();
        assert_eq!(
            engine.inner.tun_options().unwrap().local_dns,
            LocalDns::System
        );

        let dir =
            std::env::temp_dir().join(format!("ppvpn-core-engine-tun-dns-{}", std::process::id()));
        let err = Engine::new(
            EngineConfig::new(Role::Tun, Platform::Linux, dir)
                .with_tun(TunConfig::new().with_local_dns_servers(vec!["not-an-ip".into()])),
        )
        .await
        .unwrap_err();
        assert_eq!(
            (err.code, err.field.as_deref(), err.retryable),
            (
                codes::CORE_OPERATION_FAILED,
                Some("tun.local_dns_servers"),
                false
            )
        );
        // Zones do not make a bad entry good.
        for bad in [
            "[fe80::1%en0]",
            "[fe80::1%en0]:0",
            "fe80::1%",
            "192.0.2.53%en0",
        ] {
            let err = check(
                &EngineConfig::new(Role::Tun, Platform::Linux, "/nonexistent")
                    .with_tun(TunConfig::new().with_local_dns_servers(vec![bad.into()])),
            )
            .unwrap_err();
            assert_eq!(
                (err.code, err.field.as_deref()),
                (codes::CORE_OPERATION_FAILED, Some("tun.local_dns_servers")),
                "{bad}"
            );
        }
    }

    fn zoned_config(platform: Platform) -> EngineConfig {
        EngineConfig::new(Role::Tun, platform, "/nonexistent").with_tun(
            TunConfig::new().with_local_dns_servers(vec![
                "[fe80::1%eth0]:53".into(),
                "fe80::2%eth1".into(),
                "10.60.159.90".into(),
                " 192.0.2.53 ".into(),
                "[2001:db8::53]:5353".into(),
            ]),
        )
    }

    /// Go: TestLocalDNSServers. A link-local resolver with its zone (by
    /// interface name, as hosts read it from the system) is accepted, kept
    /// in order with the rest, less those inside the tunnel, and dns-local
    /// dials it with the default interface's index; one of another
    /// interface is left out (that part:
    /// localdns::servers::tests::usable_leaves_out_tunnel_loopback_and_foreign_link_local).
    #[tokio::test]
    async fn zoned_link_local_servers_reach_dns_local_with_their_zone() {
        let config = zoned_config(Platform::Linux);
        assert!(check(&config).is_ok());
        let fake = Arc::new(FakeRuntime::default());
        let engine = Engine::with_runtime(config, fake.clone());
        engine.inner.set_host_ipv6_probe(|| HostIpv6 {
            available: true,
            route: Ok(true),
        });
        let server = |ip: &str, zone: Option<&str>, port| Server {
            ip: ip.parse().unwrap(),
            zone: zone.map(str::to_owned),
            port,
        };
        assert_eq!(
            engine.inner.tun.local_dns,
            vec![
                server("fe80::1", Some("eth0"), 53),
                server("fe80::2", Some("eth1"), 53),
                server("192.0.2.53", None, 53),
                server("2001:db8::53", None, 5353),
            ]
        );

        engine.inner.start_local_dns().await.unwrap();
        running(&engine).await;
        // The dial is all this looks at: held, so no answer is read (the
        // fake's echo would hand back the query itself, never an answer).
        fake.hang_dials();
        let addr = match engine.inner.tun_options().unwrap().local_dns {
            LocalDns::Listener(addr) => addr,
            other => panic!("{other:?}"),
        };
        let mut query = hickory_proto::op::Message::new(
            7,
            hickory_proto::op::MessageType::Query,
            hickory_proto::op::OpCode::Query,
        );
        query.add_query(hickory_proto::op::Query::query(
            "example.com.".parse().unwrap(),
            hickory_proto::rr::RecordType::A,
        ));
        let client = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        client
            .send_to(&query.to_vec().unwrap(), addr)
            .await
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while fake.pending_dials() == 0 {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("dns-local dials");
        let dialed: Vec<std::net::SocketAddr> = fake
            .calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::DialUdp(_, crate::runtime::Target::Addr(to)) => Some(to),
                _ => None,
            })
            .collect();
        // sail's network is eth0, index 2.
        let first = std::net::SocketAddr::V6(std::net::SocketAddrV6::new(
            "fe80::1".parse().unwrap(),
            53,
            0,
            2,
        ));
        assert_eq!(dialed.first(), Some(&first), "{dialed:?}");
        engine.stop().await.unwrap();
    }

    /// Where sail asks the servers itself (mobile): sail's DNS servers take
    /// a bare IP and dial it without a scope, so zoned servers are left out;
    /// with none left, the system's.
    #[tokio::test]
    async fn sail_asks_the_servers_without_a_zone() {
        let engine = Engine::with_runtime(
            zoned_config(Platform::Android),
            Arc::new(FakeRuntime::default()),
        );
        assert_eq!(
            engine.inner.tun_options().unwrap().local_dns,
            LocalDns::Servers(vec![
                "192.0.2.53:53".parse().unwrap(),
                "[2001:db8::53]:5353".parse().unwrap(),
            ])
        );
        for servers in [
            vec!["fe80::1%wlan0".to_string()],
            vec!["10.60.159.90".to_string()],
        ] {
            let engine = Engine::with_runtime(
                EngineConfig::new(Role::Tun, Platform::Android, "/nonexistent")
                    .with_tun(TunConfig::new().with_local_dns_servers(servers)),
                Arc::new(FakeRuntime::default()),
            );
            assert_eq!(
                engine.inner.tun_options().unwrap().local_dns,
                LocalDns::System
            );
        }
    }

    fn engine_default() -> (Engine, Arc<FakeRuntime>, Arc<Host>) {
        instance(Role::Tun, Platform::Linux)
    }

    #[tokio::test]
    async fn a_changed_ipv6_path_switches_kernels() {
        let (engine, fake, host) = engine_default();
        running(&engine).await;
        assert!(!hands_off(&fake));
        let mut rx = engine.subscribe(&[EventKind::KernelSwitched]);

        // The host joins an IPv4-only network.
        host.set(true, Ok(false));
        engine.reprobe_host_ipv6().await;
        assert_eq!(reloads(&fake), 1);
        assert!(hands_off(&fake));
        let events = drain(&mut rx);
        assert_eq!(kinds(&events), [EventKind::KernelSwitched]);
        assert!(matches!(&events[0], Event::KernelSwitched { revision, .. } if revision == R1));

        // And back.
        host.set(true, Ok(true));
        engine.reprobe_host_ipv6().await;
        assert_eq!(reloads(&fake), 2);
        assert!(!hands_off(&fake));
        assert_eq!(kinds(&drain(&mut rx)), [EventKind::KernelSwitched]);
    }

    #[tokio::test]
    async fn an_unchanged_ipv6_path_does_nothing() {
        let (engine, fake, host) = engine_default();
        running(&engine).await;
        let mut rx = engine.subscribe(EventKind::ALL);
        let calls = fake.calls().len();
        engine.reprobe_host_ipv6().await;
        assert_eq!(host.asked(), 3, "probed");
        assert_eq!(fake.calls().len(), calls, "nothing sent to the runtime");
        assert!(drain(&mut rx).is_empty());

        // IPv6 disabled meanwhile: left to the next apply or start.
        host.set(false, Ok(false));
        engine.reprobe_host_ipv6().await;
        assert_eq!(fake.calls().len(), calls);
        assert!(drain(&mut rx).is_empty());
    }

    #[tokio::test]
    async fn offline_or_stopped_does_not_probe() {
        let (engine, fake, host) = engine_default();
        running(&engine).await;
        engine.on_network(None);
        host.set(true, Ok(false));
        engine.reprobe_host_ipv6().await;
        assert_eq!(host.asked(), 2, "not probed offline");
        assert_eq!(reloads(&fake), 0);

        engine.on_network(Some(("eth0", 2)));
        engine.stop().await.unwrap();
        engine.reprobe_host_ipv6().await;
        assert_eq!(host.asked(), 2, "not probed while stopped");
        assert_eq!(reloads(&fake), 0);
    }

    #[tokio::test]
    async fn a_desktop_tun_instance_serves_dns_local_on_loopback() {
        let (engine, _fake, _) = instance(Role::Tun, Platform::Linux);
        engine.inner.start_local_dns().await.unwrap();
        match engine.inner.tun_options().unwrap().local_dns {
            LocalDns::Listener(addr) => {
                assert!(addr.ip().is_loopback());
                assert_ne!(addr.port(), 0);
            }
            other => panic!("{other:?}"),
        }
        // sail's network becomes dns-local's interface; offline, none.
        engine.inner.local_dns_network(&NetworkSnapshot {
            interface: Some("eth0".into()),
            index: Some(2),
            ..NetworkSnapshot::default()
        });
        assert_eq!(
            *engine.inner.tun.interface.lock().unwrap(),
            Some(Interface {
                index: 2,
                name: "eth0".into()
            })
        );
        engine.inner.local_dns_network(&NetworkSnapshot {
            offline: true,
            ..NetworkSnapshot::default()
        });
        assert_eq!(*engine.inner.tun.interface.lock().unwrap(), None);
    }

    /// During the first start, before the run reported its network, sail
    /// resolves its nodes through dns-local: it reads sail's snapshot (ready
    /// from the Starting phase on) and dials through direct.
    #[tokio::test]
    async fn dns_local_works_during_the_first_start() {
        let (engine, fake, _) = instance(Role::Tun, Platform::Linux);
        engine.inner.start_local_dns().await.unwrap();
        engine
            .apply(crate::request::ApplyRequest::new(
                super::super::lifecycle_tests::profile(R1),
            ))
            .await
            .unwrap();
        let gate = fake.hold_start();
        let starting = {
            let engine = engine.clone();
            tokio::spawn(async move { engine.start().await })
        };
        let mut states = crate::runtime::Runtime::states(fake.as_ref());
        while *states.borrow_and_update() != crate::runtime::RuntimeState::Starting {
            states.changed().await.unwrap();
        }
        // Not reported yet: the run has not started.
        assert_eq!(*engine.inner.tun.interface.lock().unwrap(), None);
        let current = engine.inner.tun.interface.clone();
        assert_eq!(
            local_dns_interface(&current, engine.inner.runtime.as_ref()),
            Some(Interface {
                index: 2,
                name: "eth0".into()
            })
        );
        let dial = localdns::RuntimeDial {
            runtime: engine.inner.runtime.clone(),
            outbound: translate::DIRECT_TAG.into(),
        };
        let server = "192.0.2.53:53".parse().unwrap();
        assert!(localdns::Dial::udp(&dial, server).await.is_ok());
        gate.notify_one();
        starting.await.unwrap().unwrap();
    }

    /// A dns-local query hung in its dial (a resolver that does not
    /// answer) ends when the instance stops: sail's stop waits for no dial
    /// of ours, and the stop returns at once (#221).
    #[tokio::test]
    async fn stop_ends_the_dns_local_queries_under_way() {
        let fake = Arc::new(FakeRuntime::default());
        let engine = Engine::with_runtime(
            EngineConfig::new(Role::Tun, Platform::Linux, "/nonexistent")
                .with_tun(TunConfig::new().with_local_dns_servers(vec!["192.0.2.53:53".into()])),
            fake.clone(),
        );
        engine.inner.set_host_ipv6_probe(|| HostIpv6 {
            available: true,
            route: Ok(true),
        });
        engine.inner.start_local_dns().await.unwrap();
        running(&engine).await;
        fake.hang_dials();
        let addr = match engine.inner.tun_options().unwrap().local_dns {
            LocalDns::Listener(addr) => addr,
            other => panic!("{other:?}"),
        };
        let mut query = hickory_proto::op::Message::new(
            7,
            hickory_proto::op::MessageType::Query,
            hickory_proto::op::OpCode::Query,
        );
        query.add_query(hickory_proto::op::Query::query(
            "example.com.".parse().unwrap(),
            hickory_proto::rr::RecordType::A,
        ));
        let client = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        client
            .send_to(&query.to_vec().unwrap(), addr)
            .await
            .unwrap();
        while fake.pending_dials() == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let started = std::time::Instant::now();
        engine.stop().await.unwrap();
        assert!(
            started.elapsed() < std::time::Duration::from_millis(500),
            "{:?}",
            started.elapsed()
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert_eq!(fake.pending_dials(), 0, "the hung dial is dropped");
    }

    #[tokio::test]
    async fn only_desktop_tun_instances_run_dns_local() {
        for (role, platform) in [
            (Role::Standard, Platform::Linux),
            (Role::Tun, Platform::Ios),
        ] {
            let (engine, _fake, _) = instance(role, platform);
            engine.inner.start_local_dns().await.unwrap();
            assert!(engine.inner.tun.listener.lock().unwrap().is_none());
        }
    }
}
