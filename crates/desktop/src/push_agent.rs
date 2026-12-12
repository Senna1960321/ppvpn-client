//! Push agent: the core of the thin native helper that shows backend push
//! notifications while the main app is closed.
//!
//! It never signs in and never starts a proxy core. It reads what the main
//! app wrote to `<data_dir>/push-agent.json` (api base, device id, push
//! token), opens an SSE stream on `GET /api/v1/push/stream` (falling back to
//! bounded `GET /api/v1/push/pull` windows only when SSE repeatedly fails to
//! establish `: connected`, and periodically re-probing SSE), hands each
//! message to [`PushAgentListener::on_push`] and acknowledges those that were
//! shown.
//!
//! - Missing/unreadable file: `Idle`, re-checked every 10 s. A changed file
//!   (rotated token, new device) closes any open stream and resets the
//!   in-memory state.
//! - 401/403 on stream open, or `event: revoked` mid-stream: `Revoked` until
//!   the main app rewrites the file.
//! - Messages the OS could not show stay pending in memory, retried every
//!   5 min (or on [`PushAgent::retry_pending`]) and dropped 24 h after
//!   `created_at` (the server's TTL).
//! - The persisted cursor (`push-agent-cursor.json`, per device) is the lowest
//!   open (pending or unacknowledged) id − 1, else the highest acknowledged
//!   id; it is written only after a successful ack, so nothing that was not
//!   shown is ever skipped after a restart or reconnect.
//! - `push-agent.heartbeat` is touched every 60 s while `run` is alive.
//!
//! Notification clicks: every push `on_push` accepted is recorded, with all
//! its [`PushMessage`] fields, in `<data_dir>/push-agent-shown.json` (at most
//! 50 entries, none older than 7 days, 0600 on Unix, written atomically; a
//! missing or corrupt file counts as empty). A native notification carries
//! only the push id (`PushMessage::id`, the push queue id, not an inbox
//! message id); the main app resolves a click with
//! [`crate::Client::shown_push`], which reads that file, and opens
//! `deep_link`, the inbox message `message_id`, or the push itself. Links
//! from anywhere else are never opened. Format: `push_shown.rs`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{watch, Notify};

use crate::device::{read_agent_file, AgentFile, AGENT_CURSOR_FILE};
use crate::notifications::{absolute_link, category, severity};
use crate::{MessageCategory, MessageSeverity};

const PATH_PUSH_STREAM: &str = "/api/v1/push/stream";
const PATH_PUSH_PULL: &str = "/api/v1/push/pull";
const PATH_PUSH_ACK: &str = "/api/v1/push/ack";
const HEARTBEAT_FILE: &str = "push-agent.heartbeat";
/// Connect and response-header deadline when opening `GET /api/v1/push/stream`.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Deadline for receiving `: connected` after `200 text/event-stream` headers
/// arrive, so buffering proxies fail fast instead of stalling for 100 s.
const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(15);
/// Per-request deadline for `POST /api/v1/push/ack`.
const ACK_TIMEOUT: Duration = Duration::from_secs(15);
/// Idle read deadline on an open SSE stream: comfortably above the server's
/// 45 s `: ping` heartbeat so a single delayed heartbeat does not drop it.
const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(100);
/// Minimum healthy uptime after `: connected` that resets reconnect backoff
/// even if no `: ping` or `event: push` arrived yet (covers 60–120 s edge
/// gateway rotations).
const STREAM_STABLE_AFTER: Duration = Duration::from_secs(30);
/// Consecutive SSE attempts ending before `: connected` that switch the agent
/// to a bounded `GET /api/v1/push/pull` fallback window.
const SSE_FALLBACK_THRESHOLD: u32 = 3;
/// Duration of one long-poll fallback window before re-probing SSE.
const SSE_RECOVERY_INTERVAL: Duration = Duration::from_secs(5 * 60);
/// Preferred `wait` seconds during long-poll fallback (server max 90 s).
const PULL_FALLBACK_WAIT_SECS: u64 = 55;
/// Legacy `wait` cap used when an older server answers 422 to `wait=55`.
const PULL_LEGACY_WAIT_SECS: u64 = 25;
/// Extra HTTP deadline margin above `wait` on `GET /api/v1/push/pull`.
const PULL_HTTP_MARGIN_SECS: u64 = 15;
/// Minimum pause after an immediate empty `GET /api/v1/push/pull` response
/// (when server hold slots are full) so requests stay well below 20/min.
const FAST_EMPTY_PULL_PAUSE: Duration = if cfg!(test) {
    Duration::from_millis(20)
} else {
    Duration::from_secs(3)
};
/// Hard cap on buffered bytes of a single SSE line or unfinished event.
const MAX_SSE_FRAME_BYTES: usize = 256 * 1024;
const ACK_BATCH: usize = 100;
/// Pending messages expire with the server-side TTL.
const PENDING_TTL_SECS: u64 = 24 * 60 * 60;

const IDLE_RECHECK: Duration = if cfg!(test) {
    Duration::from_millis(50)
} else {
    Duration::from_secs(10)
};
const PENDING_RETRY: Duration = if cfg!(test) {
    Duration::from_millis(300)
} else {
    Duration::from_secs(5 * 60)
};
const HEARTBEAT: Duration = if cfg!(test) {
    Duration::from_millis(50)
} else {
    Duration::from_secs(60)
};
const RATE_LIMITED_WAIT: Duration = Duration::from_secs(60);
const BACKOFF_STEPS: [Duration; 5] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(15),
    Duration::from_secs(60),
];

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

#[derive(uniffi::Record, Clone, Debug)]
pub struct PushAgentConfig {
    /// The main app's `ClientConfig::data_dir` (holds `push-agent.json`).
    pub data_dir: String,
    /// Where `ppvpn-push-agent.YYYY-MM-DD.log` goes.
    pub log_dir: String,
    /// `macos` | `windows` | `linux`.
    pub platform: String,
    pub app_version: String,
}

/// A push to show as an OS notification.
#[derive(uniffi::Record, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushMessage {
    /// Push queue id: what the notification carries (launch arguments).
    pub id: u64,
    /// The inbox message this push is about; `None` when there is none
    /// (e.g. a broadcast).
    #[serde(default)]
    pub message_id: Option<u64>,
    pub title: String,
    pub body: String,
    pub severity: MessageSeverity,
    pub category: MessageCategory,
    pub event_key: String,
    /// Absolute http(s) URL (relative links resolved against the site root).
    pub deep_link: Option<String>,
    /// RFC 3339.
    pub created_at: String,
}

#[derive(uniffi::Enum, Clone, Debug, PartialEq, Eq)]
pub enum PushAgentState {
    /// Nothing to stream for (not signed in / not registered yet).
    Idle { reason: String },
    /// Streaming pushes.
    Running,
    /// The push token was rejected; waiting for the main app to register
    /// again.
    Revoked,
}

/// Implemented by the native agent. Called from background threads.
#[uniffi::export(with_foreign)]
pub trait PushAgentListener: Send + Sync {
    /// Show `message`; `true` when it was handed to the OS notification
    /// system, `false` when it cannot be shown right now (retried later).
    fn on_push(&self, message: PushMessage) -> bool;
    fn on_state(&self, state: PushAgentState);
}

/// The push agent. `run` blocks until `stop`.
#[derive(uniffi::Object)]
pub struct PushAgent {
    config: PushAgentConfig,
    listener: Arc<dyn PushAgentListener>,
    runtime: tokio::runtime::Runtime,
    stop: watch::Sender<bool>,
    retry: Arc<Notify>,
}

#[uniffi::export]
impl PushAgent {
    #[uniffi::constructor]
    pub fn new(config: PushAgentConfig, listener: Arc<dyn PushAgentListener>) -> Arc<Self> {
        crate::logging::install_with_prefix(
            &config.log_dir,
            crate::logging::PUSH_AGENT_PREFIX,
            &config.app_version,
        );
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("ppvpn-push-agent")
            .build()
            .expect("tokio runtime");
        let (stop, _) = watch::channel(false);
        Arc::new(Self {
            config,
            listener,
            runtime,
            stop,
            retry: Arc::new(Notify::new()),
        })
    }

    /// Streams and shows pushes until [`Self::stop`]. Blocks the calling
    /// thread (not a runtime thread).
    pub fn run(&self) {
        let _ = self.stop.send(false);
        tracing::info!(
            platform = %self.config.platform,
            version = %self.config.app_version,
            "push agent: run"
        );
        let engine = Engine::new(
            &self.config.data_dir,
            self.listener.clone(),
            self.stop.subscribe(),
            self.retry.clone(),
        );
        self.runtime.block_on(engine.run());
        tracing::info!("push agent: stopped");
    }

    /// Makes `run` return promptly, aborting an open SSE stream or backoff
    /// sleep. Thread-safe.
    pub fn stop(&self) {
        let _ = self.stop.send(true);
    }

    /// Retries messages that could not be shown, now.
    pub fn retry_pending(&self) {
        self.retry.notify_one();
    }
}

// ---------------------------------------------------------------------------
// Mapping
// ---------------------------------------------------------------------------

#[derive(Deserialize, Debug, Clone)]
struct PushItem {
    id: u64,
    #[serde(default)]
    message_id: Option<u64>,
    #[serde(default)]
    title: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    deep_link: String,
    #[serde(default)]
    severity: String,
    #[serde(default)]
    event_key: String,
    #[serde(default)]
    created_at: String,
}

#[derive(Deserialize, Debug, Default)]
struct RevokedPayload {
    #[serde(default)]
    code: String,
}

#[derive(Deserialize, Debug)]
struct PullResponse {
    #[serde(default)]
    items: Vec<PushItem>,
}

fn to_push_message(item: &PushItem, api_base: &str) -> PushMessage {
    // Pushes carry no message type; the event key's first segment
    // (`invoice.issued` → `invoice`) stands in for it.
    let kind = item.event_key.split('.').next().unwrap_or_default();
    PushMessage {
        id: item.id,
        message_id: item.message_id,
        title: item.title.clone(),
        body: item.body.clone(),
        severity: severity(&item.severity),
        category: category(kind, &item.event_key),
        event_key: item.event_key.clone(),
        deep_link: absolute_link(api_base, &item.deep_link),
        created_at: item.created_at.clone(),
    }
}

/// Seconds since the epoch of an RFC 3339 timestamp (`YYYY-MM-DDTHH:MM:SS`
/// with optional fraction and `Z` / `±HH:MM`).
fn parse_rfc3339(value: &str) -> Option<u64> {
    let value = value.trim();
    let (date, rest) = value.split_once(['T', 't', ' '])?;
    let mut date = date.split('-');
    let year: i64 = date.next()?.parse().ok()?;
    let month: i64 = date.next()?.parse().ok()?;
    let day: i64 = date.next()?.parse().ok()?;
    let time_end = rest
        .find(|c: char| !(c.is_ascii_digit() || c == ':'))
        .unwrap_or(rest.len());
    let mut time = rest[..time_end].split(':');
    let hour: i64 = time.next()?.parse().ok()?;
    let minute: i64 = time.next()?.parse().ok()?;
    let second: i64 = time.next()?.parse().ok()?;
    let mut zone = &rest[time_end..];
    if let Some(fraction) = zone.strip_prefix('.') {
        let digits = fraction
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(fraction.len());
        zone = &fraction[digits..];
    }
    let offset = match zone {
        "Z" | "z" | "" => 0,
        _ => {
            let sign = if zone.starts_with('-') { -1 } else { 1 };
            let (h, m) = zone.get(1..)?.split_once(':')?;
            sign * (h.parse::<i64>().ok()? * 3600 + m.parse::<i64>().ok()? * 60)
        }
    };
    let days = crate::logging::days_from_civil(year, month, day);
    let seconds = days * 86_400 + hour * 3600 + minute * 60 + second - offset;
    u64::try_from(seconds).ok()
}

pub(crate) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

// ---------------------------------------------------------------------------
// SSE streaming parser (WHATWG line & event framing, bounded buffer)
// ---------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
enum SseFrame {
    /// Comment `: connected` sent on stream open.
    Connected,
    /// Any other `:` comment frame (e.g. `: ping`).
    Comment,
    /// Complete event frame terminated by a blank line.
    Event { event: String, data: String },
}

#[derive(Debug, PartialEq, Eq)]
enum SseParseError {
    FrameTooLarge,
}

struct SseParser {
    max_bytes: usize,
    first_line: bool,
    pending_cr: bool,
    line: Vec<u8>,
    event_type: String,
    data: String,
    has_data: bool,
}

impl SseParser {
    fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            first_line: true,
            pending_cr: false,
            line: Vec::new(),
            event_type: String::new(),
            data: String::new(),
            has_data: false,
        }
    }

    fn buffered_bytes(&self) -> usize {
        self.line
            .len()
            .saturating_add(self.event_type.len())
            .saturating_add(self.data.len())
    }

    fn feed(&mut self, chunk: &[u8]) -> Result<Vec<SseFrame>, SseParseError> {
        let mut frames = Vec::new();
        for &byte in chunk {
            if self.pending_cr {
                self.pending_cr = false;
                if byte == b'\n' {
                    continue;
                }
            }
            match byte {
                b'\r' => {
                    self.finish_line(&mut frames)?;
                    self.pending_cr = true;
                }
                b'\n' => {
                    self.finish_line(&mut frames)?;
                }
                _ => {
                    self.line.push(byte);
                    if self.buffered_bytes() > self.max_bytes {
                        return Err(SseParseError::FrameTooLarge);
                    }
                }
            }
        }
        Ok(frames)
    }

    fn finish_line(&mut self, frames: &mut Vec<SseFrame>) -> Result<(), SseParseError> {
        let raw = std::mem::take(&mut self.line);
        let mut slice = raw.as_slice();
        if self.first_line {
            self.first_line = false;
            if let Some(stripped) = slice.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
                slice = stripped;
            }
        }
        let line = String::from_utf8_lossy(slice);
        if line.is_empty() {
            let event_type = std::mem::take(&mut self.event_type);
            let mut data = std::mem::take(&mut self.data);
            let has_data = std::mem::replace(&mut self.has_data, false);
            if has_data {
                if data.ends_with('\n') {
                    data.pop();
                }
                let event = if event_type.is_empty() {
                    "message".to_string()
                } else {
                    event_type
                };
                frames.push(SseFrame::Event { event, data });
            }
            return Ok(());
        }
        if let Some(comment) = line.strip_prefix(':') {
            if comment.trim() == "connected" {
                frames.push(SseFrame::Connected);
            } else {
                frames.push(SseFrame::Comment);
            }
            return Ok(());
        }
        let (field, value) = match line.split_once(':') {
            Some((field, rest)) => (field, rest.strip_prefix(' ').unwrap_or(rest)),
            None => (line.as_ref(), ""),
        };
        match field {
            "event" => {
                self.event_type.clear();
                self.event_type.push_str(value);
            }
            "data" => {
                self.data.push_str(value);
                self.data.push('\n');
                self.has_data = true;
            }
            _ => {}
        }
        if self.buffered_bytes() > self.max_bytes {
            return Err(SseParseError::FrameTooLarge);
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Cursor & backoff helpers
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Debug, PartialEq, Eq)]
struct CursorFile {
    device_id: u64,
    cursor: u64,
}

fn load_cursor(data_dir: &Path, device_id: u64) -> u64 {
    std::fs::read(data_dir.join(AGENT_CURSOR_FILE))
        .ok()
        .and_then(|raw| serde_json::from_slice::<CursorFile>(&raw).ok())
        .filter(|file| file.device_id == device_id)
        .map_or(0, |file| file.cursor)
}

/// The cursor that is safe to resume from: nothing at or below it is still
/// waiting to be shown or acknowledged.
fn safe_cursor(open: impl IntoIterator<Item = u64>, acked_max: u64, start: u64) -> u64 {
    match open.into_iter().min() {
        Some(lowest) => lowest.saturating_sub(1),
        None => acked_max.max(start),
    }
}

/// Scales `base` by `permille / 1000` (e.g. `800..=1200` for ±20% jitter),
/// clamped to `max`.
fn apply_jitter(base: Duration, max: Duration, permille: u64) -> Duration {
    let millis = (base.as_millis() as u64)
        .saturating_mul(permille)
        .saturating_div(1_000)
        .max(1);
    Duration::from_millis(millis).min(max.max(base))
}

fn random_jitter_permille() -> u64 {
    let bits = uuid::Uuid::new_v4().as_u128() as u64;
    800 + (bits % 401)
}

fn is_event_stream(content_type: Option<&str>) -> bool {
    content_type
        .and_then(|raw| raw.split(';').next())
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/event-stream"))
}

// ---------------------------------------------------------------------------
// Engine
// ---------------------------------------------------------------------------

struct Pending {
    message: PushMessage,
    /// When the server-side TTL ends (from `created_at`, else first seen).
    expires_at: u64,
}

/// In-memory state for one agent file (device + token).
struct Session {
    file: AgentFile,
    /// Cursor loaded at start (persisted value).
    start_cursor: u64,
    acked_max: u64,
    /// Acknowledged ids above `resume_cursor()` while a lower pending or
    /// unacknowledged message holds the cursor back, preventing duplicate OS
    /// notifications across reconnects.
    acked_above_safe: BTreeSet<u64>,
    /// Shown, not yet acknowledged.
    unacked: BTreeSet<u64>,
    /// Not shown yet.
    pending: Vec<Pending>,
    next_retry: tokio::time::Instant,
    revoked: bool,
}

impl Session {
    fn resume_cursor(&self) -> u64 {
        let open = self
            .pending
            .iter()
            .map(|pending| pending.message.id)
            .chain(self.unacked.iter().copied());
        safe_cursor(open, self.acked_max, self.start_cursor)
    }

    fn already_handled(&self, id: u64) -> bool {
        id <= self.resume_cursor()
            || self.acked_above_safe.contains(&id)
            || self.unacked.contains(&id)
            || self.pending.iter().any(|pending| pending.message.id == id)
    }

    fn prune_acked_above_safe(&mut self) {
        let safe = self.resume_cursor();
        self.acked_above_safe.retain(|&id| id > safe);
    }
}

enum StreamOutcome {
    Stopped,
    FileChanged,
    Revoked,
}

enum StreamError {
    Unauthorized,
    RateLimited { established: bool },
    Unprocessable { established: bool },
    FirstFrameTimeout,
    IdleTimeout { established: bool },
    FrameTooLarge { established: bool },
    Other { detail: String, established: bool },
}

impl StreamError {
    fn established(&self) -> bool {
        match self {
            Self::Unauthorized | Self::FirstFrameTimeout => false,
            Self::RateLimited { established }
            | Self::Unprocessable { established }
            | Self::IdleTimeout { established }
            | Self::FrameTooLarge { established }
            | Self::Other { established, .. } => *established,
        }
    }
}

enum PullError {
    Unauthorized,
    RateLimited,
    Unprocessable,
    Other(String),
}

struct Engine {
    data_dir: PathBuf,
    listener: Arc<dyn PushAgentListener>,
    stop: watch::Receiver<bool>,
    retry: Arc<Notify>,
    http: reqwest::Client,
    state: Option<PushAgentState>,
    session: Option<Session>,
    backoff_step: usize,
    backoff_steps: Vec<Duration>,
    first_frame_timeout: Duration,
    idle_timeout: Duration,
    stable_after: Duration,
    max_frame_bytes: usize,
    sse_fallback_threshold: u32,
    sse_recovery_interval: Duration,
    unestablished_sse: u32,
    fallback_until: Option<tokio::time::Instant>,
    pull_wait_secs: u64,
}

impl Engine {
    fn new(
        data_dir: &str,
        listener: Arc<dyn PushAgentListener>,
        stop: watch::Receiver<bool>,
        retry: Arc<Notify>,
    ) -> Self {
        let builder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT);
        #[cfg(not(test))]
        let http = builder.build().unwrap_or_default();
        // Unit tests only talk to the in-process loopback server.
        #[cfg(test)]
        let http = builder
            .no_proxy()
            .build()
            .expect("build local push test client");
        Self {
            data_dir: PathBuf::from(data_dir),
            listener,
            stop,
            retry,
            http,
            state: None,
            session: None,
            backoff_step: 0,
            backoff_steps: BACKOFF_STEPS.to_vec(),
            first_frame_timeout: FIRST_FRAME_TIMEOUT,
            idle_timeout: STREAM_IDLE_TIMEOUT,
            stable_after: STREAM_STABLE_AFTER,
            max_frame_bytes: MAX_SSE_FRAME_BYTES,
            sse_fallback_threshold: SSE_FALLBACK_THRESHOLD,
            sse_recovery_interval: SSE_RECOVERY_INTERVAL,
            unestablished_sse: 0,
            fallback_until: None,
            pull_wait_secs: PULL_FALLBACK_WAIT_SECS,
        }
    }

    fn stopped(&self) -> bool {
        *self.stop.borrow()
    }

    fn set_state(&mut self, state: PushAgentState) {
        if self.state.as_ref() != Some(&state) {
            tracing::info!("push agent: {state:?}");
            self.state = Some(state.clone());
            self.listener.on_state(state);
        }
    }

    /// Sleeps `duration`, waking early for `retry_pending` (returns false) or
    /// `stop` (returns true).
    async fn wait(&mut self, duration: Duration) -> bool {
        let mut stop = self.stop.clone();
        let retry = self.retry.clone();
        let woken = tokio::select! {
            _ = tokio::time::sleep(duration) => false,
            _ = stop.wait_for(|stopped| *stopped) => return true,
            _ = retry.notified() => true,
        };
        if woken {
            self.force_retry();
        }
        self.stopped()
    }

    fn force_retry(&mut self) {
        if let Some(session) = self.session.as_mut() {
            session.next_retry = tokio::time::Instant::now();
        }
    }

    async fn run(mut self) {
        let heartbeat = tokio::spawn(heartbeat(self.data_dir.join(HEARTBEAT_FILE)));
        while !self.stopped() {
            if self.tick().await {
                break;
            }
        }
        heartbeat.abort();
    }

    /// One round; `true` when stopped.
    async fn tick(&mut self) -> bool {
        let data_dir = self.data_dir.to_string_lossy().into_owned();
        let Some(file) = read_agent_file(&data_dir) else {
            self.session = None;
            self.unestablished_sse = 0;
            self.fallback_until = None;
            self.pull_wait_secs = PULL_FALLBACK_WAIT_SECS;
            self.set_state(PushAgentState::Idle {
                reason: "not registered (no push-agent.json)".to_string(),
            });
            return self.wait(IDLE_RECHECK).await;
        };
        if self.session.as_ref().map(|session| &session.file) != Some(&file) {
            let start = load_cursor(&self.data_dir, file.device_id);
            tracing::info!("push agent: device {} (cursor {start})", file.device_id);
            self.session = Some(Session {
                file,
                start_cursor: start,
                acked_max: 0,
                acked_above_safe: BTreeSet::new(),
                unacked: BTreeSet::new(),
                pending: Vec::new(),
                next_retry: tokio::time::Instant::now() + PENDING_RETRY,
                revoked: false,
            });
            self.backoff_step = 0;
            self.unestablished_sse = 0;
            self.fallback_until = None;
            self.pull_wait_secs = PULL_FALLBACK_WAIT_SECS;
        }
        if self.session.as_ref().is_some_and(|session| session.revoked) {
            self.set_state(PushAgentState::Revoked);
            return self.wait(IDLE_RECHECK).await;
        }
        self.set_state(PushAgentState::Running);

        self.retry_due().await;
        self.flush_acks().await;
        if self.session.as_ref().is_some_and(|session| session.revoked) {
            self.set_state(PushAgentState::Revoked);
            return false;
        }

        if let Some(until) = self.fallback_until {
            if tokio::time::Instant::now() < until {
                return self.pull_tick().await;
            }
            tracing::info!("push agent: long-poll fallback window ended; probing SSE stream");
            self.fallback_until = None;
            self.unestablished_sse = 0;
            self.pull_wait_secs = PULL_FALLBACK_WAIT_SECS;
            self.backoff_step = 0;
        }

        match self.stream_once().await {
            Ok(StreamOutcome::Stopped) => true,
            Ok(StreamOutcome::FileChanged) => false,
            Ok(StreamOutcome::Revoked) | Err(StreamError::Unauthorized) => {
                self.mark_revoked();
                false
            }
            Err(error) => {
                if !error.established() {
                    self.unestablished_sse = self.unestablished_sse.saturating_add(1);
                    if self.unestablished_sse >= self.sse_fallback_threshold {
                        tracing::info!(
                            attempts = self.unestablished_sse,
                            recovery_secs = self.sse_recovery_interval.as_secs(),
                            "push agent: SSE unavailable before `: connected`; falling back to long-poll"
                        );
                        self.fallback_until =
                            Some(tokio::time::Instant::now() + self.sse_recovery_interval);
                        self.pull_wait_secs = PULL_FALLBACK_WAIT_SECS;
                        self.backoff_step = 0;
                        return if matches!(error, StreamError::RateLimited { .. }) {
                            self.wait(RATE_LIMITED_WAIT).await
                        } else {
                            false
                        };
                    }
                }
                match error {
                    StreamError::Unauthorized => unreachable!(),
                    StreamError::RateLimited { .. } => {
                        tracing::info!("push agent: rate limited (429)");
                        self.wait(RATE_LIMITED_WAIT).await
                    }
                    StreamError::Unprocessable { .. } => {
                        tracing::error!(
                            "push agent: stream rejected as invalid (422) - a client bug"
                        );
                        let backoff = self.next_backoff();
                        self.wait(backoff).await
                    }
                    StreamError::FirstFrameTimeout => {
                        tracing::info!(
                            "push agent: SSE `: connected` frame timed out; reconnecting"
                        );
                        let backoff = self.next_backoff();
                        self.wait(backoff).await
                    }
                    StreamError::IdleTimeout { .. } => {
                        tracing::info!("push agent: stream idle timeout; reconnecting");
                        let backoff = self.next_backoff();
                        self.wait(backoff).await
                    }
                    StreamError::FrameTooLarge { .. } => {
                        tracing::warn!(
                            max_bytes = self.max_frame_bytes,
                            "push agent: SSE frame exceeded size cap; reconnecting"
                        );
                        let backoff = self.next_backoff();
                        self.wait(backoff).await
                    }
                    StreamError::Other { detail, .. } => {
                        tracing::info!("push agent: stream ended: {detail}");
                        let backoff = self.next_backoff();
                        self.wait(backoff).await
                    }
                }
            }
        }
    }

    fn mark_revoked(&mut self) {
        tracing::info!("push agent: push token rejected or revoked; waiting for re-registration");
        if let Some(session) = self.session.as_mut() {
            session.revoked = true;
        }
        self.set_state(PushAgentState::Revoked);
    }

    async fn pull_tick(&mut self) -> bool {
        let mut stop = self.stop.clone();
        let retry = self.retry.clone();
        let started = tokio::time::Instant::now();
        let pulled = tokio::select! {
            result = self.pull_once(self.pull_wait_secs) => Some(result),
            _ = stop.wait_for(|stopped| *stopped) => return true,
            _ = retry.notified() => None,
        };
        let Some(pulled) = pulled else {
            self.force_retry();
            return false;
        };
        match pulled {
            Ok(response) => {
                self.backoff_step = 0;
                let empty = response.items.is_empty();
                for item in response.items {
                    self.deliver_item(item).await;
                }
                self.flush_acks().await;
                if self.session.as_ref().is_some_and(|session| session.revoked) {
                    self.set_state(PushAgentState::Revoked);
                    return false;
                }
                if empty && started.elapsed() < Duration::from_secs(1) {
                    return self.wait(FAST_EMPTY_PULL_PAUSE).await;
                }
                false
            }
            Err(PullError::Unauthorized) => {
                self.mark_revoked();
                false
            }
            Err(PullError::RateLimited) => {
                tracing::info!("push agent: long-poll rate limited (429)");
                self.wait(RATE_LIMITED_WAIT).await
            }
            Err(PullError::Unprocessable) if self.pull_wait_secs > PULL_LEGACY_WAIT_SECS => {
                tracing::info!(
                    legacy_wait = PULL_LEGACY_WAIT_SECS,
                    "push agent: server rejected wait={}; clamping to legacy wait",
                    self.pull_wait_secs
                );
                self.pull_wait_secs = PULL_LEGACY_WAIT_SECS;
                false
            }
            Err(PullError::Unprocessable) => {
                tracing::error!("push agent: pull rejected as invalid (422)");
                let backoff = self.next_backoff();
                self.wait(backoff).await
            }
            Err(PullError::Other(detail)) => {
                tracing::info!("push agent: pull failed: {detail}");
                let backoff = self.next_backoff();
                self.wait(backoff).await
            }
        }
    }

    async fn pull_once(&self, wait_secs: u64) -> Result<PullResponse, PullError> {
        let session = self.session.as_ref().ok_or(PullError::Unauthorized)?;
        let mut url = crate::api::client_api(&session.file.api_base)
            .endpoint(PATH_PUSH_PULL)
            .map_err(|_| PullError::Other("api base unusable".to_string()))?;
        let cursor = session.resume_cursor();
        url.query_pairs_mut()
            .append_pair("after", &cursor.to_string())
            .append_pair("wait", &wait_secs.to_string());
        let timeout = Duration::from_secs(wait_secs.saturating_add(PULL_HTTP_MARGIN_SECS));
        let response = self
            .http
            .get(url)
            .timeout(timeout)
            .header("X-Push-Token", &session.file.push_token)
            .send()
            .await
            .map_err(|error| PullError::Other(error.without_url().to_string()))?;
        match response.status().as_u16() {
            200 => response
                .json::<PullResponse>()
                .await
                .map_err(|error| PullError::Other(format!("decode pull: {error}"))),
            401 | 403 => Err(PullError::Unauthorized),
            429 => Err(PullError::RateLimited),
            422 => Err(PullError::Unprocessable),
            status => Err(PullError::Other(format!("HTTP {status}"))),
        }
    }

    fn next_backoff(&mut self) -> Duration {
        let last = self.backoff_steps.len().saturating_sub(1);
        let index = self.backoff_step.min(last);
        let base = self
            .backoff_steps
            .get(index)
            .copied()
            .unwrap_or(Duration::from_secs(1));
        let max = self
            .backoff_steps
            .last()
            .copied()
            .unwrap_or(Duration::from_secs(60));
        self.backoff_step = (self.backoff_step + 1).min(last);
        apply_jitter(base, max, random_jitter_permille())
    }

    fn endpoint(&self, path: &str) -> Result<reqwest::Url, StreamError> {
        let session = self.session.as_ref().ok_or(StreamError::Unauthorized)?;
        crate::api::client_api(&session.file.api_base)
            .endpoint(path)
            .map_err(|_| StreamError::Other {
                detail: "api base unusable".to_string(),
                established: false,
            })
    }

    async fn stream_once(&mut self) -> Result<StreamOutcome, StreamError> {
        let (cursor, token, expected_file) = {
            let session = self.session.as_ref().ok_or(StreamError::Unauthorized)?;
            (
                session.resume_cursor(),
                session.file.push_token.clone(),
                session.file.clone(),
            )
        };
        let mut url = self.endpoint(PATH_PUSH_STREAM)?;
        url.query_pairs_mut()
            .append_pair("after", &cursor.to_string());

        let mut request = self
            .http
            .get(url)
            .header("X-Push-Token", token)
            .header(reqwest::header::ACCEPT, "text/event-stream")
            .header(reqwest::header::CACHE_CONTROL, "no-store");
        if cursor > 0 {
            request = request.header("Last-Event-ID", cursor.to_string());
        }

        let mut stop = self.stop.clone();
        let opened = tokio::select! {
            result = tokio::time::timeout(CONNECT_TIMEOUT, request.send()) => result,
            _ = stop.wait_for(|stopped| *stopped) => return Ok(StreamOutcome::Stopped),
        };
        let response = match opened {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => {
                return Err(StreamError::Other {
                    detail: error.without_url().to_string(),
                    established: false,
                })
            }
            Err(_) => {
                return Err(StreamError::Other {
                    detail: "connect timeout".to_string(),
                    established: false,
                })
            }
        };

        match response.status().as_u16() {
            200 => {}
            401 | 403 => return Err(StreamError::Unauthorized),
            429 => return Err(StreamError::RateLimited { established: false }),
            422 => return Err(StreamError::Unprocessable { established: false }),
            status => {
                return Err(StreamError::Other {
                    detail: format!("HTTP {status}"),
                    established: false,
                })
            }
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok());
        if !is_event_stream(content_type) {
            return Err(StreamError::Other {
                detail: format!(
                    "unexpected content-type: {}",
                    content_type.unwrap_or("missing")
                ),
                established: false,
            });
        }

        self.consume_stream(response, &expected_file).await
    }

    async fn consume_stream(
        &mut self,
        mut response: reqwest::Response,
        expected_file: &AgentFile,
    ) -> Result<StreamOutcome, StreamError> {
        let mut parser = SseParser::new(self.max_frame_bytes);
        let first_frame_deadline = tokio::time::Instant::now() + self.first_frame_timeout;
        let mut idle_deadline = tokio::time::Instant::now() + self.idle_timeout;
        let mut file_check = tokio::time::Instant::now() + IDLE_RECHECK;
        let mut saw_connected = false;
        let mut connected_at: Option<tokio::time::Instant> = None;
        let retry = self.retry.clone();

        loop {
            let mut stop = self.stop.clone();
            let read_deadline = if saw_connected {
                idle_deadline
            } else {
                first_frame_deadline
            };
            let pending_deadline = self
                .session
                .as_ref()
                .filter(|session| !session.pending.is_empty())
                .map(|session| session.next_retry);

            enum Wake {
                Bytes(Result<Option<Vec<u8>>, reqwest::Error>),
                ReadDeadline,
                Stop,
                RetryNow,
                PendingDue,
                FileCheck,
            }

            let wake = tokio::select! {
                chunk = response.chunk() => Wake::Bytes(chunk.map(|opt| opt.map(|b| b.to_vec()))),
                _ = tokio::time::sleep_until(read_deadline) => Wake::ReadDeadline,
                _ = stop.wait_for(|stopped| *stopped) => Wake::Stop,
                _ = retry.notified() => Wake::RetryNow,
                _ = async {
                    match pending_deadline {
                        Some(at) => tokio::time::sleep_until(at).await,
                        None => std::future::pending::<()>().await,
                    }
                } => Wake::PendingDue,
                _ = tokio::time::sleep_until(file_check) => Wake::FileCheck,
            };

            match wake {
                Wake::Stop => return Ok(StreamOutcome::Stopped),
                Wake::ReadDeadline => {
                    if !saw_connected {
                        return Err(StreamError::FirstFrameTimeout);
                    }
                    if connected_at.is_some_and(|since| since.elapsed() >= self.stable_after) {
                        self.backoff_step = 0;
                    }
                    return Err(StreamError::IdleTimeout { established: true });
                }
                Wake::RetryNow => {
                    self.force_retry();
                    self.retry_due().await;
                    self.flush_acks().await;
                    if self.session.as_ref().is_some_and(|session| session.revoked) {
                        return Ok(StreamOutcome::Revoked);
                    }
                }
                Wake::PendingDue => {
                    self.retry_due().await;
                    self.flush_acks().await;
                    if self.session.as_ref().is_some_and(|session| session.revoked) {
                        return Ok(StreamOutcome::Revoked);
                    }
                }
                Wake::FileCheck => {
                    let data_dir = self.data_dir.to_string_lossy().into_owned();
                    if read_agent_file(&data_dir).as_ref() != Some(expected_file) {
                        return Ok(StreamOutcome::FileChanged);
                    }
                    file_check = tokio::time::Instant::now() + IDLE_RECHECK;
                }
                Wake::Bytes(Ok(Some(bytes))) => {
                    if bytes.is_empty() {
                        continue;
                    }
                    if saw_connected {
                        idle_deadline = tokio::time::Instant::now() + self.idle_timeout;
                    }
                    let frames = parser
                        .feed(&bytes)
                        .map_err(|SseParseError::FrameTooLarge| StreamError::FrameTooLarge {
                            established: saw_connected,
                        })?;
                    for frame in frames {
                        match frame {
                            SseFrame::Connected => {
                                saw_connected = true;
                                self.unestablished_sse = 0;
                                connected_at.get_or_insert_with(tokio::time::Instant::now);
                                idle_deadline = tokio::time::Instant::now() + self.idle_timeout;
                            }
                            SseFrame::Comment => {
                                if saw_connected {
                                    self.backoff_step = 0;
                                }
                            }
                            SseFrame::Event { event, data } => match event.as_str() {
                                "push" => {
                                    saw_connected = true;
                                    self.unestablished_sse = 0;
                                    connected_at.get_or_insert_with(tokio::time::Instant::now);
                                    idle_deadline = tokio::time::Instant::now() + self.idle_timeout;
                                    self.backoff_step = 0;
                                    match serde_json::from_str::<PushItem>(&data) {
                                        Ok(item) => {
                                            self.deliver_item(item).await;
                                            self.flush_acks().await;
                                            if self
                                                .session
                                                .as_ref()
                                                .is_some_and(|session| session.revoked)
                                            {
                                                return Ok(StreamOutcome::Revoked);
                                            }
                                        }
                                        Err(error) => {
                                            tracing::warn!(
                                                "push agent: malformed push event payload: {error}"
                                            );
                                        }
                                    }
                                }
                                "revoked" => {
                                    let code = serde_json::from_str::<RevokedPayload>(&data)
                                        .map(|payload| payload.code)
                                        .unwrap_or_default();
                                    tracing::info!(
                                        code = %code,
                                        "push agent: stream revoked by server"
                                    );
                                    return Ok(StreamOutcome::Revoked);
                                }
                                _ => {}
                            },
                        }
                    }
                    if saw_connected
                        && connected_at.is_some_and(|since| since.elapsed() >= self.stable_after)
                    {
                        self.backoff_step = 0;
                    }
                }
                Wake::Bytes(Ok(None)) => {
                    if saw_connected
                        && connected_at.is_some_and(|since| since.elapsed() >= self.stable_after)
                    {
                        self.backoff_step = 0;
                    }
                    return Err(StreamError::Other {
                        detail: "EOF".to_string(),
                        established: saw_connected,
                    });
                }
                Wake::Bytes(Err(error)) => {
                    if saw_connected
                        && connected_at.is_some_and(|since| since.elapsed() >= self.stable_after)
                    {
                        self.backoff_step = 0;
                    }
                    return Err(StreamError::Other {
                        detail: error.without_url().to_string(),
                        established: saw_connected,
                    });
                }
            }
        }
    }

    /// Offers one message to the OS; `true` when shown. A shown message is
    /// recorded for notification clicks (best effort).
    async fn offer(&self, message: PushMessage) -> bool {
        let listener = self.listener.clone();
        let data_dir = self.data_dir.clone();
        tokio::task::spawn_blocking(move || {
            let shown = listener.on_push(message.clone());
            if shown {
                if let Err(error) = crate::push_shown::record(&data_dir, &message) {
                    tracing::warn!("push agent: record shown {}: {error}", message.id);
                }
            }
            shown
        })
        .await
        .unwrap_or(false)
    }

    async fn deliver_item(&mut self, item: PushItem) {
        let (api_base, already) = match self.session.as_ref() {
            Some(session) => (
                session.file.api_base.clone(),
                session.already_handled(item.id),
            ),
            None => return,
        };
        if already {
            return;
        }
        let message = to_push_message(&item, &api_base);
        let shown = self.offer(message.clone()).await;
        let Some(session) = self.session.as_mut() else {
            return;
        };
        if shown {
            session.unacked.insert(item.id);
        } else {
            tracing::info!("push agent: message {} not shown now; pending", item.id);
            let expires_at = parse_rfc3339(&item.created_at)
                .unwrap_or_else(now_secs)
                .saturating_add(PENDING_TTL_SECS);
            session.pending.push(Pending {
                message,
                expires_at,
            });
        }
    }

    /// Offers pending messages again when due; drops expired ones.
    async fn retry_due(&mut self) {
        let due = self.session.as_ref().is_some_and(|session| {
            !session.pending.is_empty() && tokio::time::Instant::now() >= session.next_retry
        });
        if !due {
            return;
        }
        let pending = match self.session.as_mut() {
            Some(session) => {
                session.next_retry = tokio::time::Instant::now() + PENDING_RETRY;
                std::mem::take(&mut session.pending)
            }
            None => return,
        };
        let now = now_secs();
        let mut still = Vec::new();
        let mut shown_ids = Vec::new();
        for entry in pending {
            if now >= entry.expires_at {
                tracing::info!("push agent: message {} expired unshown", entry.message.id);
                continue;
            }
            if self.offer(entry.message.clone()).await {
                shown_ids.push(entry.message.id);
            } else {
                still.push(entry);
            }
        }
        if let Some(session) = self.session.as_mut() {
            session.unacked.extend(shown_ids);
            session.pending = still;
            session.prune_acked_above_safe();
        }
        // Dropped messages no longer hold the cursor back.
        self.persist_cursor().await;
    }

    /// Acknowledges shown messages in batches; the cursor is persisted after
    /// each successful batch.
    async fn flush_acks(&mut self) {
        loop {
            let (ids, token) = match self.session.as_ref() {
                Some(session) if !session.unacked.is_empty() => (
                    session
                        .unacked
                        .iter()
                        .take(ACK_BATCH)
                        .copied()
                        .collect::<Vec<_>>(),
                    session.file.push_token.clone(),
                ),
                _ => return,
            };
            let Ok(url) = self.endpoint(PATH_PUSH_ACK) else {
                return;
            };
            let sent = self
                .http
                .post(url)
                .timeout(ACK_TIMEOUT)
                .header("X-Push-Token", token)
                .json(&serde_json::json!({ "ids": ids }))
                .send()
                .await;
            match sent {
                Ok(response) if response.status().is_success() => {
                    let _ = response.json::<Value>().await;
                    if let Some(session) = self.session.as_mut() {
                        for id in &ids {
                            session.unacked.remove(id);
                            session.acked_above_safe.insert(*id);
                        }
                        session.acked_max = ids.iter().copied().fold(session.acked_max, u64::max);
                        session.prune_acked_above_safe();
                    }
                    self.persist_cursor().await;
                }
                Ok(response) if matches!(response.status().as_u16(), 401 | 403) => {
                    if let Some(session) = self.session.as_mut() {
                        session.revoked = true;
                    }
                    return;
                }
                Ok(response) => {
                    tracing::info!(
                        "push agent: ack failed: HTTP {}",
                        response.status().as_u16()
                    );
                    return;
                }
                Err(error) => {
                    tracing::info!("push agent: ack failed: {}", error.without_url());
                    return;
                }
            }
        }
    }

    async fn persist_cursor(&self) {
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let cursor = session.resume_cursor();
        let file = CursorFile {
            device_id: session.file.device_id,
            cursor,
        };
        let path = self.data_dir.join(AGENT_CURSOR_FILE);
        let raw = serde_json::to_vec(&file).unwrap_or_default();
        let written =
            tokio::task::spawn_blocking(move || crate::device::write_private(&path, &raw)).await;
        if !matches!(written, Ok(Ok(()))) {
            tracing::warn!("push agent: persist cursor failed");
        }
    }
}

async fn heartbeat(path: PathBuf) {
    loop {
        let stamp = now_secs().to_string();
        let target = path.clone();
        let _ = tokio::task::spawn_blocking(move || std::fs::write(target, stamp)).await;
        tokio::time::sleep(HEARTBEAT).await;
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_backend::{serve, temp_dir, wait_until, Backend, StreamAction, PUSH_TOKEN};
    use std::collections::HashSet;
    use std::sync::atomic::Ordering;
    use std::sync::Mutex;
    use std::time::Instant;

    #[derive(Default)]
    struct Recorder {
        shown: Mutex<Vec<PushMessage>>,
        offered: Mutex<Vec<u64>>,
        refuse: Mutex<HashSet<u64>>,
        states: Mutex<Vec<PushAgentState>>,
    }

    impl PushAgentListener for Recorder {
        fn on_push(&self, message: PushMessage) -> bool {
            self.offered.lock().unwrap().push(message.id);
            if self.refuse.lock().unwrap().contains(&message.id) {
                return false;
            }
            self.shown.lock().unwrap().push(message);
            true
        }
        fn on_state(&self, state: PushAgentState) {
            self.states.lock().unwrap().push(state);
        }
    }

    impl Recorder {
        fn shown_ids(&self) -> Vec<u64> {
            self.shown.lock().unwrap().iter().map(|m| m.id).collect()
        }
        fn last_state(&self) -> Option<PushAgentState> {
            self.states.lock().unwrap().last().cloned()
        }
    }

    fn write_file(dir: &str, base: &str, token: &str) {
        let file = AgentFile {
            api_base: base.to_string(),
            device_id: 42,
            push_token: token.to_string(),
            installation_id: "00000000-0000-4000-8000-000000000000".to_string(),
        };
        crate::device::write_private(
            &crate::device::agent_file_path(dir),
            &serde_json::to_vec(&file).unwrap(),
        )
        .unwrap();
    }

    fn cursor(dir: &str) -> Option<u64> {
        std::fs::read(Path::new(dir).join(AGENT_CURSOR_FILE))
            .ok()
            .and_then(|raw| serde_json::from_slice::<CursorFile>(&raw).ok())
            .map(|file| file.cursor)
    }

    struct Running {
        agent: Arc<PushAgent>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Running {
        fn stop(mut self) -> Duration {
            let started = Instant::now();
            self.agent.stop();
            self.thread.take().unwrap().join().unwrap();
            started.elapsed()
        }
    }

    fn start(dir: &str, recorder: Arc<Recorder>) -> Running {
        let agent = PushAgent::new(
            PushAgentConfig {
                data_dir: dir.to_string(),
                log_dir: dir.to_string(),
                platform: "macos".into(),
                app_version: "0.0.0-test".into(),
            },
            recorder,
        );
        let runner = agent.clone();
        let thread = std::thread::spawn(move || runner.run());
        Running {
            agent,
            thread: Some(thread),
        }
    }

    struct CustomRunning {
        stop_tx: watch::Sender<bool>,
        retry: Arc<Notify>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl CustomRunning {
        fn stop(mut self) -> Duration {
            let started = Instant::now();
            let _ = self.stop_tx.send(true);
            self.thread.take().unwrap().join().unwrap();
            started.elapsed()
        }
    }

    #[derive(Clone)]
    struct CustomOptions {
        first_frame_timeout: Duration,
        idle_timeout: Duration,
        stable_after: Duration,
        backoff_steps: Vec<Duration>,
        max_frame_bytes: usize,
        sse_fallback_threshold: u32,
        sse_recovery_interval: Duration,
    }

    impl Default for CustomOptions {
        fn default() -> Self {
            Self {
                first_frame_timeout: Duration::from_secs(5),
                idle_timeout: Duration::from_secs(5),
                stable_after: Duration::from_millis(50),
                backoff_steps: vec![
                    Duration::from_millis(30),
                    Duration::from_millis(80),
                    Duration::from_millis(200),
                ],
                max_frame_bytes: MAX_SSE_FRAME_BYTES,
                sse_fallback_threshold: SSE_FALLBACK_THRESHOLD,
                sse_recovery_interval: Duration::from_secs(60),
            }
        }
    }

    fn start_with(dir: &str, recorder: Arc<Recorder>, opts: CustomOptions) -> CustomRunning {
        let (stop_tx, stop_rx) = watch::channel(false);
        let retry = Arc::new(Notify::new());
        let retry_handle = retry.clone();
        let data_dir = dir.to_string();
        let thread = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let mut engine = Engine::new(&data_dir, recorder, stop_rx, retry_handle);
            engine.first_frame_timeout = opts.first_frame_timeout;
            engine.idle_timeout = opts.idle_timeout;
            engine.stable_after = opts.stable_after;
            engine.backoff_steps = opts.backoff_steps;
            engine.max_frame_bytes = opts.max_frame_bytes;
            engine.sse_fallback_threshold = opts.sse_fallback_threshold;
            engine.sse_recovery_interval = opts.sse_recovery_interval;
            rt.block_on(engine.run());
        });
        CustomRunning {
            stop_tx,
            retry,
            thread: Some(thread),
        }
    }

    fn start_custom(
        dir: &str,
        recorder: Arc<Recorder>,
        idle_timeout: Duration,
        stable_after: Duration,
        backoff_steps: Vec<Duration>,
        max_frame_bytes: usize,
    ) -> CustomRunning {
        start_with(
            dir,
            recorder,
            CustomOptions {
                idle_timeout,
                stable_after,
                backoff_steps,
                max_frame_bytes,
                ..CustomOptions::default()
            },
        )
    }

    fn acked(backend: &Backend) -> Vec<u64> {
        let mut ids = backend.acked.lock().unwrap().clone();
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    #[test]
    fn streamed_messages_replay_and_live_deliver_with_ack() {
        assert_eq!(STREAM_IDLE_TIMEOUT, Duration::from_secs(100));
        assert_eq!(CONNECT_TIMEOUT, Duration::from_secs(15));
        let backend = Backend::new();
        backend.add_push(1, "2099-01-01T00:00:00Z");
        backend.add_push(2, "2099-01-01T00:00:00Z");
        let base = serve(backend.clone());
        let dir = temp_dir("ppvpn-agent-test");
        write_file(&dir, &base, PUSH_TOKEN);
        let recorder = Arc::new(Recorder::default());
        let running = start(&dir, recorder.clone());

        wait_until(|| acked(&backend) == vec![1, 2]);
        assert_eq!(recorder.shown_ids(), vec![1, 2]);
        wait_until(|| cursor(&dir) == Some(2));

        // While the same SSE stream stays open, a newly queued push is pushed
        // in real time without opening a second stream.
        backend.add_push(3, "2099-01-01T00:00:00Z");
        wait_until(|| acked(&backend) == vec![1, 2, 3]);
        assert_eq!(recorder.shown_ids(), vec![1, 2, 3]);
        wait_until(|| cursor(&dir) == Some(3));
        assert_eq!(backend.requests_matching("/push/stream?after=").len(), 1);
        assert!(backend.requests_matching("/push/pull").is_empty());

        let heads = backend.push_stream_heads.lock().unwrap().clone();
        assert!(heads[0].contains("accept: text/event-stream"));
        assert!(heads[0].contains(&format!("x-push-token: {PUSH_TOKEN}")));

        let message = recorder.shown.lock().unwrap()[0].clone();
        assert_eq!(message.category, MessageCategory::Billing);
        assert_eq!(message.severity, MessageSeverity::Critical);
        assert_eq!(
            message.deep_link.as_deref(),
            Some(format!("{base}/app/subscriptions/88").as_str())
        );
        assert_eq!(recorder.last_state(), Some(PushAgentState::Running));
        assert!(Path::new(&dir).join(HEARTBEAT_FILE).exists());
        running.stop();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn multiline_sse_data_and_split_crlf_chunks_parse_cleanly() {
        let mut parser = SseParser::new(MAX_SSE_FRAME_BYTES);
        let payload = concat!(
            "\u{feff}: connected\r\n\r\n",
            ": ping\n\n",
            "event: push\r\n",
            "id: 12\r\n",
            "data: {\r\n",
            "data:   \"id\": 12,\r\n",
            "data:   \"title\": \"line1\\nline2\"\r\n",
            "data: }\r\n\r\n"
        );
        // Feed 1 byte at a time so every \r\n is split across chunk boundaries.
        let mut frames = Vec::new();
        for byte in payload.as_bytes() {
            frames.extend(parser.feed(std::slice::from_ref(byte)).unwrap());
        }
        assert_eq!(
            frames,
            vec![
                SseFrame::Connected,
                SseFrame::Comment,
                SseFrame::Event {
                    event: "push".into(),
                    data: "{\n  \"id\": 12,\n  \"title\": \"line1\\nline2\"\n}".into(),
                }
            ]
        );

        // End-to-end multiline push over the mock backend.
        let backend = Backend::new();
        backend.push_stream_multiline.store(true, Ordering::SeqCst);
        backend.add_push(12, "2099-01-01T00:00:00Z");
        let base = serve(backend.clone());
        let dir = temp_dir("ppvpn-agent-multiline");
        write_file(&dir, &base, PUSH_TOKEN);
        let recorder = Arc::new(Recorder::default());
        let running = start(&dir, recorder.clone());
        wait_until(|| acked(&backend) == vec![12]);
        assert_eq!(recorder.shown_ids(), vec![12]);
        running.stop();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn ping_comments_refresh_idle_deadline_and_silence_reconnects_with_cursor() {
        let backend = Backend::new();
        *backend.push_stream_ping.lock().unwrap() = Some(Duration::from_millis(35));
        backend.add_push(1, "2099-01-01T00:00:00Z");
        let base = serve(backend.clone());
        let dir = temp_dir("ppvpn-agent-ping");
        write_file(&dir, &base, PUSH_TOKEN);
        let recorder = Arc::new(Recorder::default());
        let running = start_custom(
            &dir,
            recorder.clone(),
            Duration::from_millis(120),
            Duration::from_millis(60),
            vec![
                Duration::from_millis(30),
                Duration::from_millis(80),
                Duration::from_millis(200),
            ],
            MAX_SSE_FRAME_BYTES,
        );

        wait_until(|| acked(&backend) == vec![1] && cursor(&dir) == Some(1));
        // Hold past > 2x idle_timeout while `: ping` arrives every 35 ms:
        // the single stream stays open without reconnecting.
        std::thread::sleep(Duration::from_millis(280));
        assert_eq!(
            backend.requests_matching("/push/stream").len(),
            1,
            ": ping heartbeats kept the single stream alive past idle_timeout"
        );

        // Silence heartbeats: the stream hits idle_timeout and reconnects
        // carrying both ?after=1 and Last-Event-ID: 1.
        *backend.push_stream_ping.lock().unwrap() = None;
        wait_until(|| !backend.requests_matching("/push/stream?after=1").is_empty());
        let heads = backend.push_stream_heads.lock().unwrap().clone();
        let reconnect_head = heads.last().unwrap();
        assert!(reconnect_head.contains("last-event-id: 1"));

        backend.add_push(2, "2099-01-01T00:00:00Z");
        wait_until(|| acked(&backend) == vec![1, 2] && cursor(&dir) == Some(2));
        running.stop();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn exponential_backoff_escalates_on_failures_and_resets_after_stable_stream() {
        let backend = Backend::new();
        {
            let mut statuses = backend.push_stream_statuses.lock().unwrap();
            statuses.push_back("502 Bad Gateway");
            statuses.push_back("502 Bad Gateway");
        }
        let base = serve(backend.clone());
        let dir = temp_dir("ppvpn-agent-backoff");
        write_file(&dir, &base, PUSH_TOKEN);
        let recorder = Arc::new(Recorder::default());
        let started = Instant::now();
        let running = start_custom(
            &dir,
            recorder.clone(),
            Duration::from_secs(5),
            Duration::from_millis(50),
            vec![
                Duration::from_millis(50),
                Duration::from_millis(140),
                Duration::from_millis(300),
            ],
            MAX_SSE_FRAME_BYTES,
        );

        // 3rd attempt opens the stream after 2 escalating backoffs (~50 + 140 ms ±20%).
        wait_until(|| backend.requests_matching("/push/stream").len() >= 3);
        assert!(
            started.elapsed() >= Duration::from_millis(140),
            "backoff waited across consecutive 502 failures"
        );
        assert!(backend.requests_matching("/push/pull").is_empty());

        // Let the 3rd stream stay healthy past `stable_after` (50 ms), then
        // drop it: backoff was reset to the first step (~50 ms).
        std::thread::sleep(Duration::from_millis(80));
        let drop_at = Instant::now();
        backend
            .push_stream_actions
            .lock()
            .unwrap()
            .push_back(StreamAction::Close);
        wait_until(|| backend.requests_matching("/push/stream").len() >= 4);
        assert!(
            drop_at.elapsed() < Duration::from_millis(180),
            "backoff reset after stable connected stream"
        );

        running.stop();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn gateway_normal_eof_rotation_keeps_short_backoff_without_falling_back() {
        let backend = Backend::new();
        let base = serve(backend.clone());
        let dir = temp_dir("ppvpn-agent-rotation");
        write_file(&dir, &base, PUSH_TOKEN);
        let recorder = Arc::new(Recorder::default());
        let running = start_with(
            &dir,
            recorder.clone(),
            CustomOptions {
                stable_after: Duration::from_millis(30),
                backoff_steps: vec![Duration::from_millis(25), Duration::from_millis(500)],
                sse_fallback_threshold: 3,
                ..CustomOptions::default()
            },
        );

        wait_until(|| !backend.requests_matching("/push/stream").is_empty());
        // Simulate 5 normal edge-gateway rotations after `: connected` + `stable_after`.
        for expected in 2..=6 {
            std::thread::sleep(Duration::from_millis(45));
            let closed_at = Instant::now();
            backend
                .push_stream_actions
                .lock()
                .unwrap()
                .push_back(StreamAction::Close);
            wait_until(|| backend.requests_matching("/push/stream").len() >= expected);
            assert!(
                closed_at.elapsed() < Duration::from_millis(200),
                "rotation {expected} reconnected on 0th-step short delay"
            );
        }
        assert!(
            backend.requests_matching("/push/pull").is_empty(),
            "normal gateway rotations after `: connected` never trigger pull fallback"
        );
        backend.add_push(4, "2099-01-01T00:00:00Z");
        wait_until(|| acked(&backend) == vec![4]);
        running.stop();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn repeated_unestablished_sse_falls_back_to_pull_and_recovers_sse() {
        let backend = Backend::new();
        *backend.push_pull_hold_cap.lock().unwrap() = Some(Duration::from_millis(40));
        {
            let mut statuses = backend.push_stream_statuses.lock().unwrap();
            // Simulate 3 consecutive 503 PUSH_STREAM_BUSY responses before `: connected`.
            statuses.push_back("503 Service Unavailable");
            statuses.push_back("503 Service Unavailable");
            statuses.push_back("503 Service Unavailable");
        }
        backend.add_push(1, "2099-01-01T00:00:00Z");
        backend.add_push(2, "2099-01-01T00:00:00Z");
        let base = serve(backend.clone());
        let dir = temp_dir("ppvpn-agent-fallback");
        write_file(&dir, &base, PUSH_TOKEN);
        let recorder = Arc::new(Recorder::default());
        let running = start_with(
            &dir,
            recorder.clone(),
            CustomOptions {
                backoff_steps: vec![Duration::from_millis(20)],
                sse_fallback_threshold: 3,
                sse_recovery_interval: Duration::from_millis(180),
                ..CustomOptions::default()
            },
        );

        // After 3 failed SSE opens, falls back to /push/pull?after=0&wait=55 and delivers 1 & 2.
        wait_until(|| {
            !backend
                .requests_matching("/push/pull?after=0&wait=55")
                .is_empty()
        });
        wait_until(|| acked(&backend) == vec![1, 2] && cursor(&dir) == Some(2));
        assert_eq!(recorder.last_state(), Some(PushAgentState::Running));

        // Once the fallback window (180 ms) ends, automatically re-probes SSE
        // with ?after=2 and Last-Event-ID: 2, and delivers live push 3 over SSE.
        wait_until(|| !backend.requests_matching("/push/stream?after=2").is_empty());
        let heads = backend.push_stream_heads.lock().unwrap().clone();
        assert!(heads.last().unwrap().contains("last-event-id: 2"));
        backend.add_push(3, "2099-01-01T00:00:00Z");
        wait_until(|| acked(&backend) == vec![1, 2, 3] && cursor(&dir) == Some(3));
        running.stop();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn proxy_buffered_sse_times_out_first_frame_and_clamps_wait_for_legacy_pull() {
        let backend = Backend::new();
        // Simulate a proxy buffering SSE body (200 headers sent, `: connected` withheld)
        // AND an un-upgraded server whose /push/pull rejects wait > 25 with 422.
        backend
            .push_stream_buffer_body
            .store(true, Ordering::SeqCst);
        *backend.push_pull_max_wait.lock().unwrap() = 25;
        *backend.push_pull_hold_cap.lock().unwrap() = Some(Duration::from_millis(30));
        backend.add_push(8, "2099-01-01T00:00:00Z");

        let base = serve(backend.clone());
        let dir = temp_dir("ppvpn-agent-buffered-legacy");
        write_file(&dir, &base, PUSH_TOKEN);
        let recorder = Arc::new(Recorder::default());
        let running = start_with(
            &dir,
            recorder.clone(),
            CustomOptions {
                first_frame_timeout: Duration::from_millis(35),
                idle_timeout: Duration::from_secs(10),
                backoff_steps: vec![Duration::from_millis(15)],
                sse_fallback_threshold: 3,
                sse_recovery_interval: Duration::from_secs(30),
                ..CustomOptions::default()
            },
        );

        // 3 fast first-frame timeouts -> tries wait=55 (422) -> clamps to wait=25 (200) -> delivers 8!
        wait_until(|| {
            !backend
                .requests_matching("/push/pull?after=0&wait=55")
                .is_empty()
        });
        wait_until(|| {
            !backend
                .requests_matching("/push/pull?after=0&wait=25")
                .is_empty()
        });
        wait_until(|| acked(&backend) == vec![8] && cursor(&dir) == Some(8));
        assert_eq!(recorder.shown_ids(), vec![8]);
        running.stop();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn oversized_sse_frame_aborts_without_oom_and_reconnects() {
        let backend = Backend::new();
        // Queue a single line exceeding the 4 KiB custom cap without newline.
        backend
            .push_stream_actions
            .lock()
            .unwrap()
            .push_back(StreamAction::Raw(vec![b'x'; 8 * 1024]));
        let base = serve(backend.clone());
        let dir = temp_dir("ppvpn-agent-oversize");
        write_file(&dir, &base, PUSH_TOKEN);
        let recorder = Arc::new(Recorder::default());
        let running = start_custom(
            &dir,
            recorder.clone(),
            Duration::from_secs(5),
            Duration::from_secs(5),
            vec![Duration::from_millis(30)],
            4 * 1024,
        );

        wait_until(|| backend.requests_matching("/push/stream").len() >= 2);
        backend.add_push(9, "2099-01-01T00:00:00Z");
        wait_until(|| acked(&backend) == vec![9]);
        assert_eq!(recorder.shown_ids(), vec![9]);
        running.stop();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn mid_stream_revoked_event_enters_revoked_and_stops_reconnecting() {
        let backend = Backend::new();
        let base = serve(backend.clone());
        let dir = temp_dir("ppvpn-agent-revoked-sse");
        write_file(&dir, &base, PUSH_TOKEN);
        let recorder = Arc::new(Recorder::default());
        let running = start(&dir, recorder.clone());

        wait_until(|| !backend.requests_matching("/push/stream").is_empty());
        backend
            .push_stream_actions
            .lock()
            .unwrap()
            .push_back(StreamAction::Revoked("PUSH_TOKEN_INVALID"));

        wait_until(|| recorder.last_state() == Some(PushAgentState::Revoked));
        let count = backend.requests_matching("/push/stream").len();
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(
            backend.requests_matching("/push/stream").len(),
            count,
            "no reconnect after event: revoked"
        );

        // Re-registration with a rotated token resumes streaming.
        *backend.push_token.lock().unwrap() = "ppd_rotated".to_string();
        backend.add_push(15, "2099-01-01T00:00:00Z");
        write_file(&dir, &base, "ppd_rotated");
        wait_until(|| recorder.shown_ids() == vec![15]);
        assert_eq!(recorder.last_state(), Some(PushAgentState::Running));
        running.stop();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn unshown_messages_stay_pending_and_hold_the_cursor_across_reconnects() {
        let backend = Backend::new();
        backend.add_push(1, "2099-01-01T00:00:00Z");
        backend.add_push(2, "2099-01-01T00:00:00Z");
        let base = serve(backend.clone());
        let dir = temp_dir("ppvpn-agent-test");
        write_file(&dir, &base, PUSH_TOKEN);
        let recorder = Arc::new(Recorder::default());
        recorder.refuse.lock().unwrap().insert(1);
        let running = start_custom(
            &dir,
            recorder.clone(),
            Duration::from_secs(5),
            Duration::from_millis(20),
            vec![Duration::from_millis(30)],
            MAX_SSE_FRAME_BYTES,
        );

        wait_until(|| acked(&backend) == vec![2]);
        // 1 is pending: the persisted cursor stays at 0.
        wait_until(|| cursor(&dir) == Some(0));
        assert_eq!(recorder.shown_ids(), vec![2]);

        // Force a reconnect while 1 is still pending: reconnects with after=0,
        // does not re-show 2, and delivers 3 once queued.
        backend
            .push_stream_actions
            .lock()
            .unwrap()
            .push_back(StreamAction::Close);
        wait_until(|| backend.requests_matching("/push/stream?after=0").len() >= 2);
        backend.add_push(3, "2099-01-01T00:00:00Z");
        wait_until(|| acked(&backend) == vec![2, 3]);
        assert_eq!(recorder.shown_ids(), vec![2, 3]);

        // The OS can show 1 now: retried in place and acked, advancing cursor to 3.
        recorder.refuse.lock().unwrap().clear();
        running.retry.notify_one();
        wait_until(|| acked(&backend) == vec![1, 2, 3]);
        wait_until(|| cursor(&dir) == Some(3));
        assert_eq!(recorder.shown_ids(), vec![2, 3, 1]);
        running.stop();
        let _ = std::fs::remove_dir_all(dir);
    }

    fn recorded(dir: &str) -> Vec<u64> {
        let raw = std::fs::read(crate::push_shown::shown_path(Path::new(dir))).unwrap_or_default();
        serde_json::from_slice::<Value>(&raw)
            .ok()
            .and_then(|file| {
                file["items"]
                    .as_array()
                    .map(|items| items.iter().filter_map(|i| i["id"].as_u64()).collect())
            })
            .unwrap_or_default()
    }

    #[test]
    fn only_shown_messages_are_recorded_for_clicks() {
        let backend = Backend::new();
        backend.add_push(1, "2099-01-01T00:00:00Z");
        backend.add_push_for_message(2, "2099-01-01T00:00:00Z", 4711);
        let base = serve(backend.clone());
        let dir = temp_dir("ppvpn-agent-test");
        write_file(&dir, &base, PUSH_TOKEN);
        let recorder = Arc::new(Recorder::default());
        recorder.refuse.lock().unwrap().insert(1);
        let running = start(&dir, recorder.clone());

        wait_until(|| acked(&backend) == vec![2]);
        assert_eq!(recorder.offered.lock().unwrap().first(), Some(&1));
        assert_eq!(recorded(&dir), vec![2], "the refused push is not recorded");
        let shown = crate::push_shown::find(Path::new(&dir), 2).unwrap();
        assert_eq!(shown, recorder.shown.lock().unwrap()[0]);
        assert_eq!(shown.message_id, Some(4711));
        assert_eq!(
            shown.deep_link.as_deref(),
            Some(format!("{base}/app/subscriptions/88").as_str())
        );
        assert_eq!(crate::push_shown::find(Path::new(&dir), 1), None);

        // Shown on retry while stream remains open: recorded then.
        recorder.refuse.lock().unwrap().clear();
        running.agent.retry_pending();
        wait_until(|| acked(&backend) == vec![1, 2]);
        assert_eq!(recorded(&dir), vec![2, 1]);
        assert_eq!(
            crate::push_shown::find(Path::new(&dir), 1)
                .unwrap()
                .message_id,
            None
        );
        running.stop();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_restart_resumes_below_an_unshown_message() {
        let backend = Backend::new();
        backend.add_push(1, "2099-01-01T00:00:00Z");
        backend.add_push(2, "2099-01-01T00:00:00Z");
        let base = serve(backend.clone());
        let dir = temp_dir("ppvpn-agent-test");
        write_file(&dir, &base, PUSH_TOKEN);

        let first = Arc::new(Recorder::default());
        first.refuse.lock().unwrap().insert(1);
        let running = start(&dir, first.clone());
        wait_until(|| acked(&backend) == vec![2] && cursor(&dir) == Some(0));
        running.stop();

        // A new agent resumes from 0 and gets 1 again (never skipped).
        let second = Arc::new(Recorder::default());
        let running = start(&dir, second.clone());
        wait_until(|| second.shown_ids() == vec![1]);
        wait_until(|| acked(&backend) == vec![1, 2]);
        assert!(backend.requests_matching("/push/stream?after=0").len() >= 2);
        running.stop();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_rejected_token_waits_for_the_file_to_change() {
        rejected_token_waits_for_the_file_to_change("ppd_revoked"); // 401
    }

    #[test]
    fn a_forbidden_token_is_revoked_too() {
        rejected_token_waits_for_the_file_to_change("ppd_forbidden"); // 403
    }

    fn rejected_token_waits_for_the_file_to_change(rejected: &str) {
        let backend = Backend::new();
        backend.add_push(7, "2099-01-01T00:00:00Z");
        let base = serve(backend.clone());
        let dir = temp_dir("ppvpn-agent-test");
        write_file(&dir, &base, rejected);
        let recorder = Arc::new(Recorder::default());
        let running = start(&dir, recorder.clone());

        wait_until(|| recorder.last_state() == Some(PushAgentState::Revoked));
        let streams = backend.requests_matching("/push/stream").len();
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(
            backend.requests_matching("/push/stream").len(),
            streams,
            "no stream attempts while revoked"
        );

        // The main app registered again and rewrote the file.
        write_file(&dir, &base, PUSH_TOKEN);
        wait_until(|| recorder.shown_ids() == vec![7]);
        assert_eq!(recorder.last_state(), Some(PushAgentState::Running));
        running.stop();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn no_file_is_idle_until_registration() {
        let backend = Backend::new();
        backend.add_push(3, "2099-01-01T00:00:00Z");
        let base = serve(backend.clone());
        let dir = temp_dir("ppvpn-agent-test");
        std::fs::create_dir_all(&dir).unwrap();
        let recorder = Arc::new(Recorder::default());
        let running = start(&dir, recorder.clone());

        wait_until(|| matches!(recorder.last_state(), Some(PushAgentState::Idle { .. })));
        assert!(backend.requests_matching("/push/").is_empty());
        // The heartbeat runs while idle too.
        wait_until(|| Path::new(&dir).join(HEARTBEAT_FILE).exists());

        write_file(&dir, &base, PUSH_TOKEN);
        wait_until(|| recorder.shown_ids() == vec![3]);
        running.stop();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn stop_interrupts_an_open_stream_and_backoff_promptly() {
        let backend = Backend::new();
        let base = serve(backend.clone());
        let dir = temp_dir("ppvpn-agent-test");
        write_file(&dir, &base, PUSH_TOKEN);
        let recorder = Arc::new(Recorder::default());
        let running = start(&dir, recorder.clone());
        wait_until(|| !backend.requests_matching("/push/stream").is_empty());
        std::thread::sleep(Duration::from_millis(50));
        let stream_stop = running.stop();
        assert!(
            stream_stop < Duration::from_millis(500),
            "stop during open stream took {stream_stop:?}"
        );

        // Also while sleeping in a 60 s rate-limit backoff.
        backend
            .push_stream_statuses
            .lock()
            .unwrap()
            .push_back("429 Too Many Requests");
        let running = start(&dir, Arc::new(Recorder::default()));
        wait_until(|| backend.requests_matching("/push/stream").len() >= 2);
        std::thread::sleep(Duration::from_millis(50));
        let backoff_stop = running.stop();
        assert!(
            backoff_stop < Duration::from_millis(500),
            "stop during backoff took {backoff_stop:?}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn messages_map_and_links_resolve() {
        let item = PushItem {
            id: 9,
            message_id: Some(4711),
            title: "t".into(),
            body: "b".into(),
            deep_link: "/app/orders/1".into(),
            severity: "important".into(),
            event_key: "order.paid".into(),
            created_at: "2026-09-29T12:00:00Z".into(),
        };
        let message = to_push_message(&item, "https://www.example.com/api/");
        assert_eq!(
            message.deep_link.as_deref(),
            Some("https://www.example.com/app/orders/1")
        );
        assert_eq!(message.category, MessageCategory::Order);
        assert_eq!(message.severity, MessageSeverity::Important);
        assert_eq!(message.message_id, Some(4711));
        let link = |deep_link: &str| {
            to_push_message(
                &PushItem {
                    deep_link: deep_link.into(),
                    ..item.clone()
                },
                "https://www.example.com",
            )
            .deep_link
        };
        assert_eq!(link(""), None);
        assert_eq!(link("javascript:alert(1)"), None);
        assert_eq!(
            link("https://example.com/x").as_deref(),
            Some("https://example.com/x")
        );
        let broadcast = to_push_message(
            &PushItem {
                event_key: "broadcast:12".into(),
                ..item.clone()
            },
            "https://x",
        );
        assert_eq!(broadcast.category, MessageCategory::Announcement);
    }

    #[test]
    fn cursor_rule_and_timestamps() {
        assert_eq!(safe_cursor([5, 3, 9], 20, 0), 2);
        assert_eq!(safe_cursor(Vec::<u64>::new(), 20, 4), 20);
        assert_eq!(safe_cursor(Vec::<u64>::new(), 0, 4), 4);
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339("2026-09-29T00:00:00Z"), Some(1_790_640_000));
        assert_eq!(
            parse_rfc3339("2026-09-29T08:00:00.123+08:00"),
            Some(1_790_640_000)
        );
        assert_eq!(parse_rfc3339("nonsense"), None);
    }
}
