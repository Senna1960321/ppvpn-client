//! The guard (Linux): one task that hears the deletions in the scope, checks
//! the snapshot against what is listed, and puts back what is missing.

use std::ffi::CString;
use std::io;
use std::os::fd::AsRawFd;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::unix::AsyncFd;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use super::netlink::{Netlink, Notification, Watch};
use super::replies;
use super::{
    dns_routes, missing, names_all, restore_order, route_restore_order, Action, Family, Route,
    Rule, Scope, TunRoutingStatus,
};

const TUNSETIFF: libc::Ioctl = 0x4004_54ca;
const TUNSETPERSIST: libc::Ioctl = 0x4004_54cb;

/// Timing, and whether to put back at all; tests shorten and switch off.
#[derive(Debug, Clone)]
pub(crate) struct Tuning {
    /// Merges a burst of deletions (networkd drops the rules one by one)
    /// into one check.
    pub settle: Duration,
    /// The backstop for notifications lost to a full socket buffer
    /// (ENOBUFS) or never sent.
    pub periodic: Duration,
    /// More restores than `flap_limit` within `flap_window` is logged as an
    /// error (something keeps deleting them); restoring goes on.
    pub flap_window: Duration,
    pub flap_limit: usize,
    /// Off: what is missing is reported `Broken` at once, so a test can
    /// prove the putting back is what brings it back.
    pub restore: bool,
}

impl Default for Tuning {
    fn default() -> Tuning {
        Tuning {
            settle: Duration::from_millis(50),
            periodic: Duration::from_secs(30),
            flap_window: Duration::from_secs(10),
            flap_limit: 10,
            restore: true,
        }
    }
}

/// Watches the scope and puts back what goes missing from the snapshot.
/// Stop it before the TUN closes: sail's own cleanup must not be undone.
/// Dropping it stops it too.
pub(crate) struct Guard {
    requests: Option<mpsc::Sender<Request>>,
    /// Set by `stop`; a check holds it from its first read to its last
    /// write, so once `stop` has it, the routing is no longer touched.
    stopped: Arc<Mutex<bool>>,
    task: Option<JoinHandle<()>>,
}

#[derive(Debug, Clone)]
struct Request {
    reason: String,
    /// The netlink port that asked for a deletion (0: the kernel); named
    /// only when a check acts on it.
    sender: Option<u32>,
    settle: bool,
}

impl Guard {
    /// Snapshots the scope and starts watching it; on a tokio runtime, right
    /// after sail started the TUN. Never fails: a guard that cannot start
    /// reports `Unguarded` and does nothing, the routing being as sail
    /// installed it.
    pub(crate) fn start(scope: Scope) -> (Guard, watch::Receiver<TunRoutingStatus>) {
        Guard::start_with(scope, Tuning::default())
    }

    pub(crate) fn start_with(
        scope: Scope,
        tuning: Tuning,
    ) -> (Guard, watch::Receiver<TunRoutingStatus>) {
        let stopped = Arc::new(Mutex::new(false));
        match Worker::new(scope, tuning, stopped.clone()) {
            Ok((worker, watch)) => {
                let (status, statuses) = watch::channel(TunRoutingStatus::Ok);
                let (requests, requests_rx) = mpsc::channel(16);
                let task = tokio::spawn(worker.run(watch, requests_rx, status));
                let guard = Guard {
                    requests: Some(requests),
                    stopped,
                    task: Some(task),
                };
                (guard, statuses)
            }
            Err(e) => {
                tracing::error!(error = %e, "tun routing unguarded");
                let (_, statuses) = watch::channel(TunRoutingStatus::Unguarded {
                    error: e.to_string(),
                });
                let guard = Guard {
                    requests: None,
                    stopped,
                    task: None,
                };
                (guard, statuses)
            }
        }
    }

    /// Asks for a check now (after a kernel switch, a default interface
    /// change). A check already queued sees the same state.
    pub(crate) fn check(&self, reason: &str) {
        if let Some(requests) = &self.requests {
            let _ = requests.try_send(Request {
                reason: reason.to_owned(),
                sender: None,
                settle: false,
            });
        }
    }

    /// Stops it; on return it no longer touches the routing (a check under
    /// way is waited for: milliseconds). Synchronous, for a cleanup step.
    pub(crate) fn stop(mut self) {
        self.halt();
    }

    fn halt(&mut self) {
        *self.stopped.lock().unwrap_or_else(|e| e.into_inner()) = true;
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.halt();
    }
}

/// Even a failed route sweep must attempt to clean up the nft table. A
/// previously installed reply rule makes an nft permission error actionable.
fn clear_policy(scope: &Scope) -> io::Result<usize> {
    let routes = Netlink::open().and_then(|mut nl| nl.delete_scope(scope));
    let had_reply_rules = routes.as_ref().is_ok_and(|(_, had)| *had);
    let table = replies::remove(&scope.interface, had_reply_rules);
    let (deleted, _) = routes?;
    table?;
    Ok(deleted)
}

/// Removes any unattached persistent TUN of the scope, every rule of either
/// family in the scope's priorities, and every route of its tables, whatever
/// made them: what a previous instance left (a crash before cleanup). Nothing
/// else is touched.
pub(crate) fn sweep(scope: &Scope) -> io::Result<usize> {
    reap_unattached_tun(&scope.interface)?;
    let deleted = clear_policy(scope)?;
    if deleted > 0 {
        tracing::info!(deleted, "tun routing leftovers removed");
    }
    Ok(deleted)
}

/// Cleans up what [`prepare_tun_ipv6`] and [`Guard`] added (or restored while
/// a failing runtime was tearing down) once the runtime has stopped: an
/// unattached persistent TUN device and any leftover rules or routes in the
/// scope.
pub(crate) fn teardown_after_stop(scope: &Scope) -> io::Result<()> {
    let tun_err = reap_unattached_tun(&scope.interface).err();
    let scope_err = clear_policy(scope).err();
    if let Some(e) = tun_err.or(scope_err) {
        return Err(e);
    }
    Ok(())
}

/// Pre-creates `interface` as a persistent TUN with per-interface IPv6 enabled
/// (`/proc/sys/net/ipv6/conf/<interface>/disable_ipv6 = 0`) before sail opens
/// it. Needed when `net.ipv6.conf.default.disable_ipv6 = 1` while another host
/// interface has active IPv6: without this, the kernel inherits
/// `default.disable_ipv6 = 1` onto a newly created TUN inside `tun-rs` before
/// `SIOCSIFADDR` runs, causing IPv6 address assignment to fail with `EACCES`.
pub(crate) fn prepare_tun_ipv6(interface: &str) -> io::Result<()> {
    let file = match open_tun(interface) {
        Ok(file) => file,
        // A live owner holds the device; leave it untouched so sail surfaces
        // its normal conflict error.
        Err(e) if e.raw_os_error() == Some(libc::EBUSY) => return Ok(()),
        Err(e) => return Err(e),
    };
    // Enable IPv6 before setting IFF_PERSIST: if /proc/sys is read-only or
    // rejects the write, dropping `file` destroys the transient device at once.
    std::fs::write(
        format!("/proc/sys/net/ipv6/conf/{interface}/disable_ipv6"),
        b"0\n",
    )?;
    // SAFETY: `file` is a valid TUN character device fd after `TUNSETIFF`;
    // the kernel reads `TUNSETPERSIST`'s argument as an integer (0 or non-0),
    // not a pointer.
    if unsafe { libc::ioctl(file.as_raw_fd(), TUNSETPERSIST, 1 as libc::c_ulong) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Destroys `interface` if it is a persistent TUN with no open file descriptor
/// attached. If a live instance holds it open (`EBUSY`), or if it does not
/// exist or is not a TUN device (`EINVAL`), nothing is touched.
pub(crate) fn reap_unattached_tun(interface: &str) -> io::Result<()> {
    validate_tun_name(interface)?;
    if link_index(interface).is_err() {
        return Ok(());
    }
    let file = match open_tun(interface) {
        Ok(file) => file,
        Err(e) if matches!(e.raw_os_error(), Some(libc::EBUSY | libc::EINVAL)) => return Ok(()),
        Err(e) => return Err(e),
    };
    // SAFETY: `file` is a valid TUN fd attached to `interface`; passing
    // integer `0` clears `IFF_PERSIST` so dropping `file` removes the device.
    if unsafe { libc::ioctl(file.as_raw_fd(), TUNSETPERSIST, 0 as libc::c_ulong) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn validate_tun_name(interface: &str) -> io::Result<()> {
    if interface.is_empty() || interface.len() >= libc::IFNAMSIZ || interface.contains(['/', '\0'])
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid tun interface name {interface:?}"),
        ));
    }
    Ok(())
}

fn open_tun(interface: &str) -> io::Result<std::fs::File> {
    validate_tun_name(interface)?;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/net/tun")?;
    // SAFETY: `ifreq` is plain C data; zeroing initializes every union arm and
    // leaves `ifr_name` NUL-terminated for `len < IFNAMSIZ`.
    let mut req: libc::ifreq = unsafe { std::mem::zeroed() };
    for (dst, &src) in req.ifr_name.iter_mut().zip(interface.as_bytes()) {
        *dst = src as libc::c_char;
    }
    req.ifr_ifru.ifru_flags = (libc::IFF_TUN | libc::IFF_NO_PI) as libc::c_short;
    // SAFETY: `file` is `/dev/net/tun` and `req` is a valid `ifreq`.
    if unsafe { libc::ioctl(file.as_raw_fd(), TUNSETIFF, &mut req) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(file)
}

/// Installs the unsplit default routes in `scope.dns_table` and the port 53
/// policy rules pointing at it when sail has installed its table's rules.
fn install_dns(scope: &Scope, netlink: &mut Netlink, link: u32) -> io::Result<()> {
    let (owned, _) = scope.owned(&netlink.rules()?);
    let has_family = |family| {
        owned
            .iter()
            .any(|r| r.family == family && r.action == Action::Table(scope.table))
    };
    let want_routes = dns_routes(link, has_family(Family::V4), has_family(Family::V6));
    let have_routes = netlink.routes(scope.dns_table, link)?;
    let exists = |e: &io::Error| e.raw_os_error() == Some(libc::EEXIST);
    for route in missing(&want_routes, &have_routes) {
        if let Err(e) = netlink.add_route(&route, scope.dns_table) {
            if !exists(&e) {
                return Err(io::Error::new(e.kind(), format!("dns route {route}: {e}")));
            }
        }
    }
    let want_rules = scope.dns_rules(&owned);
    for rule in missing(&want_rules, &owned) {
        if let Err(e) = netlink.add_rule(&rule) {
            if !exists(&e) {
                return Err(io::Error::new(e.kind(), format!("dns rule {rule}: {e}")));
            }
        }
    }
    Ok(())
}

struct Worker {
    scope: Scope,
    tuning: Tuning,
    link: u32,
    netlink: Netlink,
    rules: Vec<Rule>,
    routes: Vec<Route>,
    dns_routes: Vec<Route>,
    mark_replies: bool,
    broken: bool,
    restores: Vec<Instant>,
    stopped: Arc<Mutex<bool>>,
}

impl Worker {
    /// Installs the DNS table and rules, subscribes before snapshotting so no
    /// deletion after the snapshot goes unheard, and records both tables.
    fn new(scope: Scope, tuning: Tuning, stopped: Arc<Mutex<bool>>) -> io::Result<(Worker, Watch)> {
        let link = link_index(&scope.interface)?;
        let mut netlink = Netlink::open()?;
        install_dns(&scope, &mut netlink, link)?;
        let watch = Watch::open()?;
        let current = netlink.rules()?;
        let (mut owned, foreign) = scope.owned(&current);
        for rule in &foreign {
            tracing::info!(rule = %rule, "tun routing rule not ours");
        }
        if owned.is_empty() {
            return Err(io::Error::other(format!(
                "no routing rules of {} at priorities {}-{}",
                scope.interface, scope.rule_start, scope.rule_end
            )));
        }
        // Keep the existing DNS and route guard on kernels without nftables.
        let mark_replies = match replies::start(&scope, &mut netlink, &current, &owned) {
            Ok(reply_rules) => {
                let enabled = !reply_rules.is_empty();
                owned.extend(reply_rules);
                enabled
            }
            Err(e) => {
                tracing::warn!(error = %e, "inbound reply routing unavailable");
                false
            }
        };
        let routes = netlink.routes(scope.table, link)?;
        let dns_routes = netlink.routes(scope.dns_table, link)?;
        let worker = Worker {
            scope,
            tuning,
            link,
            netlink,
            rules: owned,
            routes,
            dns_routes,
            mark_replies,
            broken: false,
            restores: Vec::new(),
            stopped,
        };
        Ok((worker, watch))
    }

    async fn run(
        mut self,
        watch: Watch,
        mut requests: mpsc::Receiver<Request>,
        status: watch::Sender<TunRoutingStatus>,
    ) {
        // SAFETY: the Watch owns its netlink socket and is moved into the
        // AsyncFd, so the fd stays open and unchanged until the AsyncFd drops.
        let watch = match unsafe { AsyncFd::register(watch) } {
            Ok(watch) => watch,
            Err(e) => {
                tracing::error!(error = %e, "tun routing unguarded");
                status.send_replace(TunRoutingStatus::Unguarded {
                    error: e.to_string(),
                });
                return;
            }
        };
        let mut periodic = tokio::time::interval(self.tuning.periodic);
        periodic.tick().await;
        // A check waiting for its deletions to settle: why, by whom, when.
        let mut pending: Option<(Request, tokio::time::Instant)> = None;
        loop {
            let deadline = pending.as_ref().map(|(_, at)| *at);
            let request = tokio::select! {
                ready = watch.readable() => {
                    let Ok(mut ready) = ready else { return };
                    match ready.get_inner().read() {
                        Ok(notes) => {
                            ready.clear_ready();
                            notes.iter().find_map(|n| self.relevant(n))
                        }
                        Err(e) if e.raw_os_error() == Some(libc::ENOBUFS) => Some(Request {
                            reason: "notifications lost".into(),
                            sender: None,
                            settle: true,
                        }),
                        Err(e) => {
                            tracing::warn!(error = %e, "tun routing watch");
                            tokio::time::sleep(Duration::from_secs(1)).await;
                            None
                        }
                    }
                }
                Some(request) = requests.recv() => Some(request),
                _ = sleep_until(deadline) => {
                    let (request, _) = pending.take().expect("a deadline is a pending check");
                    self.check(&request, &status);
                    None
                }
                _ = periodic.tick() => {
                    let request = Request { reason: "periodic".into(), sender: None, settle: false };
                    self.check(&request, &status);
                    None
                }
            };
            let Some(request) = request else { continue };
            if !request.settle {
                self.check(&request, &status);
                continue;
            }
            match &mut pending {
                None => {
                    let at = tokio::time::Instant::now() + self.tuning.settle;
                    pending = Some((request, at));
                }
                // Keep the first reason, but name who deleted when known.
                Some((first, _)) if first.sender.is_none() && request.sender.is_some() => {
                    *first = request;
                }
                Some(_) => {}
            }
        }
    }

    /// A deletion in the scope becomes a check, after the burst settles.
    fn relevant(&self, n: &Notification) -> Option<Request> {
        let (reason, sender) = match *n {
            Notification::RuleDeleted { priority, sender }
                if self.scope.in_range(priority) || priority == self.scope.rule_start - 1 =>
            {
                ("rule deleted", sender)
            }
            Notification::RouteDeleted { table, sender }
                if table == self.scope.table || table == self.scope.dns_table =>
            {
                ("route deleted", sender)
            }
            _ => return None,
        };
        Some(Request {
            reason: reason.into(),
            sender: Some(sender),
            settle: true,
        })
    }

    fn missing(&mut self) -> io::Result<(Vec<Rule>, Vec<Route>, Vec<Route>)> {
        let rules = self.netlink.rules()?;
        let routes = self.netlink.routes(self.scope.table, self.link)?;
        let dns_routes = self.netlink.routes(self.scope.dns_table, self.link)?;
        Ok((
            missing(&self.rules, &rules),
            missing(&self.routes, &routes),
            missing(&self.dns_routes, &dns_routes),
        ))
    }

    fn check(&mut self, request: &Request, status: &watch::Sender<TunRoutingStatus>) {
        let stopped = self.stopped.clone();
        let stopped = stopped.lock().unwrap_or_else(|e| e.into_inner());
        if *stopped {
            return;
        }
        // If the TUN device itself is gone or recreated with a new index (for
        // example, sail's own teardown is running after an internal failure
        // before the Engine receives `RuntimeState::Failed`), do not put
        // detached rules back or overwrite a runtime failure with `Broken`.
        if link_index(&self.scope.interface).ok() != Some(self.link) {
            return;
        }
        if self.mark_replies && self.tuning.restore {
            if let Err(e) = replies::ensure(&self.scope.interface) {
                tracing::warn!(error = %e, "checking inbound reply routing");
            }
        }
        let (rules, routes, dns_routes) = match self.missing() {
            Ok(found) => found,
            Err(e) => {
                tracing::warn!(reason = %request.reason, error = %e, "tun routing check");
                return;
            }
        };
        if rules.is_empty() && routes.is_empty() && dns_routes.is_empty() {
            if self.broken {
                self.broken = false;
                tracing::info!("tun routing ok again");
                status.send_replace(TunRoutingStatus::Restored {
                    missing: Vec::new(),
                });
            }
            return;
        }
        let missing_names = names_all(&rules, &routes, &dns_routes);
        if !self.tuning.restore {
            self.set_broken(missing_names, "restoring disabled".into(), status);
            return;
        }
        if !self.broken {
            status.send_replace(TunRoutingStatus::Restoring {
                missing: missing_names.clone(),
            });
        }
        let added = self.restore(&rules, &routes, &dns_routes);
        match self.missing() {
            Ok((still_rules, still_routes, still_dns_routes))
                if still_rules.is_empty()
                    && still_routes.is_empty()
                    && still_dns_routes.is_empty() =>
            {
                self.flapped();
                self.broken = false;
                status.send_replace(TunRoutingStatus::Restored {
                    missing: missing_names.clone(),
                });
                // The routing is settled. Naming the sender scans /proc;
                // neither stop() nor a runtime worker should wait for it.
                drop(stopped);
                let _diagnostic = log_restored(request.clone(), missing_names, sender_name);
            }
            Ok((still_rules, still_routes, still_dns_routes)) => {
                let error = added
                    .err()
                    .map_or("still missing after restoring".into(), |e| e.to_string());
                self.set_broken(
                    names_all(&still_rules, &still_routes, &still_dns_routes),
                    error,
                    status,
                );
            }
            Err(e) => self.set_broken(missing_names, e.to_string(), status),
        }
    }

    fn set_broken(
        &mut self,
        missing: Vec<String>,
        error: String,
        status: &watch::Sender<TunRoutingStatus>,
    ) {
        tracing::error!(missing = %missing.join(", "), error = %error, "tun routing broken");
        if !self.broken {
            self.broken = true;
            status.send_replace(TunRoutingStatus::Broken { missing, error });
        }
    }

    fn flapped(&mut self) {
        let now = Instant::now();
        let window = self.tuning.flap_window;
        self.restores.retain(|at| now.duration_since(*at) < window);
        self.restores.push(now);
        if self.restores.len() == self.tuning.flap_limit + 1 {
            tracing::error!(
                restores = self.restores.len(),
                window_s = window.as_secs(),
                "tun routing rules keep being deleted"
            );
        }
    }

    /// Routes first (the rules point at their tables), each into its own
    /// table so unsplit DNS routes never enter the split TUN table, then
    /// rules; EEXIST is not an error: the entry came back meanwhile. Goes on
    /// past a failure and returns the first.
    fn restore(
        &mut self,
        rules: &[Rule],
        routes: &[Route],
        dns_routes: &[Route],
    ) -> io::Result<()> {
        let mut first = None;
        let exists = |e: &io::Error| e.raw_os_error() == Some(libc::EEXIST);
        for route in route_restore_order(routes) {
            if let Err(e) = self.netlink.add_route(&route, self.scope.table) {
                if !exists(&e) {
                    first.get_or_insert(io::Error::new(e.kind(), format!("route {route}: {e}")));
                }
            }
        }
        for route in route_restore_order(dns_routes) {
            if let Err(e) = self.netlink.add_route(&route, self.scope.dns_table) {
                if !exists(&e) {
                    first
                        .get_or_insert(io::Error::new(e.kind(), format!("dns route {route}: {e}")));
                }
            }
        }
        for rule in restore_order(rules) {
            if let Err(e) = self.netlink.add_rule(&rule) {
                if !exists(&e) {
                    first.get_or_insert(io::Error::new(e.kind(), format!("rule {rule}: {e}")));
                }
            }
        }
        first.map_or(Ok(()), Err)
    }
}

/// Diagnostics may finish after stop; they never touch routing or its lock.
fn log_restored(
    request: Request,
    missing: Vec<String>,
    name: impl FnOnce(u32) -> String + Send + 'static,
) -> JoinHandle<()> {
    tokio::task::spawn_blocking(move || {
        let by = request.sender.map_or("unknown".into(), name);
        tracing::warn!(
            missing = %missing.join(", "),
            by = %by,
            reason = %request.reason,
            "tun routing rules restored"
        );
    })
}

async fn sleep_until(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

fn link_index(name: &str) -> io::Result<u32> {
    let c_name = CString::new(name).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    // SAFETY: a valid NUL-terminated string, read only for the call.
    match unsafe { libc::if_nametoindex(c_name.as_ptr()) } {
        0 => Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("find {name}: {}", io::Error::last_os_error()),
        )),
        index => Ok(index),
    }
}

/// Names the process behind a notification's netlink port id. The id is
/// not a pid: socket-activated daemons (systemd-networkd) use a socket PID 1
/// created. So the socket is found by port id in /proc/net/netlink and its
/// holders by inode; a holder other than PID 1 is preferred. Best effort:
/// "unknown" when nothing matches.
fn sender_name(port: u32) -> String {
    if port == 0 {
        return "kernel".into();
    }
    let Some(inode) = netlink_inode(port) else {
        return "unknown".into();
    };
    let target = format!("socket:[{inode}]");
    let mut holders: Vec<String> = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return "unknown".into();
    };
    for entry in entries.flatten() {
        let pid = entry.file_name().to_string_lossy().into_owned();
        if !pid.starts_with(|c: char| c.is_ascii_digit()) {
            continue;
        }
        let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
            continue;
        };
        let holds = fds.flatten().any(|fd| {
            std::fs::read_link(fd.path()).is_ok_and(|link| link.as_os_str() == target.as_str())
        });
        if holds {
            let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
            let name = format!("{} (pid {pid})", comm.trim());
            if pid == "1" {
                holders.push(name);
            } else {
                holders.insert(0, name);
            }
        }
    }
    holders
        .into_iter()
        .next()
        .unwrap_or_else(|| "unknown".into())
}

/// The inode of the NETLINK_ROUTE socket bound to `port`.
fn netlink_inode(port: u32) -> Option<String> {
    let table = std::fs::read_to_string("/proc/net/netlink").ok()?;
    let port = port.to_string();
    // sk Eth Pid Groups Rmem Wmem Dump Locks Drops Inode
    table.lines().find_map(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        (fields.len() >= 10 && fields[1] == "0" && fields[2] == port).then(|| fields[9].to_owned())
    })
}

#[cfg(test)]
mod stop_tests {
    use super::*;

    /// No netlink or privileges: a stalled /proc lookup cannot occupy the
    /// runtime's only worker or prevent the guard from stopping.
    #[tokio::test]
    async fn stop_does_not_wait_for_a_sender_lookup() {
        let stopped = Arc::new(Mutex::new(false));
        let guard = Guard {
            requests: None,
            stopped: stopped.clone(),
            task: None,
        };
        let (started, wait_started) = tokio::sync::oneshot::channel();
        let (release, wait_release) = std::sync::mpsc::channel();
        let lookup = log_restored(
            Request {
                reason: "test".into(),
                sender: Some(1),
                settle: false,
            },
            Vec::new(),
            move |_| {
                started.send(()).unwrap();
                wait_release
                    .recv_timeout(Duration::from_secs(5))
                    .expect("runtime worker blocked by lookup");
                "test sender".into()
            },
        );
        wait_started.await.unwrap();
        guard.stop();
        assert!(*stopped.lock().unwrap());
        release.send(()).unwrap();
        lookup.await.unwrap();
    }
}
