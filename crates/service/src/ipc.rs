//! Privileged IPC server. Windows rejects anonymous and guest access at the
//! pipe boundary; request authentication and session authorization are
//! enforced before an operation reaches the core manager.

use crate::core::CORE;
#[cfg(windows)]
use crate::protocol::IPC_PIPE_NAME;
use crate::protocol::{
    Command, ConnectPayload, CoreApiPayload, HandshakePayload, HandshakeResponse,
    InstallUpdatePayload, Request, Response, SessionRef, UpdateProfilePayload, VersionInfo,
};
use anyhow::Result;
use once_cell::sync::Lazy;
use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

static RECENT_REQUESTS: Lazy<Mutex<ReplayWindow>> =
    Lazy::new(|| Mutex::new(ReplayWindow::default()));
static AUTH_SESSIONS: Lazy<Mutex<HashMap<String, AuthSession>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));
const AUTH_SESSION_SECONDS: u64 = 120;

/// Set once the service is shutting down (SIGTERM / SIGINT, or the Windows
/// service Stop / Shutdown control). From then on nothing may start or feed
/// a core: see [`refused_while_stopping`].
static STOPPING: AtomicBool = AtomicBool::new(false);

/// Error of every call refused while the service shuts down. Retryable: the
/// client backs off and reconnects once a service answers again.
pub const SERVICE_STOPPING: &str = "SERVICE_STOPPING";

/// Enters the stopping state (idempotent). Called before the data plane is
/// stopped, so a client reconnecting right away (its core just went away)
/// cannot get a new core started by a service that is about to exit.
pub fn begin_stopping() {
    if !STOPPING.swap(true, Ordering::SeqCst) {
        log::info!("service stopping: refusing Connect / UpdateProfile / RenewLease / CoreApi");
    }
}

/// Commands refused while stopping: Connect (including a takeover),
/// UpdateProfile, the calls that keep a session alive, use its core or
/// watch it, and InstallUpdate.
/// Handshake, GetVersion, GetStatus and Disconnect still work.
fn refused_while_stopping(command: &Command) -> bool {
    matches!(
        command,
        Command::Connect
            | Command::UpdateProfile
            | Command::RenewLease
            | Command::CoreApi
            | Command::Watch
            | Command::InstallUpdate
    )
}

/// The subject O of the certificates that sign the Windows client: Artifact
/// Signing issues them for our validated organization (#489).
#[cfg(any(windows, test))]
const PUBLISHER_ORGANIZATION: &str = "PeakPass Labs LLC";

/// Artifact Signing puts one EKU under this arc in every certificate of an
/// identity validation, and only Microsoft issues them: the pin.
#[cfg(any(windows, test))]
const IDENTITY_EKU_ARC: &str = "1.3.6.1.4.1.311.97.";

/// The identity pins (`PPVPN_WINDOWS_PUBLISHER_EKU`, and `_NEXT_` for a new
/// validation): full EKU OIDs under [`IDENTITY_EKU_ARC`].
#[cfg(any(windows, test))]
fn decode_publisher_ekus(
    values: &[Option<&str>],
) -> std::result::Result<Vec<String>, &'static str> {
    values
        .iter()
        .flatten()
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .map(|value| {
            let arcs = value
                .strip_prefix(IDENTITY_EKU_ARC)
                .ok_or("CLIENT_PUBLISHER_PIN_INVALID")?;
            if arcs
                .split('.')
                .all(|arc| !arc.is_empty() && arc.bytes().all(|byte| byte.is_ascii_digit()))
            {
                Ok(value.to_string())
            } else {
                Err("CLIENT_PUBLISHER_PIN_INVALID")
            }
        })
        .collect()
}

/// The signer is ours: subject O is [`PUBLISHER_ORGANIZATION`] and one of
/// its EKUs is a pinned identity EKU. The certificate renews (Artifact
/// Signing issues a new one about daily); both stay the same for one
/// validation.
#[cfg(any(windows, test))]
fn check_publisher(
    organization: Option<&str>,
    ekus: &[String],
    pins: &[String],
) -> std::result::Result<(), &'static str> {
    if organization != Some(PUBLISHER_ORGANIZATION) {
        return Err("CLIENT_PUBLISHER_ORGANIZATION_MISMATCH");
    }
    if !ekus.iter().any(|eku| pins.contains(eku)) {
        return Err("CLIENT_PUBLISHER_IDENTITY_MISMATCH");
    }
    Ok(())
}

#[cfg(any(windows, test))]
fn parse_allow_unsigned_client(value: Option<&str>) -> bool {
    value.is_some_and(|value| matches!(value.trim(), "1" | "true" | "TRUE" | "yes" | "YES"))
}

#[cfg(windows)]
fn allow_unsigned_windows_client() -> bool {
    parse_allow_unsigned_client(option_env!("PPVPN_WINDOWS_ALLOW_UNSIGNED_CLIENT"))
}

/// Peer process and OS user identity established by the transport.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Caller {
    pid: u32,
    user: Option<String>,
    /// Linux only: `/proc/<pid>/exe` carried a `" (deleted)"` suffix after an
    /// in-place package upgrade. Such a process may only query, renew, watch or
    /// disconnect an active session it already owns, and must restart before
    /// starting a new connection.
    replaced_image: bool,
}

/// `(session_id, client_pid)` of the most recently connected session, used to
/// verify that a replaced-on-disk Linux client (`" (deleted)"`) only manages
/// the active session it established before the package upgrade.
static ACTIVE_OWNER_PID: Lazy<Mutex<Option<(String, u32)>>> = Lazy::new(|| Mutex::new(None));

pub const CLIENT_IMAGE_REPLACED: &str = "CLIENT_IMAGE_REPLACED";

/// Pure policy check for a client whose on-disk executable was replaced since
/// launch (`Caller::replaced_image == true`).
fn replaced_client_command_allowed(
    command: &Command,
    request_session_id: Option<&str>,
    caller_pid: u32,
    active_session: Option<(&str, u32)>,
) -> bool {
    let Some((active_id, active_pid)) = active_session else {
        return false;
    };
    if active_pid != caller_pid {
        return false;
    }
    match command {
        Command::Handshake => true,
        Command::GetVersion | Command::GetStatus => true,
        Command::RenewLease | Command::Disconnect | Command::Watch | Command::CoreApi => {
            request_session_id == Some(active_id)
        }
        Command::Connect | Command::UpdateProfile | Command::InstallUpdate => false,
    }
}

fn request_session_id(req: &Request) -> Option<String> {
    req.payload
        .get("session_id")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
}

fn check_replaced_client(req: &Request, caller: &Caller) -> bool {
    if !caller.replaced_image {
        return true;
    }
    let recorded = ACTIVE_OWNER_PID.lock().clone();
    let live_session_id = CORE.lock().status(caller.user.as_deref()).session_id;
    let active = match (recorded.as_ref(), live_session_id.as_deref()) {
        (Some((recorded_id, pid)), Some(live_id)) if recorded_id == live_id => {
            Some((recorded_id.as_str(), *pid))
        }
        _ => None,
    };
    let req_session = request_session_id(req);
    replaced_client_command_allowed(&req.command, req_session.as_deref(), caller.pid, active)
}

#[derive(Clone)]
struct AuthSession {
    key: [u8; 32],
    client_pid: u32,
    client_user: Option<String>,
    expires_at: u64,
}

#[derive(Default)]
struct ReplayWindow {
    request_timestamps: HashMap<String, u64>,
}

impl ReplayWindow {
    fn record_once(&mut self, request_id: &str, timestamp: u64, now: u64) -> bool {
        self.request_timestamps.retain(|_, seen_at| {
            now.saturating_sub(*seen_at) <= crate::protocol::MESSAGE_EXPIRY_SECONDS
        });
        if self.request_timestamps.contains_key(request_id) {
            return false;
        }
        self.request_timestamps
            .insert(request_id.to_string(), timestamp);
        true
    }
}

fn handle(req: Request, caller: &Caller) -> Result<Response> {
    let client_pid = caller.pid;
    let command = req.command.clone();
    // Connection changes are logged when they arrive and when answered;
    // the frequent calls only when slow (a stalled request shows either way).
    let changes = matches!(
        command,
        Command::Connect | Command::Disconnect | Command::UpdateProfile
    );
    if changes {
        log::info!("{command:?} from pid {client_pid}");
    }
    let started = std::time::Instant::now();
    let handled = handle_with(req, caller, STOPPING.load(Ordering::SeqCst));
    let took = started.elapsed();
    let outcome = match &handled {
        Ok(response) if response.success => "ok".to_string(),
        Ok(response) => response.error.clone().unwrap_or_else(|| "error".into()),
        Err(error) => format!("{error:#}"),
    };
    if took >= SLOW_REQUEST {
        log::warn!(
            "{command:?} from pid {client_pid} answered in {} ms ({outcome})",
            took.as_millis()
        );
    } else if changes {
        log::info!(
            "{command:?} from pid {client_pid} answered in {} ms ({outcome})",
            took.as_millis()
        );
    }
    handled
}

/// A request slower than this is logged whatever its kind.
const SLOW_REQUEST: std::time::Duration = std::time::Duration::from_secs(2);

/// Where a request stands after the envelope checks.
enum Admission {
    /// A fresh, never-seen handshake.
    Handshake,
    /// Authenticated and signed by `caller`'s session key.
    Authorized(AuthSession),
    /// Refused with this response.
    Refused(Response),
}

/// Freshness, replay, the PID- and user-bound auth session, the signature, and
/// the stopping state (see [`refused_while_stopping`]).
fn admit(req: &Request, caller: &Caller, stopping: bool) -> Result<Admission> {
    let refuse = |error: &str| {
        Admission::Refused(Response::unsigned(
            req.id.clone(),
            false,
            None,
            Some(error.to_string()),
        ))
    };
    if !req.is_fresh() {
        return Ok(refuse("request expired"));
    }
    if !RECENT_REQUESTS
        .lock()
        .record_once(&req.id, req.timestamp, crate::protocol::now_epoch())
    {
        return Ok(refuse("request replayed"));
    }

    if req.command == Command::Handshake {
        return Ok(Admission::Handshake);
    }

    let token = req.auth_token.as_deref().unwrap_or_default();
    let now = crate::protocol::now_epoch();
    let auth = {
        let mut sessions = AUTH_SESSIONS.lock();
        sessions.retain(|_, session| session.expires_at > now);
        sessions.get(token).cloned()
    };
    let Some(auth) = auth
        .filter(|session| session.client_pid == caller.pid && session.client_user == caller.user)
    else {
        return Ok(refuse("AUTH_SESSION_INVALID"));
    };
    if !req.verify_with(&auth.key).unwrap_or(false) {
        return Ok(Admission::Refused(signed_error(
            req.id.clone(),
            "signature verification failed",
            &auth.key,
        )?));
    }
    if stopping && refused_while_stopping(&req.command) {
        return Ok(Admission::Refused(signed_error(
            req.id.clone(),
            SERVICE_STOPPING,
            &auth.key,
        )?));
    }
    if !check_replaced_client(req, caller) {
        return Ok(Admission::Refused(signed_error(
            req.id.clone(),
            CLIENT_IMAGE_REPLACED,
            &auth.key,
        )?));
    }
    Ok(Admission::Authorized(auth))
}

/// [`handle`] with the stopping state given (tests).
fn handle_with(req: Request, caller: &Caller, stopping: bool) -> Result<Response> {
    let auth = match admit(&req, caller, stopping)? {
        Admission::Handshake => return handshake(req, caller),
        Admission::Refused(response) => return Ok(response),
        Admission::Authorized(auth) => auth,
    };
    let caller_user = caller.user.as_deref();

    match req.command {
        Command::Handshake => unreachable!(),
        Command::GetVersion => {
            let (update, last_update) = crate::update::status();
            let info = VersionInfo {
                service: "PPVPN Service".to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                build_id: crate::protocol::SERVICE_BUILD_ID.to_string(),
                build: crate::update::build_number(),
                update,
                last_update,
            };
            signed_ok(req.id, serde_json::to_value(info)?, &auth.key)
        }
        Command::GetStatus => {
            let status = CORE.lock().status(caller_user);
            signed_ok(req.id, serde_json::to_value(status)?, &auth.key)
        }
        Command::Connect => {
            let payload: ConnectPayload = match serde_json::from_value(req.payload) {
                Ok(p) => p,
                Err(e) => return signed_error(req.id, format!("bad payload: {e}"), &auth.key),
            };
            let connected_session = payload.session.session_id.clone();
            match crate::update::guard_connect(|| CORE.lock().connect(payload, caller_user)) {
                Ok(pid) => {
                    *ACTIVE_OWNER_PID.lock() = Some((connected_session, caller.pid));
                    signed_ok(req.id, serde_json::json!({ "pid": pid }), &auth.key)
                }
                Err(e) => signed_error(req.id, e.to_string(), &auth.key),
            }
        }
        Command::UpdateProfile => {
            let payload: UpdateProfilePayload = match serde_json::from_value(req.payload) {
                Ok(payload) => payload,
                Err(error) => {
                    return signed_error(req.id, format!("bad payload: {error}"), &auth.key)
                }
            };
            match crate::core::update_profile(&CORE, payload, caller_user) {
                Ok(status) => signed_ok(req.id, serde_json::to_value(status)?, &auth.key),
                Err(error) => signed_error(req.id, error.to_string(), &auth.key),
            }
        }
        Command::RenewLease => {
            let session: SessionRef = match serde_json::from_value(req.payload) {
                Ok(payload) => payload,
                Err(error) => {
                    return signed_error(req.id, format!("bad payload: {error}"), &auth.key)
                }
            };
            match CORE.lock().renew_lease(&session, caller_user) {
                Ok(status) => signed_ok(req.id, serde_json::to_value(status)?, &auth.key),
                Err(error) => signed_error(req.id, error.to_string(), &auth.key),
            }
        }
        Command::Disconnect => {
            let session: SessionRef = match serde_json::from_value(req.payload) {
                Ok(payload) => payload,
                Err(error) => {
                    return signed_error(req.id, format!("bad payload: {error}"), &auth.key)
                }
            };
            let disconnected_session = session.session_id.clone();
            match CORE.lock().disconnect(&session, caller_user) {
                Ok(()) => {
                    let mut owner = ACTIVE_OWNER_PID.lock();
                    if owner
                        .as_ref()
                        .is_some_and(|(id, _)| id == &disconnected_session)
                    {
                        *owner = None;
                    }
                    signed_ok(req.id, serde_json::json!({}), &auth.key)
                }
                Err(error) => signed_error(req.id, error.to_string(), &auth.key),
            }
        }
        Command::CoreApi => {
            let payload: CoreApiPayload = match serde_json::from_value(req.payload) {
                Ok(p) => p,
                Err(e) => return signed_error(req.id, format!("bad payload: {e}"), &auth.key),
            };
            // Not under the CORE lock: a slow call (a probe) must not hold
            // up Disconnect, lease renewals or status queries.
            match crate::core::call_api(
                &CORE,
                &payload.session,
                &payload.path,
                payload.body,
                caller_user,
            ) {
                Ok(data) => signed_ok(req.id, data, &auth.key),
                Err(e) => signed_error(req.id, e.to_string(), &auth.key),
            }
        }
        // Served by [`serve_watch`] and [`serve_install_update`]: they
        // need the connection.
        Command::Watch => signed_error(req.id, "WATCH_NEEDS_A_CONNECTION", &auth.key),
        Command::InstallUpdate => {
            signed_error(req.id, "INSTALL_UPDATE_NEEDS_A_CONNECTION", &auth.key)
        }
    }
}

/// Largest request frame accepted.
const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;

/// A client connection, as far as a watch needs it (see [`crate::watch`]).
pub(crate) trait Connection: std::io::Read + std::io::Write {
    /// Prepares the connection for a watch and returns what forces it
    /// closed even while a write to it is blocked.
    fn watch_closer(&self) -> Option<crate::watch::Closer> {
        None
    }

    /// The client process, with a wait on its exit opened now (see
    /// [`serve_install_update`]).
    fn update_client(&self) -> Option<crate::update::Client> {
        None
    }

    /// Whether the client still holds its end of the connection.
    fn connected(&self) -> bool {
        true
    }
}

#[cfg(unix)]
impl Connection for std::os::unix::net::UnixStream {
    fn watch_closer(&self) -> Option<crate::watch::Closer> {
        // A client that stopped reading cannot hold the writer forever.
        self.set_write_timeout(Some(WATCH_WRITE_TIMEOUT)).ok();
        let duplicate = self.try_clone().ok()?;
        Some(Box::new(move || {
            let _ = duplicate.shutdown(std::net::Shutdown::Both);
        }))
    }

    #[cfg(target_os = "macos")]
    fn update_client(&self) -> Option<crate::update::Client> {
        crate::update::client_of_socket(self)
    }

    /// Nothing pending, or a request's bytes: connected; end of stream or
    /// a hang-up: gone. The client never shuts down its writing half.
    fn connected(&self) -> bool {
        use std::os::fd::AsRawFd;
        let mut poll = libc::pollfd {
            fd: self.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one pollfd and one byte, both locals.
        unsafe {
            let ready = libc::poll(&mut poll, 1, 0);
            if ready <= 0 {
                return ready == 0;
            }
            if poll.revents & (libc::POLLHUP | libc::POLLERR) != 0 {
                return false;
            }
            let mut byte = 0u8;
            libc::recv(
                self.as_raw_fd(),
                (&mut byte as *mut u8).cast(),
                1,
                libc::MSG_PEEK | libc::MSG_DONTWAIT,
            ) != 0
        }
    }
}

#[cfg(windows)]
impl Connection for std::fs::File {
    fn watch_closer(&self) -> Option<crate::watch::Closer> {
        use std::os::windows::io::AsRawHandle;
        // A duplicate of the pipe handle: cancels a write blocked on a
        // client that stopped reading, then disconnects the instance.
        let duplicate = self.try_clone().ok()?;
        Some(Box::new(move || unsafe {
            let handle = duplicate.as_raw_handle() as winapi::shared::ntdef::HANDLE;
            winapi::um::ioapiset::CancelIoEx(handle, std::ptr::null_mut());
            winapi::um::namedpipeapi::DisconnectNamedPipe(handle);
        }))
    }

    fn update_client(&self) -> Option<crate::update::Client> {
        use std::os::windows::io::AsRawHandle;
        crate::update::client_of_pipe(self.as_raw_handle() as winapi::shared::ntdef::HANDLE)
    }

    /// A pipe whose client closed it cannot be peeked.
    fn connected(&self) -> bool {
        use std::os::windows::io::AsRawHandle;
        let mut available = 0u32;
        // SAFETY: no buffer; one DWORD out.
        unsafe {
            winapi::um::namedpipeapi::PeekNamedPipe(
                self.as_raw_handle() as winapi::shared::ntdef::HANDLE,
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                &mut available,
                std::ptr::null_mut(),
            ) != 0
        }
    }
}

/// Longest a single write to a watch connection may block (Unix).
#[cfg(unix)]
const WATCH_WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// One request per connection: `[u32 BE length][JSON]` in, the same out —
/// except `Watch`, which keeps the connection open (see [`serve_watch`]),
/// and `InstallUpdate`, which needs it (see [`serve_install_update`]).
/// Uses only `read_exact`, so it works however the client split its writes.
fn serve_connection<S: Connection>(
    stream: &mut S,
    caller: &Caller,
    permit: Option<tokio::sync::OwnedSemaphorePermit>,
) -> Result<()> {
    use anyhow::Context;
    let mut len_buf = [0u8; 4];
    stream
        .read_exact(&mut len_buf)
        .context("read request length")?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > MAX_FRAME_BYTES {
        anyhow::bail!("request too large: {len}");
    }
    let mut buf = vec![0u8; len];
    stream
        .read_exact(&mut buf)
        .with_context(|| format!("read request body ({len} bytes)"))?;
    let req: Request = serde_json::from_slice(&buf).context("parse request")?;
    if req.command == Command::Watch {
        return serve_watch(
            stream,
            req,
            caller,
            &CORE,
            STOPPING.load(Ordering::SeqCst),
            crate::watch::KEEPALIVE,
            permit,
        );
    }
    if req.command == Command::InstallUpdate {
        return serve_install_update(stream, req, caller, STOPPING.load(Ordering::SeqCst));
    }
    let resp = handle(req, caller)?;
    write_frame(stream, &resp)
}

fn write_frame<S: std::io::Write>(stream: &mut S, response: &Response) -> Result<()> {
    use anyhow::Context;
    let body = serde_json::to_vec(response)?;
    stream
        .write_all(&(body.len() as u32).to_be_bytes())
        .context("write response length")?;
    stream.write_all(&body).context("write response body")?;
    stream.flush().ok();
    Ok(())
}

/// `Watch`: after the same checks as every request, and the owner's session
/// check under `core`, answers `watching` and then writes events until the
/// session's core stops, the service stops, or the client goes away. Holds
/// neither `core` nor the hub while it waits or writes. Every frame is a
/// [`Response`] with the request's id, signed with the session key.
fn serve_watch<S: Connection>(
    stream: &mut S,
    req: Request,
    caller: &Caller,
    core: &Mutex<crate::core::CoreManager>,
    stopping: bool,
    keepalive: std::time::Duration,
    permit: Option<tokio::sync::OwnedSemaphorePermit>,
) -> Result<()> {
    use crate::watch::Event;
    use std::sync::mpsc::RecvTimeoutError;

    let client_pid = caller.pid;
    let auth = match admit(&req, caller, stopping)? {
        Admission::Authorized(auth) => auth,
        Admission::Refused(response) => return write_frame(stream, &response),
        Admission::Handshake => unreachable!("a Watch request"),
    };
    let session: SessionRef = match serde_json::from_value(req.payload.clone()) {
        Ok(session) => session,
        Err(error) => {
            let response = signed_error(req.id, format!("bad payload: {error}"), &auth.key)?;
            return write_frame(stream, &response);
        }
    };
    let closer = stream.watch_closer();
    let registration = core.lock().watch(&session, caller.user.as_deref(), closer);
    let registration = match registration {
        Ok(registration) => registration,
        Err(error) => {
            let response = signed_error(req.id, error.to_string(), &auth.key)?;
            return write_frame(stream, &response);
        }
    };
    // Registered watchers are bounded separately by `watch::HUB` (`MAX_WATCHERS`);
    // release the short-lived connection slot so active watches never starve RPCs.
    drop(permit);
    let watching = serde_json::json!({
        "event": "watching",
        "keepalive_ms": keepalive.as_millis() as u64,
    });
    write_frame(stream, &signed_ok(req.id.clone(), watching, &auth.key)?)?;
    // The session id stays out of the log: it is the session's secret,
    // which status hides from other users.
    log::debug!(
        "watch opened for generation {} by pid {client_pid}",
        session.generation
    );
    let mut seq = 0u64;
    loop {
        let (mut event, last) = match registration.events.recv_timeout(keepalive) {
            Ok(Event::Stopping) => (serde_json::json!({ "event": "stopping" }), true),
            Ok(Event::CoreStopped(reason)) => (
                serde_json::json!({ "event": "core_stopped", "reason": reason }),
                true,
            ),
            Err(RecvTimeoutError::Timeout) => (serde_json::json!({ "event": "keepalive" }), false),
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        };
        seq += 1;
        event["seq"] = seq.into();
        let frame = signed_ok(req.id.clone(), event, &auth.key)?;
        if let Err(error) = write_frame(stream, &frame) {
            // The client went away (or stopped reading): not an error.
            log::debug!("watch of pid {client_pid} ended: {error:#}");
            return Ok(());
        }
        if last {
            return Ok(());
        }
    }
}

/// `InstallUpdate` (docs/host-integration.md section 16): the checks, then
/// `{"accepted":true}` and the install once the client process exits. The
/// wait on that process is opened while the client still holds the
/// connection, so a reused pid is never taken for it; a client gone before
/// the answer gets nothing installed and nothing recorded.
fn serve_install_update<S: Connection>(
    stream: &mut S,
    req: Request,
    caller: &Caller,
    stopping: bool,
) -> Result<()> {
    let client_pid = caller.pid;
    let auth = match admit(&req, caller, stopping)? {
        Admission::Authorized(auth) => auth,
        Admission::Refused(response) => return write_frame(stream, &response),
        Admission::Handshake => unreachable!("an InstallUpdate request"),
    };
    let payload: InstallUpdatePayload = match serde_json::from_value(req.payload.clone()) {
        Ok(payload) => payload,
        Err(error) => {
            let response = signed_error(req.id, format!("bad payload: {error}"), &auth.key)?;
            return write_frame(stream, &response);
        }
    };
    log::info!(
        "InstallUpdate of {} ({}) from pid {client_pid}",
        payload.version,
        payload.build
    );
    let staged = match crate::update::check(payload, &core_running) {
        Ok(staged) => staged,
        Err(code) => return write_frame(stream, &signed_error(req.id, code, &auth.key)?),
    };
    let client = stream.update_client();
    if !stream.connected() {
        staged.discard("the client went away");
        return Ok(());
    }
    let Some(client) = client else {
        staged.discard("the client process cannot be waited on");
        let response = signed_error(req.id, crate::update::INSTALL_FAILED, &auth.key)?;
        return write_frame(stream, &response);
    };
    let accepted = signed_ok(req.id, serde_json::json!({ "accepted": true }), &auth.key)?;
    if let Err(error) = write_frame(stream, &accepted) {
        staged.discard(&format!("the answer did not reach the client: {error:#}"));
        return Ok(());
    }
    staged.start(client, core_running);
    Ok(())
}

/// Whether a core runs, for any session.
fn core_running() -> bool {
    CORE.lock().has_core()
}

fn handshake(req: Request, caller: &Caller) -> Result<Response> {
    if req.auth_token.is_some() || !req.signature.is_empty() {
        return Ok(Response::unsigned(
            req.id,
            false,
            None,
            Some("HANDSHAKE_ENVELOPE_INVALID".to_string()),
        ));
    }
    let payload: HandshakePayload = match serde_json::from_value(req.payload) {
        Ok(payload) => payload,
        Err(error) => {
            return Ok(Response::unsigned(
                req.id,
                false,
                None,
                Some(format!("bad handshake payload: {error}")),
            ))
        }
    };
    if payload.client_nonce.len() < 32 || payload.client_nonce.len() > 128 {
        return Ok(Response::unsigned(
            req.id,
            false,
            None,
            Some("HANDSHAKE_NONCE_INVALID".to_string()),
        ));
    }
    let token = uuid::Uuid::new_v4().to_string();
    let mut hasher = Sha256::new();
    hasher.update(uuid::Uuid::new_v4().as_bytes());
    hasher.update(uuid::Uuid::new_v4().as_bytes());
    hasher.update(payload.client_nonce.as_bytes());
    hasher.update(caller.pid.to_le_bytes());
    hasher.update(crate::protocol::now_epoch().to_le_bytes());
    let key: [u8; 32] = hasher.finalize().into();
    let expires_at = crate::protocol::now_epoch().saturating_add(AUTH_SESSION_SECONDS);
    AUTH_SESSIONS.lock().insert(
        token.clone(),
        AuthSession {
            key,
            client_pid: caller.pid,
            client_user: caller.user.clone(),
            expires_at,
        },
    );
    Ok(Response::unsigned(
        req.id,
        true,
        Some(serde_json::to_value(HandshakeResponse {
            auth_token: token,
            auth_key: hex::encode(key),
            expires_at,
        })?),
        None,
    ))
}

fn signed_ok(id: String, data: serde_json::Value, key: &[u8]) -> Result<Response> {
    Response::signed_with(id, true, Some(data), None, key)
}

fn signed_error(id: String, error: impl Into<String>, key: &[u8]) -> Result<Response> {
    Response::signed_with(id, false, None, Some(error.into()), key)
}

/// Client access mask granted to `Authenticated Users` on the Windows named
/// pipe: read/write framing bytes, read/write pipe attributes and extended
/// attributes, read security descriptor (`READ_CONTROL`, required by client
/// `GetSecurityInfo(..., OWNER_SECURITY_INFORMATION, ...)`), and
/// wait/synchronize. Excludes `FILE_CREATE_PIPE_INSTANCE` (`0x0004`, included
/// in `GENERIC_WRITE` and `FILE_GENERIC_WRITE`), `WRITE_DAC`, and `WRITE_OWNER`.
#[cfg(any(windows, test))]
const PIPE_CLIENT_ACCESS: u32 =
    0x0001 | 0x0002 | 0x0008 | 0x0010 | 0x0080 | 0x0100 | 0x0002_0000 | 0x0010_0000;

#[cfg(windows)]
const _: () = {
    use winapi::um::winnt::{
        FILE_CREATE_PIPE_INSTANCE, FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_READ_EA,
        FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, FILE_WRITE_EA, READ_CONTROL, SYNCHRONIZE,
        WRITE_DAC, WRITE_OWNER,
    };
    assert!(
        PIPE_CLIENT_ACCESS
            == (FILE_READ_DATA
                | FILE_WRITE_DATA
                | FILE_READ_EA
                | FILE_WRITE_EA
                | FILE_READ_ATTRIBUTES
                | FILE_WRITE_ATTRIBUTES
                | READ_CONTROL
                | SYNCHRONIZE)
    );
    assert!(PIPE_CLIENT_ACCESS & FILE_CREATE_PIPE_INSTANCE == 0);
    assert!(PIPE_CLIENT_ACCESS & WRITE_DAC == 0);
    assert!(PIPE_CLIENT_ACCESS & WRITE_OWNER == 0);
};

#[cfg(windows)]
struct PipeHandle(winapi::shared::ntdef::HANDLE);

// SAFETY: a Win32 kernel named-pipe handle is process-wide and safe to move
// across threads between async suspension points and blocking workers.
#[cfg(windows)]
unsafe impl Send for PipeHandle {}

#[cfg(windows)]
impl PipeHandle {
    fn into_raw(self) -> winapi::shared::ntdef::HANDLE {
        let raw = self.0;
        std::mem::forget(self);
        raw
    }
}

#[cfg(windows)]
impl Drop for PipeHandle {
    fn drop(&mut self) {
        use winapi::um::handleapi::{CloseHandle, INVALID_HANDLE_VALUE};
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

/// Creates one server instance of `pipe_name` with a protected least-privilege
/// DACL (`LocalSystem` and `Administrators`: `GENERIC_ALL`; `Authenticated Users`:
/// [`PIPE_CLIENT_ACCESS`]). When `first_instance` is `true`, passes
/// `FILE_FLAG_FIRST_PIPE_INSTANCE` so creation fails if another process has
/// pre-created or still holds an instance of the same pipe name.
#[cfg(windows)]
fn create_pipe_instance(
    pipe_name: &str,
    first_instance: bool,
) -> std::result::Result<PipeHandle, u32> {
    create_pipe_instance_with_client_access(pipe_name, first_instance, PIPE_CLIENT_ACCESS)
}

#[cfg(windows)]
fn create_pipe_instance_with_client_access(
    pipe_name: &str,
    first_instance: bool,
    client_access: u32,
) -> std::result::Result<PipeHandle, u32> {
    use std::ffi::OsStr;
    use std::mem;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;
    use winapi::um::accctrl::{
        EXPLICIT_ACCESS_W, SET_ACCESS, TRUSTEE_IS_SID, TRUSTEE_IS_WELL_KNOWN_GROUP, TRUSTEE_W,
    };
    use winapi::um::aclapi::SetEntriesInAclW;
    use winapi::um::errhandlingapi::GetLastError;
    use winapi::um::handleapi::INVALID_HANDLE_VALUE;
    use winapi::um::minwinbase::SECURITY_ATTRIBUTES;
    use winapi::um::namedpipeapi::CreateNamedPipeW;
    use winapi::um::securitybaseapi::{
        AllocateAndInitializeSid, FreeSid, InitializeSecurityDescriptor,
        SetSecurityDescriptorControl, SetSecurityDescriptorDacl,
    };
    use winapi::um::winbase::{
        LocalFree, FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX, PIPE_READMODE_BYTE,
        PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };
    use winapi::um::winnt::{
        DOMAIN_ALIAS_RID_ADMINS, GENERIC_ALL, PACL, PSID, SECURITY_AUTHENTICATED_USER_RID,
        SECURITY_BUILTIN_DOMAIN_RID, SECURITY_DESCRIPTOR, SECURITY_DESCRIPTOR_REVISION,
        SECURITY_LOCAL_SYSTEM_RID, SECURITY_NT_AUTHORITY, SE_DACL_PROTECTED,
        SID_IDENTIFIER_AUTHORITY,
    };

    struct FreeSidGuard(PSID);
    impl Drop for FreeSidGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    FreeSid(self.0);
                }
            }
        }
    }

    struct LocalFreeGuard(PACL);
    impl Drop for LocalFreeGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    LocalFree(self.0.cast());
                }
            }
        }
    }

    unsafe {
        let mut sd: SECURITY_DESCRIPTOR = mem::zeroed();
        if InitializeSecurityDescriptor(
            (&mut sd as *mut SECURITY_DESCRIPTOR).cast(),
            SECURITY_DESCRIPTOR_REVISION,
        ) == 0
        {
            return Err(GetLastError());
        }

        let mut nt_authority = SID_IDENTIFIER_AUTHORITY {
            Value: SECURITY_NT_AUTHORITY,
        };

        let mut system_sid: PSID = ptr::null_mut();
        if AllocateAndInitializeSid(
            &mut nt_authority,
            1,
            SECURITY_LOCAL_SYSTEM_RID,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            &mut system_sid,
        ) == 0
        {
            return Err(GetLastError());
        }
        let system_sid = FreeSidGuard(system_sid);

        let mut admins_sid: PSID = ptr::null_mut();
        if AllocateAndInitializeSid(
            &mut nt_authority,
            2,
            SECURITY_BUILTIN_DOMAIN_RID,
            DOMAIN_ALIAS_RID_ADMINS,
            0,
            0,
            0,
            0,
            0,
            0,
            &mut admins_sid,
        ) == 0
        {
            return Err(GetLastError());
        }
        let admins_sid = FreeSidGuard(admins_sid);

        let mut auth_users_sid: PSID = ptr::null_mut();
        if AllocateAndInitializeSid(
            &mut nt_authority,
            1,
            SECURITY_AUTHENTICATED_USER_RID,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            &mut auth_users_sid,
        ) == 0
        {
            return Err(GetLastError());
        }
        let auth_users_sid = FreeSidGuard(auth_users_sid);

        let entry = |sid: PSID, permissions: u32| EXPLICIT_ACCESS_W {
            grfAccessPermissions: permissions,
            grfAccessMode: SET_ACCESS,
            grfInheritance: 0,
            Trustee: TRUSTEE_W {
                pMultipleTrustee: ptr::null_mut(),
                MultipleTrusteeOperation: 0,
                TrusteeForm: TRUSTEE_IS_SID,
                TrusteeType: TRUSTEE_IS_WELL_KNOWN_GROUP,
                ptstrName: sid.cast(),
            },
        };
        let mut entries = [
            entry(system_sid.0, GENERIC_ALL),
            entry(admins_sid.0, GENERIC_ALL),
            entry(auth_users_sid.0, client_access),
        ];

        let mut acl: PACL = ptr::null_mut();
        let acl_status = SetEntriesInAclW(
            entries.len() as u32,
            entries.as_mut_ptr(),
            ptr::null_mut(),
            &mut acl,
        );
        let acl = LocalFreeGuard(acl);
        if acl_status != 0 {
            return Err(acl_status);
        }

        if SetSecurityDescriptorDacl((&mut sd as *mut SECURITY_DESCRIPTOR).cast(), 1, acl.0, 0) == 0
        {
            return Err(GetLastError());
        }
        if SetSecurityDescriptorControl(
            (&mut sd as *mut SECURITY_DESCRIPTOR).cast(),
            SE_DACL_PROTECTED,
            SE_DACL_PROTECTED,
        ) == 0
        {
            return Err(GetLastError());
        }

        let mut sa = SECURITY_ATTRIBUTES {
            nLength: mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: (&mut sd as *mut SECURITY_DESCRIPTOR).cast(),
            bInheritHandle: 0,
        };
        let wide: Vec<u16> = OsStr::new(pipe_name).encode_wide().chain(Some(0)).collect();
        let open_mode = PIPE_ACCESS_DUPLEX
            | if first_instance {
                FILE_FLAG_FIRST_PIPE_INSTANCE
            } else {
                0
            };
        let handle = CreateNamedPipeW(
            wide.as_ptr(),
            open_mode,
            // Byte mode: a frame's length and body may arrive in one
            // write or two, and reads may return partial data; the
            // framing below does not depend on message boundaries.
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            4096,
            4096,
            0,
            &mut sa,
        );
        if handle == INVALID_HANDLE_VALUE {
            return Err(GetLastError());
        }
        Ok(PipeHandle(handle))
    }
}

#[cfg(windows)]
async fn acquire_first_pipe_instance() -> PipeHandle {
    loop {
        match create_pipe_instance(IPC_PIPE_NAME, true) {
            Ok(pipe) => return pipe,
            Err(err) => {
                log::error!(
                    "CreateNamedPipeW (first instance) on {IPC_PIPE_NAME} failed (win32 error {err}); \
                     refusing to share an existing pipe instance, retrying in 200ms"
                );
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
        }
    }
}

#[cfg(windows)]
pub async fn run_ipc_server() -> Result<()> {
    use log::{error, info};
    use std::fs::File;
    use std::os::windows::io::FromRawHandle;
    use std::ptr;
    use tokio::task::spawn_blocking;
    use winapi::shared::winerror::ERROR_PIPE_CONNECTED;
    use winapi::um::errhandlingapi::GetLastError;
    use winapi::um::namedpipeapi::ConnectNamedPipe;

    // Claim the initial instance exclusively (`FILE_FLAG_FIRST_PIPE_INSTANCE`)
    // and always create the successor listener before releasing the current
    // handle so the kernel pipe object never drops to zero server instances.
    let mut listening = acquire_first_pipe_instance().await;
    info!("IPC server listening on {IPC_PIPE_NAME}");

    loop {
        let connect = unsafe { ConnectNamedPipe(listening.0, ptr::null_mut()) };
        let last_err = unsafe { GetLastError() };

        // Create the replacement listener while `listening` is still open.
        let next_listening = match create_pipe_instance(IPC_PIPE_NAME, false) {
            Ok(next) => Some(next),
            Err(err) => {
                error!("CreateNamedPipeW (next instance) failed: {err}");
                None
            }
        };

        let connected = listening;
        if connect == 0 && last_err != ERROR_PIPE_CONNECTED {
            error!("ConnectNamedPipe failed: {last_err}");
            drop(connected);
            listening = match next_listening {
                Some(next) => next,
                None => acquire_first_pipe_instance().await,
            };
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            continue;
        }

        let caller = match validate_windows_client(connected.0) {
            Ok(caller) => caller,
            Err(error) => {
                error!("reject named-pipe client: {error}");
                drop(connected);
                listening = match next_listening {
                    Some(next) => next,
                    None => acquire_first_pipe_instance().await,
                };
                continue;
            }
        };

        let mut pipe = unsafe { File::from_raw_handle(connected.into_raw() as _) };
        spawn_blocking(move || {
            if let Err(error) = serve_connection(&mut pipe, &caller, None) {
                error!(
                    "IPC request from pid {} failed (protocol): {error:#}",
                    caller.pid
                );
            }
        });

        listening = match next_listening {
            Some(next) => next,
            None => acquire_first_pipe_instance().await,
        };
    }
}

#[cfg(windows)]
fn validate_windows_client(pipe_handle: winapi::shared::ntdef::HANDLE) -> Result<Caller> {
    use anyhow::{anyhow, Context};
    use std::path::PathBuf;
    use winapi::um::handleapi::CloseHandle;
    use winapi::um::processthreadsapi::{OpenProcess, ProcessIdToSessionId};
    use winapi::um::winbase::{GetNamedPipeClientProcessId, QueryFullProcessImageNameW};
    use winapi::um::winnt::PROCESS_QUERY_LIMITED_INFORMATION;

    let mut process_id = 0u32;
    if unsafe { GetNamedPipeClientProcessId(pipe_handle, &mut process_id) } == 0 || process_id == 0
    {
        return Err(anyhow!("CLIENT_PID_UNAVAILABLE"));
    }
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process_id) };
    if process.is_null() {
        return Err(anyhow!("CLIENT_PROCESS_UNAVAILABLE"));
    }
    let mut session_id = 0u32;
    let session_ok = unsafe { ProcessIdToSessionId(process_id, &mut session_id) } != 0;
    let mut buffer = vec![0u16; 32_768];
    let mut length = buffer.len() as u32;
    let query_ok =
        unsafe { QueryFullProcessImageNameW(process, 0, buffer.as_mut_ptr(), &mut length) } != 0;
    let user = windows_process_user(process);
    unsafe { CloseHandle(process) };
    if !session_ok || !query_ok || length == 0 {
        return Err(anyhow!("CLIENT_IDENTITY_UNAVAILABLE"));
    }

    let image = PathBuf::from(String::from_utf16(&buffer[..length as usize])?);
    let image_name = image
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !matches!(image_name.as_str(), "ppvpn.exe" | "ppvpn-desktop.exe") {
        return Err(anyhow!("CLIENT_IMAGE_NOT_ALLOWED"));
    }
    let image_parent = image
        .parent()
        .ok_or_else(|| anyhow!("CLIENT_IMAGE_DIRECTORY_INVALID"))?
        .canonicalize()
        .context("resolve client image directory")?;
    let service_parent = std::env::current_exe()
        .context("resolve service image")?
        .parent()
        .ok_or_else(|| anyhow!("SERVICE_IMAGE_DIRECTORY_INVALID"))?
        .canonicalize()
        .context("resolve service image directory")?;
    if image_parent != service_parent {
        return Err(anyhow!("CLIENT_IMAGE_OUTSIDE_INSTALL_DIRECTORY"));
    }
    if allow_unsigned_windows_client() {
        // Temporary web-distribution mode: Program Files remains admin-write
        // protected, and the client must still have the exact executable name,
        // share the service install directory, connect locally, and complete
        // the PID-bound short-lived HMAC session handshake.
        static UNSIGNED_MODE_WARNING: std::sync::Once = std::sync::Once::new();
        UNSIGNED_MODE_WARNING.call_once(|| {
            log::warn!(
                "Windows Authenticode enforcement is disabled at build time; \
                 accepting the expected client only from the protected install directory"
            );
        });
    } else {
        verify_authenticode(&image)?;
    }
    log::debug!("accepted named-pipe client pid={process_id} session={session_id}");
    Ok(Caller {
        pid: process_id,
        user,
        replaced_image: false,
    })
}

/// User SID (`S-1-5-...`) of an open Windows client process handle.
#[cfg(windows)]
fn windows_process_user(process: winapi::shared::ntdef::HANDLE) -> Option<String> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::ptr;
    use winapi::shared::sddl::ConvertSidToStringSidW;
    use winapi::um::handleapi::CloseHandle;
    use winapi::um::processthreadsapi::OpenProcessToken;
    use winapi::um::securitybaseapi::GetTokenInformation;
    use winapi::um::winbase::LocalFree;
    use winapi::um::winnt::{TokenUser, HANDLE, TOKEN_QUERY, TOKEN_USER};

    // SAFETY: `process` is a valid process handle opened with
    // `PROCESS_QUERY_LIMITED_INFORMATION`; the token and string SID are freed
    // before returning.
    unsafe {
        let mut token: HANDLE = ptr::null_mut();
        if OpenProcessToken(process, TOKEN_QUERY, &mut token) == 0 || token.is_null() {
            return None;
        }
        let mut needed = 0u32;
        GetTokenInformation(token, TokenUser, ptr::null_mut(), 0, &mut needed);
        if needed == 0 {
            CloseHandle(token);
            return None;
        }
        let words = (needed as usize).div_ceil(std::mem::size_of::<usize>());
        let mut storage = vec![0usize; words];
        let ok = GetTokenInformation(
            token,
            TokenUser,
            storage.as_mut_ptr().cast(),
            needed,
            &mut needed,
        );
        CloseHandle(token);
        if ok == 0 {
            return None;
        }
        let token_user = &*(storage.as_ptr().cast::<TOKEN_USER>());
        let mut wide_sid: *mut u16 = ptr::null_mut();
        if ConvertSidToStringSidW(token_user.User.Sid, &mut wide_sid) == 0 || wide_sid.is_null() {
            return None;
        }
        let mut len = 0usize;
        while *wide_sid.add(len) != 0 {
            len += 1;
        }
        let sid = OsString::from_wide(std::slice::from_raw_parts(wide_sid, len))
            .to_string_lossy()
            .into_owned();
        LocalFree(wide_sid.cast());
        Some(sid)
    }
}

/// WinVerifyTrust and the publisher pin; also used on update packages
/// (crate::update).
#[cfg(windows)]
pub(crate) fn verify_authenticode(path: &std::path::Path) -> Result<()> {
    use anyhow::anyhow;
    use std::ffi::OsStr;
    use std::mem;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;
    use winapi::shared::guiddef::GUID;
    use winapi::um::wintrust::{
        WinVerifyTrust, WINTRUST_DATA, WINTRUST_FILE_INFO, WTD_CACHE_ONLY_URL_RETRIEVAL,
        WTD_CHOICE_FILE, WTD_REVOCATION_CHECK_NONE, WTD_REVOKE_NONE, WTD_STATEACTION_CLOSE,
        WTD_STATEACTION_VERIFY, WTD_UI_NONE,
    };

    let wide: Vec<u16> = OsStr::new(path.as_os_str())
        .encode_wide()
        .chain(Some(0))
        .collect();
    let mut file_info: WINTRUST_FILE_INFO = unsafe { mem::zeroed() };
    file_info.cbStruct = mem::size_of::<WINTRUST_FILE_INFO>() as u32;
    file_info.pcwszFilePath = wide.as_ptr();
    file_info.hFile = ptr::null_mut();
    file_info.pgKnownSubject = ptr::null();

    let mut data: WINTRUST_DATA = unsafe { mem::zeroed() };
    data.cbStruct = mem::size_of::<WINTRUST_DATA>() as u32;
    data.dwUIChoice = WTD_UI_NONE;
    // Runtime IPC must remain available offline. Installation/update performs
    // the online revocation gate; here we validate the embedded signature and
    // trusted chain without allowing a 15-second lease renewal to fetch URLs.
    data.fdwRevocationChecks = WTD_REVOKE_NONE;
    data.dwUnionChoice = WTD_CHOICE_FILE;
    unsafe {
        *data.u.pFile_mut() = &mut file_info;
    }
    data.dwStateAction = WTD_STATEACTION_VERIFY;
    data.dwProvFlags = WTD_REVOCATION_CHECK_NONE | WTD_CACHE_ONLY_URL_RETRIEVAL;

    // WINTRUST_ACTION_GENERIC_VERIFY_V2. Keep a local GUID so no mutable
    // process-global from the Windows headers is borrowed.
    let mut action = GUID {
        Data1: 0x00aac56b,
        Data2: 0xcd44,
        Data3: 0x11d0,
        Data4: [0x8c, 0xc2, 0x00, 0xc0, 0x4f, 0xc2, 0x95, 0xee],
    };
    let status = unsafe {
        WinVerifyTrust(
            ptr::null_mut(),
            &mut action,
            &mut data as *mut WINTRUST_DATA as *mut _,
        )
    };
    data.dwStateAction = WTD_STATEACTION_CLOSE;
    unsafe {
        WinVerifyTrust(
            ptr::null_mut(),
            &mut action,
            &mut data as *mut WINTRUST_DATA as *mut _,
        );
    }
    if status != 0 {
        return Err(anyhow!("CLIENT_AUTHENTICODE_INVALID:{status:#x}"));
    }
    verify_publisher_certificate(path)
}

#[cfg(windows)]
fn verify_publisher_certificate(path: &std::path::Path) -> Result<()> {
    use anyhow::anyhow;
    use std::ffi::OsStr;
    use std::mem;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;
    use winapi::ctypes::c_void;
    use winapi::um::wincrypt::{
        CertCloseStore, CertFindCertificateInStore, CertFreeCertificateContext, CryptMsgClose,
        CryptMsgGetParam, CryptQueryObject, CERT_FIND_SUBJECT_CERT, CERT_INFO,
        CERT_QUERY_CONTENT_FLAG_PKCS7_SIGNED_EMBED, CERT_QUERY_FORMAT_FLAG_BINARY,
        CERT_QUERY_OBJECT_FILE, CMSG_SIGNER_INFO, CMSG_SIGNER_INFO_PARAM, PKCS_7_ASN_ENCODING,
        X509_ASN_ENCODING,
    };

    let expected = decode_publisher_ekus(&[
        option_env!("PPVPN_WINDOWS_PUBLISHER_EKU"),
        option_env!("PPVPN_WINDOWS_NEXT_PUBLISHER_EKU"),
    ])
    .map_err(|code| anyhow!(code))?;
    if expected.is_empty() {
        if cfg!(debug_assertions) {
            log::warn!(
                "publisher pin is not configured; trusted-signature-only mode is for debug builds"
            );
            return Ok(());
        }
        return Err(anyhow!("CLIENT_PUBLISHER_PIN_NOT_CONFIGURED"));
    }

    let wide: Vec<u16> = OsStr::new(path.as_os_str())
        .encode_wide()
        .chain(Some(0))
        .collect();
    let mut store = ptr::null_mut();
    let mut message = ptr::null_mut();
    let queried = unsafe {
        CryptQueryObject(
            CERT_QUERY_OBJECT_FILE,
            wide.as_ptr().cast(),
            CERT_QUERY_CONTENT_FLAG_PKCS7_SIGNED_EMBED,
            CERT_QUERY_FORMAT_FLAG_BINARY,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut store,
            &mut message,
            ptr::null_mut(),
        )
    };
    if queried == 0 || store.is_null() || message.is_null() {
        if !message.is_null() {
            unsafe { CryptMsgClose(message) };
        }
        if !store.is_null() {
            unsafe { CertCloseStore(store, 0) };
        }
        return Err(anyhow!("CLIENT_PUBLISHER_CERTIFICATE_UNAVAILABLE"));
    }

    let result = (|| -> Result<()> {
        let mut signer_bytes = 0u32;
        if unsafe {
            CryptMsgGetParam(
                message,
                CMSG_SIGNER_INFO_PARAM,
                0,
                ptr::null_mut(),
                &mut signer_bytes,
            )
        } == 0
            || signer_bytes < mem::size_of::<CMSG_SIGNER_INFO>() as u32
        {
            return Err(anyhow!("CLIENT_PUBLISHER_SIGNER_INFO_UNAVAILABLE"));
        }

        // Use usize storage so the CMSG_SIGNER_INFO pointer is suitably
        // aligned while CryptoAPI fills the byte-sized output buffer.
        let words = (signer_bytes as usize).div_ceil(mem::size_of::<usize>());
        let mut signer_storage = vec![0usize; words];
        if unsafe {
            CryptMsgGetParam(
                message,
                CMSG_SIGNER_INFO_PARAM,
                0,
                signer_storage.as_mut_ptr().cast(),
                &mut signer_bytes,
            )
        } == 0
        {
            return Err(anyhow!("CLIENT_PUBLISHER_SIGNER_INFO_UNAVAILABLE"));
        }
        let signer = unsafe { &*(signer_storage.as_ptr().cast::<CMSG_SIGNER_INFO>()) };
        let mut certificate_info: CERT_INFO = unsafe { mem::zeroed() };
        certificate_info.Issuer = signer.Issuer;
        certificate_info.SerialNumber = signer.SerialNumber;
        let certificate = unsafe {
            CertFindCertificateInStore(
                store,
                X509_ASN_ENCODING | PKCS_7_ASN_ENCODING,
                0,
                CERT_FIND_SUBJECT_CERT,
                (&certificate_info as *const CERT_INFO).cast::<c_void>(),
                ptr::null(),
            )
        };
        if certificate.is_null() {
            return Err(anyhow!("CLIENT_PUBLISHER_CERTIFICATE_UNAVAILABLE"));
        }

        // Safety: certificate is a valid context until it is freed below.
        let organization = unsafe { certificate_organization(certificate) };
        let ekus = unsafe { certificate_ekus(certificate) };
        unsafe { CertFreeCertificateContext(certificate) };
        check_publisher(organization.as_deref(), &ekus?, &expected).map_err(|code| anyhow!(code))
    })();

    unsafe {
        CryptMsgClose(message);
        CertCloseStore(store, 0);
    }
    result
}

/// The certificate's subject O (the first one), if it has one.
///
/// # Safety
/// `certificate` is a valid certificate context.
#[cfg(windows)]
unsafe fn certificate_organization(
    certificate: winapi::um::wincrypt::PCCERT_CONTEXT,
) -> Option<String> {
    use winapi::um::wincrypt::{CertGetNameStringW, CERT_NAME_ATTR_TYPE};

    // szOID_ORGANIZATION_NAME, NUL-terminated for CryptoAPI.
    let oid = b"2.5.4.10\0";
    let para = oid.as_ptr() as *mut winapi::ctypes::c_void;
    // The length with the NUL; 1 (an empty string) when there is none.
    let length = CertGetNameStringW(
        certificate,
        CERT_NAME_ATTR_TYPE,
        0,
        para,
        std::ptr::null_mut(),
        0,
    );
    if length <= 1 {
        return None;
    }
    let mut name = vec![0u16; length as usize];
    let written = CertGetNameStringW(
        certificate,
        CERT_NAME_ATTR_TYPE,
        0,
        para,
        name.as_mut_ptr(),
        length,
    );
    if written <= 1 {
        return None;
    }
    String::from_utf16(&name[..written as usize - 1]).ok()
}

/// The OIDs in the certificate's own EKU extension.
///
/// # Safety
/// `certificate` is a valid certificate context.
#[cfg(windows)]
unsafe fn certificate_ekus(
    certificate: winapi::um::wincrypt::PCCERT_CONTEXT,
) -> Result<Vec<String>> {
    use anyhow::anyhow;
    use std::ffi::CStr;
    use std::mem;
    use winapi::um::wincrypt::{
        CertGetEnhancedKeyUsage, CERT_ENHKEY_USAGE, CERT_FIND_EXT_ONLY_ENHKEY_USAGE_FLAG,
    };

    let mut bytes = 0u32;
    if CertGetEnhancedKeyUsage(
        certificate,
        CERT_FIND_EXT_ONLY_ENHKEY_USAGE_FLAG,
        std::ptr::null_mut(),
        &mut bytes,
    ) == 0
        || bytes < mem::size_of::<CERT_ENHKEY_USAGE>() as u32
    {
        return Err(anyhow!("CLIENT_PUBLISHER_EKU_UNAVAILABLE"));
    }
    // usize storage, aligned for CERT_ENHKEY_USAGE and its pointers.
    let mut storage = vec![0usize; (bytes as usize).div_ceil(mem::size_of::<usize>())];
    let usage = storage.as_mut_ptr().cast::<CERT_ENHKEY_USAGE>();
    if CertGetEnhancedKeyUsage(
        certificate,
        CERT_FIND_EXT_ONLY_ENHKEY_USAGE_FLAG,
        usage,
        &mut bytes,
    ) == 0
    {
        return Err(anyhow!("CLIENT_PUBLISHER_EKU_UNAVAILABLE"));
    }
    let usage = &*usage;
    let mut ekus = Vec::with_capacity(usage.cUsageIdentifier as usize);
    for index in 0..usage.cUsageIdentifier as usize {
        let oid = *usage.rgpszUsageIdentifier.add(index);
        if !oid.is_null() {
            ekus.push(CStr::from_ptr(oid).to_string_lossy().into_owned());
        }
    }
    Ok(ekus)
}

/// Concurrent Unix IPC connections in validation or request handling. Watch
/// connections drop their admission permit once registered in `watch::HUB`
/// (capped separately by `MAX_WATCHERS`), keeping slots free for short RPCs.
#[cfg(unix)]
const MAX_INFLIGHT_CONNECTIONS: usize = 64;

/// Bounds how long an accepted Unix socket may stall reading its request frame
/// or writing its response, preventing idle peers from pinning worker threads.
#[cfg(unix)]
const REQUEST_IO_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

#[cfg(unix)]
fn spawn_unix_connection<P, V>(
    mut stream: std::os::unix::net::UnixStream,
    peer: P,
    inflight: &std::sync::Arc<tokio::sync::Semaphore>,
    validate: V,
) where
    P: Send + 'static,
    V: FnOnce(&P) -> Result<Caller> + Send + 'static,
{
    let Ok(permit) = inflight.clone().try_acquire_owned() else {
        log::warn!("reject unix-socket client: IPC_TOO_MANY_CONNECTIONS");
        return;
    };
    stream.set_read_timeout(Some(REQUEST_IO_TIMEOUT)).ok();
    stream.set_write_timeout(Some(REQUEST_IO_TIMEOUT)).ok();
    tokio::task::spawn_blocking(move || {
        let caller = match validate(&peer) {
            Ok(caller) => caller,
            Err(error) => {
                log::error!("reject unix-socket client: {error}");
                return;
            }
        };
        if let Err(error) = serve_connection(&mut stream, &caller, Some(permit)) {
            log::error!(
                "IPC request from pid {} failed (protocol): {error:#}",
                caller.pid
            );
        }
    });
}

#[cfg(unix)]
pub async fn run_ipc_server() -> Result<()> {
    use crate::protocol::IPC_SOCKET_PATH;
    use anyhow::Context;
    use log::{error, info};
    use std::os::unix::net::UnixListener;
    use std::sync::Arc;
    use tokio::sync::Semaphore;

    #[cfg(target_os = "macos")]
    prepare_macos_socket_directory()?;
    #[cfg(target_os = "linux")]
    prepare_linux_socket_directory()?;
    // Remove stale socket if previous service crashed without cleanup.
    let _ = std::fs::remove_file(IPC_SOCKET_PATH);

    let listener =
        UnixListener::bind(IPC_SOCKET_PATH).with_context(|| format!("bind {IPC_SOCKET_PATH}"))?;

    // The socket is connectable by local users, but every accepted connection
    // immediately captures the kernel peer credentials and validates the
    // calling executable on a bounded worker pool before serving any request.
    set_socket_permissions(IPC_SOCKET_PATH);

    info!("IPC server listening on {IPC_SOCKET_PATH}");
    let inflight = Arc::new(Semaphore::new(MAX_INFLIGHT_CONNECTIONS));

    for incoming in listener.incoming() {
        match incoming {
            Ok(stream) => {
                #[cfg(target_os = "macos")]
                {
                    let peer = match peer_macos_credentials(&stream) {
                        Ok(peer) => peer,
                        Err(error) => {
                            error!("reject unix-socket client: {error}");
                            continue;
                        }
                    };
                    spawn_unix_connection(stream, peer, &inflight, validate_macos_peer);
                }
                #[cfg(target_os = "linux")]
                {
                    let peer = match peer_linux_credentials(&stream) {
                        Ok(peer) => peer,
                        Err(error) => {
                            error!("reject unix-socket client: {error}");
                            continue;
                        }
                    };
                    spawn_unix_connection(stream, peer, &inflight, validate_linux_peer);
                }
                #[cfg(not(any(target_os = "macos", target_os = "linux")))]
                {
                    spawn_unix_connection(stream, (), &inflight, |()| {
                        Ok(Caller {
                            pid: 0,
                            user: None,
                            replaced_image: false,
                        })
                    });
                }
            }
            Err(e) => {
                error!("accept failed: {e}");
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn prepare_macos_socket_directory() -> Result<()> {
    use anyhow::{anyhow, Context};
    use std::path::Path;
    use std::process::Command;

    let directory = Path::new(crate::protocol::IPC_SOCKET_PATH)
        .parent()
        .ok_or_else(|| anyhow!("SERVICE_SOCKET_DIRECTORY_INVALID"))?;
    std::fs::create_dir_all(directory)
        .with_context(|| format!("create {}", directory.display()))?;
    let base = directory
        .parent()
        .ok_or_else(|| anyhow!("SERVICE_SOCKET_BASE_DIRECTORY_INVALID"))?;
    for path in [base, directory] {
        let path_text = path.display().to_string();
        for (command, mode) in [("chown", "root:wheel"), ("chmod", "755")] {
            let status = Command::new(command)
                .args([mode, path_text.as_str()])
                .status()
                .with_context(|| format!("run {command}"))?;
            if !status.success() {
                return Err(anyhow!("SERVICE_SOCKET_DIRECTORY_PERMISSIONS_FAILED"));
            }
        }
    }
    Ok(())
}

/// The socket peer's audit token (`LOCAL_PEERTOKEN`): its words 1 and 5
/// are the euid and the pid.
#[cfg(target_os = "macos")]
pub(crate) fn peer_audit_token(stream: &std::os::unix::net::UnixStream) -> Option<[u32; 8]> {
    use std::os::fd::AsRawFd;

    let mut token = [0u32; 8];
    let mut length = std::mem::size_of_val(&token) as libc::socklen_t;
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERTOKEN,
            token.as_mut_ptr().cast(),
            &mut length,
        )
    };
    let valid = result == 0
        && length as usize == std::mem::size_of_val(&token)
        && (token[5] as libc::pid_t) > 0;
    valid.then_some(token)
}

#[cfg(target_os = "macos")]
struct MacosPeer {
    pid: libc::pid_t,
    euid: u32,
    audit_token: [u32; 8],
}

#[cfg(target_os = "macos")]
fn peer_macos_credentials(stream: &std::os::unix::net::UnixStream) -> Result<MacosPeer> {
    use anyhow::anyhow;

    let audit_token = peer_audit_token(stream).ok_or_else(|| anyhow!("CLIENT_PID_UNAVAILABLE"))?;
    Ok(MacosPeer {
        pid: audit_token[5] as libc::pid_t,
        euid: audit_token[1],
        audit_token,
    })
}

#[cfg(target_os = "macos")]
fn validate_macos_peer(peer: &MacosPeer) -> Result<Caller> {
    use anyhow::anyhow;

    // The audit token names the peer process itself (pid, pid version, and
    // euid), so both signature verification and OS-user ownership bind to the
    // kernel-authenticated peer captured at accept time.
    let pid = peer.pid;
    let caller = Caller {
        pid: pid as u32,
        user: Some(peer.euid.to_string()),
        replaced_image: false,
    };
    let bytes: Vec<u8> = peer
        .audit_token
        .iter()
        .flat_map(|word| word.to_ne_bytes())
        .collect();
    let requirement = crate::macsign::client_requirement(crate::macsign::team_id())?;
    match crate::macsign::check_process(&bytes, &requirement) {
        Ok(()) => Ok(caller),
        // A debug service also takes an ad-hoc signed debug app, from the
        // fixed paths only (macos_client_path_allowed).
        Err(error) if cfg!(debug_assertions) => {
            let path = macos_process_path(pid)?;
            if !macos_client_path_allowed(std::path::Path::new(&path)) {
                return Err(anyhow!("{error}; CLIENT_IMAGE_NOT_ALLOWED:{path}"));
            }
            log::warn!("debug build: accepting {path} without the release signature ({error})");
            Ok(caller)
        }
        Err(error) => Err(match macos_process_path(pid) {
            Ok(path) => anyhow!("{error}:{path}"),
            Err(_) => error,
        }),
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn macos_process_path(pid: libc::pid_t) -> Result<String> {
    use anyhow::{anyhow, Context};
    use std::ffi::CStr;

    let mut buffer = vec![0i8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let written = unsafe {
        libc::proc_pidpath(
            pid,
            buffer.as_mut_ptr().cast(),
            libc::PROC_PIDPATHINFO_MAXSIZE as u32,
        )
    };
    if written <= 0 {
        return Err(anyhow!("CLIENT_PROCESS_PATH_UNAVAILABLE"));
    }
    Ok(unsafe { CStr::from_ptr(buffer.as_ptr()) }
        .to_str()
        .context("decode client process path")?
        .to_string())
}

#[cfg(any(target_os = "macos", test))]
fn macos_client_path_allowed(path: &std::path::Path) -> bool {
    matches!(
        path.to_string_lossy().as_ref(),
        "/Applications/PPVPN.app/Contents/MacOS/PPVPN"
            | "/Applications/PPVPN（开发版）.app/Contents/MacOS/PPVPN"
    )
}

#[cfg(target_os = "macos")]
fn set_socket_permissions(path: &str) {
    use std::process::Command;

    let _ = Command::new("chown").args(["root:wheel", path]).status();
    let _ = Command::new("chmod").args(["666", path]).status();
}

/// systemd creates /run/ppvpn (RuntimeDirectory=ppvpn, mode 0755); this only
/// covers a service started by hand.
#[cfg(target_os = "linux")]
fn prepare_linux_socket_directory() -> Result<()> {
    use anyhow::{anyhow, Context};
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    let directory = Path::new(crate::protocol::IPC_SOCKET_PATH)
        .parent()
        .ok_or_else(|| anyhow!("SERVICE_SOCKET_DIRECTORY_INVALID"))?;
    std::fs::create_dir_all(directory)
        .with_context(|| format!("create {}", directory.display()))?;
    std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o755))
        .with_context(|| format!("chmod {}", directory.display()))?;
    Ok(())
}

#[cfg(target_os = "linux")]
struct LinuxPeer {
    pid: libc::pid_t,
    uid: libc::uid_t,
}

#[cfg(target_os = "linux")]
fn peer_linux_credentials(stream: &std::os::unix::net::UnixStream) -> Result<LinuxPeer> {
    use anyhow::anyhow;
    use std::os::fd::AsRawFd;

    let mut credentials = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut credentials as *mut libc::ucred).cast(),
            &mut length,
        )
    };
    if result != 0 || length as usize != std::mem::size_of::<libc::ucred>() || credentials.pid <= 0
    {
        return Err(anyhow!("CLIENT_PID_UNAVAILABLE"));
    }
    Ok(LinuxPeer {
        pid: credentials.pid,
        uid: credentials.uid,
    })
}

#[cfg(target_os = "linux")]
fn linux_mnt_ns_id(path: &str) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.dev(), meta.ino()))
}

/// Rejects unprivileged mount-namespace bind-mount spoofing (`CLONE_NEWUSER |
/// CLONE_NEWNS`): the peer must share either the host PID 1 initial mount
/// namespace (when `ppvpn-service` runs in its own systemd sandbox mount
/// namespace) or `ppvpn-service`'s own privileged mount namespace (direct root
/// launch or `ip netns exec` end-to-end tests).
#[cfg(any(target_os = "linux", test))]
fn linux_mount_ns_allowed(
    peer: (u64, u64),
    pid1: Option<(u64, u64)>,
    service: Option<(u64, u64)>,
) -> bool {
    pid1.is_some_and(|id| id == peer) || service.is_some_and(|id| id == peer)
}

#[cfg(any(target_os = "linux", test))]
fn linux_inode_matches(exe: (u64, u64), installed: (u64, u64)) -> bool {
    exe == installed
}

/// Same policy as macOS: the peer PID must be running the installed PPVPN
/// executable in a trusted mount namespace, verified by `(dev, ino)` against
/// `/usr/lib/ppvpn/ppvpn`.
#[cfg(target_os = "linux")]
fn validate_linux_peer(peer: &LinuxPeer) -> Result<Caller> {
    use anyhow::anyhow;
    use std::os::unix::fs::MetadataExt;

    let pid = peer.pid;
    let peer_mnt = linux_mnt_ns_id(&format!("/proc/{pid}/ns/mnt"))
        .ok_or_else(|| anyhow!("CLIENT_MOUNT_NS_UNAVAILABLE"))?;
    let pid1_mnt = linux_mnt_ns_id("/proc/1/ns/mnt");
    let self_mnt = linux_mnt_ns_id("/proc/self/ns/mnt");
    if !linux_mount_ns_allowed(peer_mnt, pid1_mnt, self_mnt) {
        return Err(anyhow!("CLIENT_MOUNT_NS_MISMATCH"));
    }

    let exe = format!("/proc/{pid}/exe");
    let link = std::fs::read_link(&exe).map_err(|_| anyhow!("CLIENT_PROCESS_PATH_UNAVAILABLE"))?;
    // After a package upgrade the running app still executes the replaced
    // binary, which reads back as "<path> (deleted)": judge the path it was
    // started from, and restrict replaced binaries to their existing session.
    let (path, replaced_image) = linux_client_image_state(&link);
    if !linux_client_path_allowed(&path) {
        return Err(anyhow!("CLIENT_IMAGE_NOT_ALLOWED:{}", link.display()));
    }
    let exe_meta = std::fs::metadata(&exe)
        .map_err(|_| anyhow!("CLIENT_IMAGE_NOT_ALLOWED:{}", path.display()))?;
    if !replaced_image {
        let installed_meta = std::fs::metadata(&path)
            .map_err(|_| anyhow!("CLIENT_IMAGE_NOT_ALLOWED:{}", path.display()))?;
        if !linux_inode_matches(
            (exe_meta.dev(), exe_meta.ino()),
            (installed_meta.dev(), installed_meta.ino()),
        ) {
            return Err(anyhow!("CLIENT_IMAGE_INODE_MISMATCH:{}", path.display()));
        }
    }
    if !cfg!(debug_assertions) && (exe_meta.uid() != 0 || exe_meta.mode() & 0o022 != 0) {
        return Err(anyhow!("CLIENT_IMAGE_NOT_ROOT_OWNED:{}", path.display()));
    }
    Ok(Caller {
        pid: pid as u32,
        user: Some(peer.uid.to_string()),
        replaced_image,
    })
}

/// Returns `(original_path, was_deleted)` for `/proc/<pid>/exe`.
#[cfg(any(target_os = "linux", test))]
fn linux_client_image_state(link: &std::path::Path) -> (std::path::PathBuf, bool) {
    let text = link.to_string_lossy();
    match text.strip_suffix(" (deleted)") {
        Some(original) => (std::path::PathBuf::from(original), true),
        None => (link.to_path_buf(), false),
    }
}

/// The path a client was started from: `/proc/<pid>/exe` of a binary that was
/// replaced since (a package upgrade) reads back with a " (deleted)" suffix.
#[cfg(test)]
fn linux_client_image(link: &std::path::Path) -> std::path::PathBuf {
    linux_client_image_state(link).0
}

/// The deb/rpm install location.
#[cfg(any(target_os = "linux", test))]
fn linux_client_path_allowed(path: &std::path::Path) -> bool {
    path == std::path::Path::new("/usr/lib/ppvpn/ppvpn")
}

#[cfg(all(unix, not(target_os = "macos")))]
fn set_socket_permissions(path: &str) {
    use std::{fs, os::unix::fs::PermissionsExt};

    if let Ok(meta) = fs::metadata(path) {
        let mut perms = meta.permissions();
        perms.set_mode(0o666);
        let _ = fs::set_permissions(path, perms);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        check_publisher, decode_publisher_ekus, handle, handle_with, linux_client_image,
        linux_client_path_allowed, macos_client_path_allowed, parse_allow_unsigned_client, Caller,
        ReplayWindow, SERVICE_STOPPING,
    };
    use crate::protocol::{Command, HandshakeResponse, Request, VersionInfo};

    fn test_caller(pid: u32) -> Caller {
        Caller {
            pid,
            user: Some("501".to_string()),
            replaced_image: false,
        }
    }

    /// In-memory connection: hands the request out `chunk` bytes per read
    /// (like a byte-mode pipe or socket returning partial data) and records
    /// what the server writes.
    struct FakeStream {
        input: Vec<u8>,
        position: usize,
        chunk: usize,
        output: Vec<u8>,
    }

    impl std::io::Read for FakeStream {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let end = (self.position + self.chunk.min(buf.len())).min(self.input.len());
            let read = end - self.position;
            buf[..read].copy_from_slice(&self.input[self.position..end]);
            self.position = end;
            Ok(read)
        }
    }

    impl super::Connection for FakeStream {}

    impl std::io::Write for FakeStream {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.output.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn handshake_frame() -> Vec<u8> {
        let request = Request {
            id: uuid::Uuid::new_v4().to_string(),
            timestamp: crate::protocol::now_epoch(),
            command: Command::Handshake,
            payload: serde_json::json!({
                "client_nonce": uuid::Uuid::new_v4().simple().to_string(),
            }),
            auth_token: None,
            signature: String::new(),
        };
        let body = serde_json::to_vec(&request).unwrap();
        let mut frame = (body.len() as u32).to_be_bytes().to_vec();
        frame.extend_from_slice(&body);
        frame
    }

    #[test]
    fn framing_works_whatever_the_read_sizes() {
        // One combined write read back whole, byte by byte, or in odd chunks.
        for chunk in [usize::MAX, 1, 3, 4096] {
            let mut stream = FakeStream {
                input: handshake_frame(),
                position: 0,
                chunk,
                output: Vec::new(),
            };
            super::serve_connection(&mut stream, &test_caller(4242), None).unwrap();
            let length = u32::from_be_bytes(stream.output[..4].try_into().unwrap()) as usize;
            assert_eq!(stream.output.len(), 4 + length, "chunk {chunk}");
            let response: crate::protocol::Response =
                serde_json::from_slice(&stream.output[4..]).unwrap();
            assert!(response.success, "chunk {chunk}");
        }
    }

    #[test]
    fn truncated_frames_are_protocol_errors() {
        let frame = handshake_frame();
        for cut in [2, 4, frame.len() - 1] {
            let mut stream = FakeStream {
                input: frame[..cut].to_vec(),
                position: 0,
                chunk: usize::MAX,
                output: Vec::new(),
            };
            let error = super::serve_connection(&mut stream, &test_caller(4242), None).unwrap_err();
            assert!(
                format!("{error:#}").contains("read request"),
                "cut {cut}: {error:#}"
            );
            assert!(stream.output.is_empty());
        }
        let mut huge = FakeStream {
            input: (64 * 1024 * 1024u32).to_be_bytes().to_vec(),
            position: 0,
            chunk: usize::MAX,
            output: Vec::new(),
        };
        assert!(format!(
            "{:#}",
            super::serve_connection(&mut huge, &test_caller(1), None).unwrap_err()
        )
        .contains("too large"));
    }

    #[test]
    fn replay_window_rejects_duplicate_request_ids() {
        let mut window = ReplayWindow::default();
        assert!(window.record_once("request-1", 100, 100));
        assert!(!window.record_once("request-1", 100, 101));
    }

    #[test]
    fn replay_window_expires_old_request_ids() {
        let mut window = ReplayWindow::default();
        assert!(window.record_once("request-1", 100, 100));
        assert!(window.record_once("request-1", 200, 200));
    }

    #[test]
    fn publisher_eku_decoder_accepts_rotation_pair() {
        let pins = decode_publisher_ekus(&[
            Some(" 1.3.6.1.4.1.311.97.123456789.987654321 "),
            None,
            Some(""),
            Some("1.3.6.1.4.1.311.97.1.2.3"),
        ])
        .unwrap();
        assert_eq!(
            pins,
            [
                "1.3.6.1.4.1.311.97.123456789.987654321",
                "1.3.6.1.4.1.311.97.1.2.3"
            ]
        );
    }

    #[test]
    fn publisher_eku_decoder_rejects_other_oids() {
        for value in [
            // Code signing itself, every Authenticode certificate has it.
            "1.3.6.1.5.5.7.3.3",
            "1.3.6.1.4.1.311.97",
            "1.3.6.1.4.1.311.97.",
            "1.3.6.1.4.1.311.97.1..2",
            "1.3.6.1.4.1.311.97.1a",
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        ] {
            assert_eq!(
                decode_publisher_ekus(&[Some(value)]),
                Err("CLIENT_PUBLISHER_PIN_INVALID"),
                "{value}"
            );
        }
    }

    #[test]
    fn publisher_needs_our_organization_and_a_pinned_identity() {
        let pin = "1.3.6.1.4.1.311.97.1.2".to_string();
        let ekus = ["1.3.6.1.5.5.7.3.3".to_string(), pin.clone()];
        let pins = std::slice::from_ref(&pin);
        assert_eq!(
            check_publisher(Some("PeakPass Labs LLC"), &ekus, pins),
            Ok(())
        );
        for organization in [None, Some("PeakPass"), Some("peakpass labs llc")] {
            assert_eq!(
                check_publisher(organization, &ekus, pins),
                Err("CLIENT_PUBLISHER_ORGANIZATION_MISMATCH")
            );
        }
        // Another validation (a prefix of ours, too), or none at all.
        for ekus in [
            ["1.3.6.1.5.5.7.3.3".to_string()],
            ["1.3.6.1.4.1.311.97.1".to_string()],
            ["1.3.6.1.4.1.311.97.1.2.3".to_string()],
        ] {
            assert_eq!(
                check_publisher(Some("PeakPass Labs LLC"), &ekus, pins),
                Err("CLIENT_PUBLISHER_IDENTITY_MISMATCH")
            );
        }
    }

    #[test]
    fn unsigned_client_mode_requires_an_explicit_truthy_build_value() {
        assert!(!parse_allow_unsigned_client(None));
        assert!(!parse_allow_unsigned_client(Some("0")));
        assert!(!parse_allow_unsigned_client(Some("false")));
        assert!(parse_allow_unsigned_client(Some("1")));
        assert!(parse_allow_unsigned_client(Some("true")));
    }

    #[test]
    fn handshake_issues_pid_bound_short_lived_key() {
        let caller = test_caller(4242);
        let handshake_id = uuid::Uuid::new_v4().to_string();
        let handshake = Request {
            id: handshake_id.clone(),
            timestamp: crate::protocol::now_epoch(),
            command: Command::Handshake,
            payload: serde_json::json!({
                "client_nonce": uuid::Uuid::new_v4().simple().to_string(),
            }),
            auth_token: None,
            signature: String::new(),
        };
        let response = handle(handshake, &caller).unwrap();
        assert!(response.success);
        assert!(response.signature.is_empty());
        assert_eq!(response.id, handshake_id);
        let auth: HandshakeResponse = serde_json::from_value(response.data.unwrap()).unwrap();
        assert!(auth.expires_at > crate::protocol::now_epoch());
        let key = hex::decode(auth.auth_key).unwrap();
        assert_eq!(key.len(), 32);

        let authenticated = Request::signed(
            uuid::Uuid::new_v4().to_string(),
            Command::GetVersion,
            serde_json::json!({}),
            Some(auth.auth_token.clone()),
            &key,
        )
        .unwrap();
        let accepted = handle(authenticated, &caller).unwrap();
        assert!(accepted.success);
        assert!(accepted.verify_with(&key).unwrap());
        let version: VersionInfo = serde_json::from_value(accepted.data.clone().unwrap()).unwrap();
        assert_eq!(version.version, env!("CARGO_PKG_VERSION"));
        assert_eq!(version.build_id, crate::protocol::SERVICE_BUILD_ID);

        let wrong_process = Request::signed(
            uuid::Uuid::new_v4().to_string(),
            Command::GetVersion,
            serde_json::json!({}),
            Some(auth.auth_token.clone()),
            &key,
        )
        .unwrap();
        let rejected = handle(wrong_process, &test_caller(7777)).unwrap();
        assert!(!rejected.success);
        assert_eq!(rejected.error.as_deref(), Some("AUTH_SESSION_INVALID"));
        assert!(rejected.signature.is_empty());

        // Same PID recycled under a different OS user cannot reuse the session.
        let wrong_user = Request::signed(
            uuid::Uuid::new_v4().to_string(),
            Command::GetVersion,
            serde_json::json!({}),
            Some(auth.auth_token),
            &key,
        )
        .unwrap();
        let rejected = handle(
            wrong_user,
            &Caller {
                pid: 4242,
                user: Some("502".to_string()),
                replaced_image: false,
            },
        )
        .unwrap();
        assert!(!rejected.success);
        assert_eq!(rejected.error.as_deref(), Some("AUTH_SESSION_INVALID"));
    }

    /// Handshake for `caller`; returns (token, key).
    fn authenticate(caller: &Caller) -> (String, Vec<u8>) {
        let handshake = Request {
            id: uuid::Uuid::new_v4().to_string(),
            timestamp: crate::protocol::now_epoch(),
            command: Command::Handshake,
            payload: serde_json::json!({
                "client_nonce": uuid::Uuid::new_v4().simple().to_string(),
            }),
            auth_token: None,
            signature: String::new(),
        };
        let response = handle(handshake, caller).unwrap();
        let auth: HandshakeResponse = serde_json::from_value(response.data.unwrap()).unwrap();
        (auth.auth_token, hex::decode(auth.auth_key).unwrap())
    }

    #[test]
    fn a_stopping_service_refuses_connect_and_session_calls() {
        let caller = test_caller(5151);
        let (token, key) = authenticate(&caller);
        let session = serde_json::json!({"session_id": "s-stopping", "generation": 1});
        let connect = serde_json::json!({
            "session_id": "s-stopping", "generation": 1,
            "profile": {"revision": "r1", "schema_version": 1}, "take_over": true,
        });
        let core_api = serde_json::json!({
            "session_id": "s-stopping", "generation": 1, "path": "/v1/get-status", "body": {},
        });
        for (command, payload) in [
            (Command::Connect, connect.clone()),
            (Command::UpdateProfile, connect),
            (Command::RenewLease, session.clone()),
            (Command::CoreApi, core_api),
        ] {
            let request = Request::signed(
                uuid::Uuid::new_v4().to_string(),
                command.clone(),
                payload,
                Some(token.clone()),
                &key,
            )
            .unwrap();
            let response = handle_with(request, &caller, true).unwrap();
            assert!(!response.success, "{command:?}");
            assert_eq!(
                response.error.as_deref(),
                Some(SERVICE_STOPPING),
                "{command:?}"
            );
            assert!(response.verify_with(&key).unwrap(), "signed: {command:?}");
        }
        // Version, status and disconnect still answer.
        for (command, payload) in [
            (Command::GetVersion, serde_json::json!({})),
            (Command::GetStatus, serde_json::json!({})),
            (Command::Disconnect, session),
        ] {
            let request = Request::signed(
                uuid::Uuid::new_v4().to_string(),
                command.clone(),
                payload,
                Some(token.clone()),
                &key,
            )
            .unwrap();
            let response = handle_with(request, &caller, true).unwrap();
            assert_ne!(
                response.error.as_deref(),
                Some(SERVICE_STOPPING),
                "{command:?}"
            );
        }
    }

    // --- InstallUpdate ------------------------------------------------------

    /// One signed request through `serve_connection`, its answer read back.
    fn over_a_connection(
        pid: u32,
        command: Command,
        payload: serde_json::Value,
        stopping: bool,
    ) -> crate::protocol::Response {
        let caller = test_caller(pid);
        let (token, key) = authenticate(&caller);
        let request = Request::signed(
            uuid::Uuid::new_v4().to_string(),
            command,
            payload,
            Some(token),
            &key,
        )
        .unwrap();
        let mut stream = FakeStream {
            input: Vec::new(),
            position: 0,
            chunk: usize::MAX,
            output: Vec::new(),
        };
        if stopping {
            super::serve_install_update(&mut stream, request, &caller, true).unwrap();
        } else {
            let body = serde_json::to_vec(&request).unwrap();
            stream.input = (body.len() as u32).to_be_bytes().to_vec();
            stream.input.extend_from_slice(&body);
            super::serve_connection(&mut stream, &caller, None).unwrap();
        }
        let length = u32::from_be_bytes(stream.output[..4].try_into().unwrap()) as usize;
        assert_eq!(stream.output.len(), 4 + length);
        let response: crate::protocol::Response =
            serde_json::from_slice(&stream.output[4..]).unwrap();
        assert!(response.verify_with(&key).unwrap(), "signed");
        response
    }

    #[test]
    fn install_update_is_answered_with_its_error_codes() {
        let package = serde_json::json!({
            "path": "/nonexistent/PPVPN.pkg", "version": "0.7.5", "build": 1_000_000,
            "length": 10, "ed_signature": "", "relaunch": false,
        });
        let stopping = over_a_connection(6161, Command::InstallUpdate, package.clone(), true);
        assert_eq!(stopping.error.as_deref(), Some(SERVICE_STOPPING));

        let bad = over_a_connection(6162, Command::InstallUpdate, serde_json::json!({}), false);
        assert!(!bad.success);
        assert!(bad.error.unwrap().starts_with("bad payload"));

        // CI builds bake in no update key or build number.
        if crate::update::build_number() == 0 {
            let unsupported = over_a_connection(6163, Command::InstallUpdate, package, false);
            assert!(!unsupported.success);
            assert_eq!(
                unsupported.error.as_deref(),
                Some(crate::update::UNSUPPORTED)
            );
        }
    }

    #[test]
    fn get_version_reports_the_build_and_the_updates() {
        let response = over_a_connection(6164, Command::GetVersion, serde_json::json!({}), false);
        assert!(response.success);
        let data = response.data.unwrap();
        assert_eq!(data["build"], crate::update::build_number());
        for key in ["update", "last_update"] {
            assert!(data.get(key).is_some(), "{key} is always there");
        }
    }

    // --- watch connections --------------------------------------------------

    /// Reads one frame; `None` at EOF.
    #[cfg(unix)]
    fn read_frame(
        stream: &mut std::os::unix::net::UnixStream,
    ) -> Option<crate::protocol::Response> {
        use std::io::Read;
        let mut length = [0u8; 4];
        match stream.read(&mut length[..1]) {
            Ok(0) | Err(_) => return None,
            Ok(_) => {}
        }
        stream.read_exact(&mut length[1..]).unwrap();
        let mut body = vec![0u8; u32::from_be_bytes(length) as usize];
        stream.read_exact(&mut body).unwrap();
        Some(serde_json::from_slice(&body).unwrap())
    }

    /// A signed `Watch` for `session` and the key its answers are signed with.
    #[cfg(unix)]
    fn watch_request(caller: &Caller, session: &crate::protocol::SessionRef) -> (Request, Vec<u8>) {
        let (token, key) = authenticate(caller);
        let request = Request::signed(
            uuid::Uuid::new_v4().to_string(),
            Command::Watch,
            serde_json::to_value(session).unwrap(),
            Some(token),
            &key,
        )
        .unwrap();
        (request, key)
    }

    /// Serves `request` on one end of a socket pair in a thread; returns the
    /// client end, with the `watching` answer already read and checked.
    #[cfg(unix)]
    fn open_watch<'scope>(
        scope: &'scope std::thread::Scope<'scope, '_>,
        core: &'scope parking_lot::Mutex<crate::core::CoreManager>,
        caller: &'scope Caller,
        request: Request,
        key: &[u8],
        keepalive: std::time::Duration,
    ) -> std::os::unix::net::UnixStream {
        let (mut server, mut client) = std::os::unix::net::UnixStream::pair().unwrap();
        let id = request.id.clone();
        scope.spawn(move || {
            super::serve_watch(&mut server, request, caller, core, false, keepalive, None).unwrap();
        });
        client
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        let watching = read_frame(&mut client).expect("an answer");
        assert!(watching.success, "{:?}", watching.error);
        assert_eq!(watching.id, id);
        assert!(watching.verify_with(key).unwrap());
        let data = watching.data.unwrap();
        assert_eq!(data["event"], "watching");
        assert_eq!(data["keepalive_ms"], keepalive.as_millis() as u64);
        client
    }

    #[cfg(unix)]
    #[test]
    fn a_watcher_hears_stopping_then_eof_and_does_not_delay_the_stop() {
        use crate::core::tests::{connect_payload, fake_manager, new_session};
        use std::time::{Duration, Instant};

        let (manager, engines) = fake_manager(vec![]);
        let hub = manager.watchers();
        let core = parking_lot::Mutex::new(manager);
        let me = test_caller(std::process::id());
        let session = new_session(1);
        core.lock()
            .connect(connect_payload(&session), me.user.as_deref())
            .unwrap();
        let (request, key) = watch_request(&me, &session);

        std::thread::scope(|scope| {
            let mut client =
                open_watch(scope, &core, &me, request, &key, Duration::from_millis(40));
            // Idle: keepalives, numbered.
            for seq in 1..=2u64 {
                let frame = read_frame(&mut client).unwrap();
                assert!(frame.verify_with(&key).unwrap());
                let data = frame.data.unwrap();
                assert_eq!(
                    (data["event"].as_str(), data["seq"].as_u64()),
                    (Some("keepalive"), Some(seq))
                );
            }
            // A second watcher whose client never reads: its writer never
            // finishes on its own (what a blocked write looks like).
            let stuck = hub
                .register(session.clone(), Some(Box::new(|| {})))
                .unwrap();

            // SIGTERM path: stopping (Connect & co. refused), watchers told
            // and closed, then the core stopped.
            let started = Instant::now();
            crate::core::stop_sequence(&core, &hub, crate::watch::CLOSE_GRACE)
                .stop_because(crate::core::stop_reason::SERVICE_STOPPING)
                .unwrap();
            let took = started.elapsed();
            assert!(took < Duration::from_secs(2), "stop took {took:?}");
            assert!(
                engines.events().contains(&"1 shutdown".to_string()),
                "instance stopped"
            );

            let mut events = Vec::new();
            while let Some(frame) = read_frame(&mut client) {
                assert!(frame.verify_with(&key).unwrap());
                events.push(frame.data.unwrap()["event"].as_str().unwrap().to_string());
            }
            // Keepalives may precede it; `stopping` is last, then EOF.
            assert_eq!(
                events.last().map(String::as_str),
                Some("stopping"),
                "{events:?}"
            );
            assert!(
                !events.iter().any(|event| event == "core_stopped"),
                "{events:?}"
            );
            drop(stuck);
        });
        // A watch opened after the stop began is refused.
        assert_eq!(
            hub.register(session, None).err(),
            Some(super::SERVICE_STOPPING)
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_watcher_hears_core_stopped_when_its_instance_fails() {
        use crate::core::tests::{connect_payload, fake_manager, new_session};
        use std::time::{Duration, Instant};

        let (manager, engines) = fake_manager(vec![]);
        let core = parking_lot::Mutex::new(manager);
        let me = test_caller(std::process::id());
        let session = new_session(1);
        core.lock()
            .connect(connect_payload(&session), me.user.as_deref())
            .unwrap();
        let (request, key) = watch_request(&me, &session);
        let done = std::sync::atomic::AtomicBool::new(false);

        std::thread::scope(|scope| {
            let mut client = open_watch(scope, &core, &me, request, &key, Duration::from_secs(5));
            // The lease watchdog, at a test pace.
            let (core, done_ref) = (&core, &done);
            scope.spawn(move || {
                while !done_ref.load(std::sync::atomic::Ordering::SeqCst) {
                    core.lock().reap_exited();
                    std::thread::sleep(Duration::from_millis(10));
                }
            });
            // The instance fails.
            engines.fail_last();
            let started = Instant::now();
            let frame = read_frame(&mut client).unwrap();
            assert!(started.elapsed() < Duration::from_secs(1));
            done.store(true, std::sync::atomic::Ordering::SeqCst);
            assert!(frame.verify_with(&key).unwrap());
            let data = frame.data.unwrap();
            assert_eq!(data["event"], "core_stopped");
            assert_eq!(data["reason"], crate::core::stop_reason::EXITED);
            assert!(read_frame(&mut client).is_none(), "then EOF");
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_watch_needs_the_owners_live_session() {
        use crate::core::tests::{connect_payload, fake_manager, new_session};
        use std::time::Duration;

        let (manager, _engines) = fake_manager(vec![]);
        let core = parking_lot::Mutex::new(manager);
        let me = test_caller(std::process::id());
        let session = new_session(2);
        core.lock()
            .connect(connect_payload(&session), me.user.as_deref())
            .unwrap();
        let answer = |request: Request, stopping: bool| {
            let (mut server, mut client) = std::os::unix::net::UnixStream::pair().unwrap();
            super::serve_watch(
                &mut server,
                request,
                &me,
                &core,
                stopping,
                Duration::from_secs(5),
                None,
            )
            .unwrap();
            drop(server);
            let frame = read_frame(&mut client).unwrap();
            assert!(
                read_frame(&mut client).is_none(),
                "closed after the refusal"
            );
            frame
        };
        let stale = crate::protocol::SessionRef {
            generation: 1,
            ..session.clone()
        };
        let (request, key) = watch_request(&me, &stale);
        let refused = answer(request, false);
        assert_eq!(refused.error.as_deref(), Some("STALE_OR_FOREIGN_SESSION"));
        assert!(refused.verify_with(&key).unwrap());
        let (request, _) = watch_request(&me, &session);
        assert_eq!(
            answer(request, true).error.as_deref(),
            Some(SERVICE_STOPPING)
        );
        core.lock().stop().unwrap();
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn slow_client_validation_does_not_block_concurrent_requests_and_respects_limit() {
        use std::io::Write;
        use std::os::unix::net::UnixStream;
        use std::sync::{Arc, Condvar, Mutex as StdMutex};
        use std::time::{Duration, Instant};
        use tokio::sync::Semaphore;

        let inflight = Arc::new(Semaphore::new(2));
        let gate = Arc::new((StdMutex::new((false, false)), Condvar::new()));

        // Connection 1 blocks inside client validation.
        let (server1, mut client1) = UnixStream::pair().unwrap();
        let gate1 = gate.clone();
        super::spawn_unix_connection(server1, 9001u32, &inflight, move |pid| {
            let (lock, cvar) = &*gate1;
            let mut state = lock.lock().unwrap();
            state.0 = true;
            cvar.notify_all();
            while !state.1 {
                state = cvar.wait(state).unwrap();
            }
            Ok(test_caller(*pid))
        });
        {
            let (lock, cvar) = &*gate;
            let mut state = lock.lock().unwrap();
            while !state.0 {
                state = cvar.wait(state).unwrap();
            }
        }

        // Connection 2 validates and completes Handshake immediately while
        // Connection 1 is still parked in validation.
        let (server2, mut client2) = UnixStream::pair().unwrap();
        client2
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        super::spawn_unix_connection(server2, 9002u32, &inflight, |pid| Ok(test_caller(*pid)));
        let started = Instant::now();
        client2.write_all(&handshake_frame()).unwrap();
        let reply2 = read_frame(&mut client2).expect("fast connection answered");
        assert!(reply2.success);
        assert!(started.elapsed() < Duration::from_secs(1));

        // Fill the second slot too, then verify a third concurrent connection
        // is shed without blocking.
        let gate2 = Arc::new((StdMutex::new((false, false)), Condvar::new()));
        let (server_hold, mut client_hold) = UnixStream::pair().unwrap();
        let gate2_worker = gate2.clone();
        super::spawn_unix_connection(server_hold, 9003u32, &inflight, move |pid| {
            let (lock, cvar) = &*gate2_worker;
            let mut state = lock.lock().unwrap();
            state.0 = true;
            cvar.notify_all();
            while !state.1 {
                state = cvar.wait(state).unwrap();
            }
            Ok(test_caller(*pid))
        });
        {
            let (lock, cvar) = &*gate2;
            let mut state = lock.lock().unwrap();
            while !state.0 {
                state = cvar.wait(state).unwrap();
            }
        }

        let (server_excess, mut client_excess) = UnixStream::pair().unwrap();
        client_excess
            .set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        super::spawn_unix_connection(server_excess, 9004u32, &inflight, |pid| {
            Ok(test_caller(*pid))
        });
        assert!(
            read_frame(&mut client_excess).is_none(),
            "excess connection closed at once"
        );

        // Release both blocked validations; they answer cleanly and restore capacity.
        for (held_gate, client) in [(&gate, &mut client1), (&gate2, &mut client_hold)] {
            client
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            client.write_all(&handshake_frame()).unwrap();
            let (lock, cvar) = &**held_gate;
            lock.lock().unwrap().1 = true;
            cvar.notify_all();
            let reply = read_frame(client).expect("released connection answered");
            assert!(reply.success);
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while inflight.available_permits() < 2 {
            assert!(Instant::now() < deadline, "permits not returned");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn peer_linux_credentials_extracts_current_pid_and_uid() {
        let (server, _client) = std::os::unix::net::UnixStream::pair().unwrap();
        let peer = super::peer_linux_credentials(&server).unwrap();
        assert_eq!(peer.pid as u32, std::process::id());
        assert_eq!(peer.uid, unsafe { libc::geteuid() });
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn peer_macos_credentials_extracts_current_pid_and_euid() {
        let (server, _client) = std::os::unix::net::UnixStream::pair().unwrap();
        let peer = super::peer_macos_credentials(&server).unwrap();
        assert_eq!(peer.pid as u32, std::process::id());
        assert_eq!(peer.euid, unsafe { libc::geteuid() });
    }

    #[test]
    fn macos_client_path_requires_the_app_bundle() {
        use std::path::Path;

        assert!(macos_client_path_allowed(Path::new(
            "/Applications/PPVPN.app/Contents/MacOS/PPVPN"
        )));
        assert!(!macos_client_path_allowed(Path::new(
            "/tmp/PPVPN.app/Contents/MacOS/PPVPN"
        )));
    }

    #[test]
    fn linux_client_path_requires_the_package_install() {
        use std::path::Path;

        assert!(linux_client_path_allowed(Path::new("/usr/lib/ppvpn/ppvpn")));
        assert!(!linux_client_path_allowed(Path::new(
            "/usr/lib/ppvpn/ppvpn (deleted)"
        )));
        assert!(!linux_client_path_allowed(Path::new(
            "/work/user/ppvpn/apps/flutter/build/linux/x64/debug/bundle/ppvpn"
        )));
    }

    #[test]
    fn a_client_whose_binary_was_upgraded_is_judged_by_its_original_path() {
        use std::path::Path;

        let replaced = linux_client_image(Path::new("/usr/lib/ppvpn/ppvpn (deleted)"));
        assert_eq!(replaced, Path::new("/usr/lib/ppvpn/ppvpn"));
        assert!(linux_client_path_allowed(&replaced));
        assert_eq!(
            linux_client_image(Path::new("/usr/lib/ppvpn/ppvpn")),
            Path::new("/usr/lib/ppvpn/ppvpn")
        );
        // Only the kernel's suffix is removed: another binary stays another binary.
        assert!(!linux_client_path_allowed(&linux_client_image(Path::new(
            "/tmp/ppvpn (deleted)"
        ))));
    }

    #[test]
    fn linux_mount_ns_and_inode_checks_reject_spoofed_namespaces_and_inodes() {
        use super::{linux_client_image_state, linux_inode_matches, linux_mount_ns_allowed};
        use std::path::Path;

        let init_ns = (3, 4026531840);
        let systemd_sandbox_ns = (3, 4026532200);
        let unpriv_attacker_ns = (3, 4026532999);

        // Production systemd sandbox: service is in `systemd_sandbox_ns`, client in `init_ns`.
        assert!(linux_mount_ns_allowed(
            init_ns,
            Some(init_ns),
            Some(systemd_sandbox_ns)
        ));
        // `ip netns exec` test harness: service and client share the root test mount ns.
        assert!(linux_mount_ns_allowed(
            systemd_sandbox_ns,
            Some(init_ns),
            Some(systemd_sandbox_ns)
        ));
        // Unprivileged `CLONE_NEWUSER | CLONE_NEWNS` bind-mount spoof matches neither.
        assert!(!linux_mount_ns_allowed(
            unpriv_attacker_ns,
            Some(init_ns),
            Some(systemd_sandbox_ns)
        ));
        assert!(!linux_mount_ns_allowed(init_ns, None, None));

        assert!(linux_inode_matches((2049, 12345), (2049, 12345)));
        assert!(!linux_inode_matches((2049, 99999), (2049, 12345)));
        assert!(!linux_inode_matches((2050, 12345), (2049, 12345)));

        let (p1, deleted1) = linux_client_image_state(Path::new("/usr/lib/ppvpn/ppvpn"));
        assert_eq!(
            (p1.as_path(), deleted1),
            (Path::new("/usr/lib/ppvpn/ppvpn"), false)
        );
        let (p2, deleted2) = linux_client_image_state(Path::new("/usr/lib/ppvpn/ppvpn (deleted)"));
        assert_eq!(
            (p2.as_path(), deleted2),
            (Path::new("/usr/lib/ppvpn/ppvpn"), true)
        );
    }

    #[test]
    fn replaced_linux_client_may_only_manage_its_existing_active_session() {
        use super::{replaced_client_command_allowed, CLIENT_IMAGE_REPLACED};

        let active = Some(("s-active", 7001u32));
        // Existing session owner PID may handshake, inspect status/version, renew, watch, and disconnect.
        for allowed_cmd in [
            Command::Handshake,
            Command::GetVersion,
            Command::GetStatus,
            Command::RenewLease,
            Command::Disconnect,
            Command::Watch,
            Command::CoreApi,
        ] {
            assert!(
                replaced_client_command_allowed(&allowed_cmd, Some("s-active"), 7001, active),
                "{allowed_cmd:?}"
            );
        }
        // Cannot start a new connection, update profile, install updates, or touch another session.
        for denied_cmd in [
            Command::Connect,
            Command::UpdateProfile,
            Command::InstallUpdate,
        ] {
            assert!(!replaced_client_command_allowed(
                &denied_cmd,
                Some("s-active"),
                7001,
                active
            ));
        }
        assert!(!replaced_client_command_allowed(
            &Command::Disconnect,
            Some("s-other"),
            7001,
            active
        ));
        // A deleted binary PID without an active session (or another PID) is refused.
        assert!(!replaced_client_command_allowed(
            &Command::GetStatus,
            None,
            7002,
            active
        ));
        assert!(!replaced_client_command_allowed(
            &Command::GetStatus,
            None,
            7001,
            None
        ));

        // End-to-end admission check: handshake succeeds so the client receives a signed
        // `CLIENT_IMAGE_REPLACED` error when attempting a new `Connect` without an active session.
        let replaced_caller = Caller {
            pid: 7788,
            user: Some("1000".to_string()),
            replaced_image: true,
        };
        let (token, key) = authenticate(&replaced_caller);
        let req = Request::signed(
            uuid::Uuid::new_v4().to_string(),
            Command::GetVersion,
            serde_json::json!({}),
            Some(token),
            &key,
        )
        .unwrap();
        let resp = handle_with(req, &replaced_caller, false).unwrap();
        assert!(!resp.success);
        assert_eq!(resp.error.as_deref(), Some(CLIENT_IMAGE_REPLACED));
        assert!(resp.verify_with(&key).unwrap());
    }

    #[test]
    fn pipe_client_access_grants_io_without_instance_or_acl_rights() {
        const FILE_READ_DATA: u32 = 0x0001;
        const FILE_WRITE_DATA: u32 = 0x0002;
        const FILE_CREATE_PIPE_INSTANCE: u32 = 0x0004;
        const FILE_READ_EA: u32 = 0x0008;
        const FILE_WRITE_EA: u32 = 0x0010;
        const FILE_READ_ATTRIBUTES: u32 = 0x0080;
        const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;
        const READ_CONTROL: u32 = 0x0002_0000;
        const WRITE_DAC: u32 = 0x0004_0000;
        const WRITE_OWNER: u32 = 0x0008_0000;
        const SYNCHRONIZE: u32 = 0x0010_0000;

        assert_eq!(
            super::PIPE_CLIENT_ACCESS,
            FILE_READ_DATA
                | FILE_WRITE_DATA
                | FILE_READ_EA
                | FILE_WRITE_EA
                | FILE_READ_ATTRIBUTES
                | FILE_WRITE_ATTRIBUTES
                | READ_CONTROL
                | SYNCHRONIZE
        );
        assert_eq!(super::PIPE_CLIENT_ACCESS & FILE_CREATE_PIPE_INSTANCE, 0);
        assert_eq!(super::PIPE_CLIENT_ACCESS & WRITE_DAC, 0);
        assert_eq!(super::PIPE_CLIENT_ACCESS & WRITE_OWNER, 0);
    }

    #[cfg(windows)]
    #[test]
    fn windows_service_pipe_enforces_first_instance_and_least_privilege_dacl() {
        use std::ptr;
        use winapi::shared::winerror::{ERROR_ACCESS_DENIED, ERROR_SUCCESS};
        use winapi::um::accctrl::{SE_KERNEL_OBJECT, TRUSTEE_IS_SID};
        use winapi::um::aclapi::{GetExplicitEntriesFromAclW, GetSecurityInfo};
        use winapi::um::securitybaseapi::IsWellKnownSid;
        use winapi::um::winbase::LocalFree;
        use winapi::um::winnt::{
            WinAuthenticatedUserSid, WinBuiltinAdministratorsSid, WinLocalSystemSid,
            DACL_SECURITY_INFORMATION, FILE_CREATE_PIPE_INSTANCE, PACL, PSECURITY_DESCRIPTOR,
            WRITE_DAC, WRITE_OWNER,
        };

        let pipe_name = format!(r"\\.\pipe\ppvpn-svc-dacl-test-{}", uuid::Uuid::new_v4());
        let first = super::create_pipe_instance(&pipe_name, true).expect("first pipe instance");

        // A second `first_instance = true` call must fail with ERROR_ACCESS_DENIED while `first` lives.
        assert_eq!(
            super::create_pipe_instance(&pipe_name, true).err(),
            Some(ERROR_ACCESS_DENIED)
        );
        // Relay creation (`first_instance = false`) succeeds while `first` keeps the pipe alive.
        let second = super::create_pipe_instance(&pipe_name, false).expect("relay pipe instance");

        // Inspect the kernel pipe DACL and verify all three explicit ACEs.
        let mut dacl: PACL = ptr::null_mut();
        let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
        let status = unsafe {
            GetSecurityInfo(
                first.0,
                SE_KERNEL_OBJECT,
                DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut dacl,
                ptr::null_mut(),
                &mut sd,
            )
        };
        assert_eq!(status, ERROR_SUCCESS);
        let mut count = 0u32;
        let mut entries_ptr = ptr::null_mut();
        let entries_status =
            unsafe { GetExplicitEntriesFromAclW(dacl, &mut count, &mut entries_ptr) };
        assert_eq!(entries_status, ERROR_SUCCESS);
        assert_eq!(count, 3);

        let entries = unsafe { std::slice::from_raw_parts(entries_ptr, count as usize) };
        let mut saw_system = false;
        let mut saw_admins = false;
        let mut saw_auth_users = false;
        for entry in entries {
            assert_eq!(entry.Trustee.TrusteeForm, TRUSTEE_IS_SID);
            let sid = entry.Trustee.ptstrName.cast();
            unsafe {
                if IsWellKnownSid(sid, WinLocalSystemSid) != 0 {
                    saw_system = true;
                } else if IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0 {
                    saw_admins = true;
                } else if IsWellKnownSid(sid, WinAuthenticatedUserSid) != 0 {
                    saw_auth_users = true;
                    assert_eq!(entry.grfAccessPermissions, super::PIPE_CLIENT_ACCESS);
                    assert_eq!(entry.grfAccessPermissions & FILE_CREATE_PIPE_INSTANCE, 0);
                    assert_eq!(entry.grfAccessPermissions & WRITE_DAC, 0);
                    assert_eq!(entry.grfAccessPermissions & WRITE_OWNER, 0);
                }
            }
        }
        unsafe {
            LocalFree(entries_ptr.cast());
            LocalFree(sd);
        }
        drop(second);
        drop(first);
        assert!(saw_system && saw_admins && saw_auth_users);
    }

    #[cfg(windows)]
    #[test]
    fn windows_uac_restricted_non_admin_token_allows_client_io_and_denies_instance_creation() {
        use std::ffi::OsStr;
        use std::fs::File;
        use std::io::{Read, Write};
        use std::os::windows::ffi::OsStrExt;
        use std::os::windows::io::{AsRawHandle, FromRawHandle};
        use std::ptr;
        use winapi::shared::winerror::{ERROR_ACCESS_DENIED, ERROR_PIPE_CONNECTED, ERROR_SUCCESS};
        use winapi::um::accctrl::SE_KERNEL_OBJECT;
        use winapi::um::aclapi::GetSecurityInfo;
        use winapi::um::errhandlingapi::GetLastError;
        use winapi::um::fileapi::{CreateFileW, OPEN_EXISTING};
        use winapi::um::handleapi::INVALID_HANDLE_VALUE;
        use winapi::um::namedpipeapi::{ConnectNamedPipe, CreateNamedPipeW};
        use winapi::um::processthreadsapi::{GetCurrentProcess, OpenProcessToken};
        use winapi::um::securitybaseapi::{
            AllocateAndInitializeSid, CheckTokenMembership, CreateRestrictedToken, FreeSid,
            ImpersonateLoggedOnUser, RevertToSelf,
        };
        use winapi::um::winbase::{
            LocalFree, PIPE_ACCESS_DUPLEX, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, SECURITY_IDENTIFICATION,
            SECURITY_SQOS_PRESENT,
        };
        use winapi::um::winnt::{
            DISABLE_MAX_PRIVILEGE, DOMAIN_ALIAS_RID_ADMINS, FILE_READ_ATTRIBUTES, FILE_READ_DATA,
            FILE_WRITE_DATA, GENERIC_READ, GENERIC_WRITE, HANDLE, OWNER_SECURITY_INFORMATION,
            PSECURITY_DESCRIPTOR, PSID, READ_CONTROL, SECURITY_BUILTIN_DOMAIN_RID,
            SECURITY_LOCAL_SYSTEM_RID, SECURITY_NT_AUTHORITY, SID_AND_ATTRIBUTES,
            SID_IDENTIFIER_AUTHORITY, SYNCHRONIZE, TOKEN_DUPLICATE, TOKEN_QUERY, WRITE_OWNER,
        };

        struct FreeSidGuard(PSID);
        impl Drop for FreeSidGuard {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    unsafe {
                        FreeSid(self.0);
                    }
                }
            }
        }

        struct RevertGuard;
        impl Drop for RevertGuard {
            fn drop(&mut self) {
                unsafe {
                    RevertToSelf();
                }
            }
        }

        // Legacy 0.7.8 client mask (lacked `READ_CONTROL`, `FILE_WRITE_ATTRIBUTES`,
        // `FILE_READ_EA`, and `FILE_WRITE_EA`).
        const LEGACY_0_7_8_CLIENT_ACCESS: u32 =
            FILE_READ_DATA | FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
        let legacy_pipe_name = format!(r"\\.\pipe\ppvpn-svc-uac-078-{}", uuid::Uuid::new_v4());
        let legacy_server = super::create_pipe_instance_with_client_access(
            &legacy_pipe_name,
            true,
            LEGACY_0_7_8_CLIENT_ACCESS,
        )
        .expect("legacy 0.7.8 pipe instance");

        let pipe_name = format!(r"\\.\pipe\ppvpn-svc-uac-test-{}", uuid::Uuid::new_v4());
        let server = super::create_pipe_instance(&pipe_name, true).expect("first pipe instance");

        // Build a restricted token that disables `Administrators` and `LocalSystem`
        // (`SE_GROUP_USE_FOR_DENY_ONLY`), simulating a non-elevated Windows UAC
        // split token even when the test runner executes as Administrator.
        let (restricted_token, admins_sid_bytes) = unsafe {
            let mut process_token: HANDLE = ptr::null_mut();
            assert_ne!(
                OpenProcessToken(
                    GetCurrentProcess(),
                    TOKEN_DUPLICATE | TOKEN_QUERY,
                    &mut process_token,
                ),
                0
            );
            let process_token = super::PipeHandle(process_token);

            let mut nt_authority = SID_IDENTIFIER_AUTHORITY {
                Value: SECURITY_NT_AUTHORITY,
            };
            let mut admins_sid: PSID = ptr::null_mut();
            assert_ne!(
                AllocateAndInitializeSid(
                    &mut nt_authority,
                    2,
                    SECURITY_BUILTIN_DOMAIN_RID,
                    DOMAIN_ALIAS_RID_ADMINS,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    &mut admins_sid,
                ),
                0
            );
            let admins_sid = FreeSidGuard(admins_sid);

            let mut system_sid: PSID = ptr::null_mut();
            assert_ne!(
                AllocateAndInitializeSid(
                    &mut nt_authority,
                    1,
                    SECURITY_LOCAL_SYSTEM_RID,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    &mut system_sid,
                ),
                0
            );
            let system_sid = FreeSidGuard(system_sid);

            let mut disable = [
                SID_AND_ATTRIBUTES {
                    Sid: admins_sid.0,
                    Attributes: 0,
                },
                SID_AND_ATTRIBUTES {
                    Sid: system_sid.0,
                    Attributes: 0,
                },
            ];
            let mut restricted: HANDLE = ptr::null_mut();
            assert_ne!(
                CreateRestrictedToken(
                    process_token.0,
                    DISABLE_MAX_PRIVILEGE,
                    disable.len() as u32,
                    disable.as_mut_ptr(),
                    0,
                    ptr::null_mut(),
                    0,
                    ptr::null_mut(),
                    &mut restricted,
                ),
                0
            );
            let sid_len = winapi::um::securitybaseapi::GetLengthSid(admins_sid.0) as usize;
            let sid_copy = std::slice::from_raw_parts(admins_sid.0.cast::<u8>(), sid_len).to_vec();
            (super::PipeHandle(restricted), sid_copy)
        };

        let client_pid = std::process::id();
        std::thread::scope(|scope| {
            let server_job = scope.spawn(move || {
                let connected = unsafe { ConnectNamedPipe(server.0, ptr::null_mut()) };
                let err = unsafe { GetLastError() };
                assert!(
                    connected != 0 || err == ERROR_PIPE_CONNECTED,
                    "ConnectNamedPipe failed: {err}"
                );
                let mut pipe = unsafe { File::from_raw_handle(server.into_raw() as _) };
                super::serve_connection(&mut pipe, &test_caller(client_pid), None).unwrap();
                // Keep the server pipe handle open until the client reads the response and closes.
                let _ = pipe.read(&mut [0u8; 1]);
            });

            let client_job = scope.spawn(move || unsafe {
                let token = restricted_token;
                assert_ne!(ImpersonateLoggedOnUser(token.0), 0);
                let _revert = RevertGuard;

                let mut is_admin = 1;
                assert_ne!(
                    CheckTokenMembership(
                        ptr::null_mut(),
                        admins_sid_bytes.as_ptr() as PSID,
                        &mut is_admin,
                    ),
                    0
                );
                assert_eq!(
                    is_admin, 0,
                    "restricted thread must not match Administrators"
                );

                let legacy_wide: Vec<u16> = OsStr::new(&legacy_pipe_name)
                    .encode_wide()
                    .chain(std::iter::once(0))
                    .collect();
                let wide: Vec<u16> = OsStr::new(&pipe_name)
                    .encode_wide()
                    .chain(std::iter::once(0))
                    .collect();
                let qos = SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION;

                // 1. Reproduce 0.7.8 UAC outage: `GENERIC_READ | GENERIC_WRITE`
                //    against the 0.7.8 DACL fails with `ERROR_ACCESS_DENIED`.
                let legacy = CreateFileW(
                    legacy_wide.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    0,
                    ptr::null_mut(),
                    OPEN_EXISTING,
                    qos,
                    ptr::null_mut(),
                );
                assert_eq!(legacy, INVALID_HANDLE_VALUE);
                assert_eq!(GetLastError(), ERROR_ACCESS_DENIED);

                // 2. On the fixed 0.7.9 DACL, non-admin secondary instance creation
                //    (`FILE_CREATE_PIPE_INSTANCE`) and `WRITE_OWNER` remain denied.
                let hijack = CreateNamedPipeW(
                    wide.as_ptr(),
                    PIPE_ACCESS_DUPLEX,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    PIPE_UNLIMITED_INSTANCES,
                    4096,
                    4096,
                    0,
                    ptr::null_mut(),
                );
                assert_eq!(hijack, INVALID_HANDLE_VALUE);
                assert_eq!(GetLastError(), ERROR_ACCESS_DENIED);

                let take_owner = CreateFileW(
                    wide.as_ptr(),
                    WRITE_OWNER,
                    0,
                    ptr::null_mut(),
                    OPEN_EXISTING,
                    qos,
                    ptr::null_mut(),
                );
                assert_eq!(take_owner, INVALID_HANDLE_VALUE);
                assert_eq!(GetLastError(), ERROR_ACCESS_DENIED);

                // 3. Explicit client access mask succeeds, allows reading the
                //    kernel owner SID (`READ_CONTROL`), and exchanges framed IPC.
                let desired = FILE_READ_DATA
                    | FILE_WRITE_DATA
                    | FILE_READ_ATTRIBUTES
                    | READ_CONTROL
                    | SYNCHRONIZE;
                let client_raw = CreateFileW(
                    wide.as_ptr(),
                    desired,
                    0,
                    ptr::null_mut(),
                    OPEN_EXISTING,
                    qos,
                    ptr::null_mut(),
                );
                assert_ne!(
                    client_raw,
                    INVALID_HANDLE_VALUE,
                    "explicit client open failed: {}",
                    GetLastError()
                );
                let mut client = File::from_raw_handle(client_raw as _);

                let mut owner: PSID = ptr::null_mut();
                let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
                let status = GetSecurityInfo(
                    client.as_raw_handle() as _,
                    SE_KERNEL_OBJECT,
                    OWNER_SECURITY_INFORMATION,
                    &mut owner,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    &mut sd,
                );
                if !sd.is_null() {
                    LocalFree(sd);
                }
                assert_eq!(status, ERROR_SUCCESS);
                assert!(!owner.is_null());

                client.write_all(&handshake_frame()).unwrap();
                let mut len_buf = [0u8; 4];
                client.read_exact(&mut len_buf).unwrap();
                let mut body = vec![0u8; u32::from_be_bytes(len_buf) as usize];
                client.read_exact(&mut body).unwrap();
                let reply: crate::protocol::Response = serde_json::from_slice(&body).unwrap();
                assert!(reply.success, "{reply:?}");
            });

            client_job.join().unwrap();
            server_job.join().unwrap();
        });
        drop(legacy_server);
    }
}

#[cfg(not(any(windows, unix)))]
pub async fn run_ipc_server() -> Result<()> {
    anyhow::bail!("ppvpn-service unsupported platform")
}
