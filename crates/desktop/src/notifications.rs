//! The inbox: backend messages listed on demand, marked read/unread, and the
//! unread badge in [`crate::ClientSnapshot::unread_notifications`], streamed
//! over `GET /api/v1/messages/unread-stream` (SSE) while signed in and in the
//! foreground.
//!
//! Failures of the unread stream or fallback refresh (network, a token that
//! still lacks the message scopes) are logged, never shown.

use std::sync::atomic::Ordering;
use std::time::Duration;

use ppvpn_account::sse::UnreadStreamItem;

use crate::api::ApiErrorExt;
use crate::api::{ApiError, Message};
use crate::errors::{ClientError, ErrorCode};
use crate::session::ClientRef;
use crate::{Client, InboxMessage, InboxPage, MessageCategory, MessageSeverity};

/// Connect and response-header deadline when opening `unread-stream`.
const CONNECT_TIMEOUT: Duration = if cfg!(test) {
    Duration::from_secs(2)
} else {
    Duration::from_secs(15)
};
/// Deadline for receiving the initial unread event after `200 text/event-stream`
/// headers arrive, so buffering proxies fail fast instead of stalling.
const FIRST_FRAME_TIMEOUT: Duration = if cfg!(test) {
    Duration::from_millis(180)
} else {
    Duration::from_secs(15)
};
/// Idle read deadline on an open SSE stream: comfortably above the server's
/// 45 s `: ping` heartbeat so a single delayed heartbeat does not drop it.
const STREAM_IDLE_TIMEOUT: Duration = if cfg!(test) {
    Duration::from_millis(300)
} else {
    Duration::from_secs(100)
};
/// Minimum healthy uptime after the first unread frame that resets reconnect
/// backoff (covers 60–120 s edge gateway rotations).
const STREAM_STABLE_AFTER: Duration = if cfg!(test) {
    Duration::from_millis(100)
} else {
    Duration::from_secs(30)
};
/// Consecutive unestablished SSE attempts before entering the low-frequency
/// `unread-count` fallback window.
const SSE_FALLBACK_THRESHOLD: u32 = 3;
/// Low-frequency fallback window between `unread-count` refreshes before
/// re-probing SSE (never degrades to 60 s polling).
const FALLBACK_POLL_INTERVAL: Duration = if cfg!(test) {
    Duration::from_millis(120)
} else {
    Duration::from_secs(5 * 60)
};
/// Quiet backoff when the token lacks message scopes (`403`).
const FORBIDDEN_BACKOFF: Duration = if cfg!(test) {
    Duration::from_millis(40)
} else {
    Duration::from_secs(60)
};
const BACKOFF_STEPS: [Duration; 5] = if cfg!(test) {
    [
        Duration::from_millis(20),
        Duration::from_millis(30),
        Duration::from_millis(40),
        Duration::from_millis(60),
        Duration::from_millis(80),
    ]
} else {
    [
        Duration::from_secs(1),
        Duration::from_secs(2),
        Duration::from_secs(5),
        Duration::from_secs(15),
        Duration::from_secs(60),
    ]
};

/// Scales `base` by `permille / 1000` (e.g. `800..=1200` for ±20% jitter),
/// clamped to `max`.
fn apply_jitter(base: Duration, max: Duration, permille: u64) -> Duration {
    let millis = (base.as_millis() as u64)
        .saturating_mul(permille)
        .saturating_div(1_000)
        .max(1);
    Duration::from_millis(millis).min(max.max(base))
}

fn next_backoff(step: &mut usize) -> Duration {
    let last = BACKOFF_STEPS.len().saturating_sub(1);
    let base = BACKOFF_STEPS[(*step).min(last)];
    let max = BACKOFF_STEPS[last];
    *step = (*step + 1).min(last);
    let bits = uuid::Uuid::new_v4().as_u128() as u64;
    let permille = 800 + (bits % 401);
    apply_jitter(base, max, permille)
}

/// Unread badge stream state of the signed-in session (reset with it).
#[derive(Default)]
pub(crate) struct NotificationState {
    pub(crate) task: Option<tokio::task::JoinHandle<()>>,
    // SSE frames, inbox loads and read actions can all refresh the same badge.
    started: u64,
    applied: u64,
    // Active local read/unread/read-all mutations; in-flight SSE frames are
    // ignored while a local mutation is running so stale frames cannot undo it.
    in_flight_mutations: usize,
}

impl NotificationState {
    pub(crate) fn reset(&mut self) {
        if let Some(task) = std::mem::take(self).task {
            task.abort();
        }
    }
}

struct MutationGuard<'a> {
    client: &'a Client,
    session: u64,
}

impl<'a> MutationGuard<'a> {
    fn enter(client: &'a Client, session: u64) -> Self {
        let mut state = client.session_state();
        if state.is_session(session) {
            state.notifications.in_flight_mutations =
                state.notifications.in_flight_mutations.saturating_add(1);
        }
        Self { client, session }
    }
}

impl Drop for MutationGuard<'_> {
    fn drop(&mut self) {
        let mut state = self.client.session_state();
        if state.is_session(self.session) {
            state.notifications.in_flight_mutations =
                state.notifications.in_flight_mutations.saturating_sub(1);
        }
    }
}

// ---------------------------------------------------------------------------
// Mapping
// ---------------------------------------------------------------------------

pub(crate) fn severity(value: &str) -> MessageSeverity {
    match value {
        "critical" => MessageSeverity::Critical,
        "important" => MessageSeverity::Important,
        "normal" => MessageSeverity::Normal,
        _ => MessageSeverity::Unspecified,
    }
}

/// Category from the backend message type and event key (first match wins).
pub(crate) fn category(kind: &str, event_key: &str) -> MessageCategory {
    match (kind, event_key) {
        (_, key) if key.starts_with("subscription.expire_reminder") => {
            MessageCategory::SubscriptionExpiring
        }
        (_, "subscription.expired" | "subscription.suspended" | "subscription.past_due") => {
            MessageCategory::SubscriptionExpired
        }
        ("invoice" | "wallet", _) | (_, "proxy.auto_renew_failed") => MessageCategory::Billing,
        ("order", _) => MessageCategory::Order,
        ("proxy", _) => MessageCategory::Route,
        ("broadcast" | "campaign" | "marketing", _) => MessageCategory::Announcement,
        (_, key) if key.starts_with("broadcast:") => MessageCategory::Announcement,
        _ => MessageCategory::Other,
    }
}

/// `deep_link` resolved against the site root of `api_base`; absolute
/// http(s) links are kept, anything else (or empty) is `None`.
pub(crate) fn absolute_link(api_base: &str, link: &str) -> Option<String> {
    let link = link.trim();
    if link.is_empty() {
        return None;
    }
    let mut base = reqwest::Url::parse(api_base.trim()).ok()?;
    base.set_path("/");
    base.set_query(None);
    base.set_fragment(None);
    let url = base.join(link).ok()?;
    matches!(url.scheme(), "http" | "https").then(|| url.to_string())
}

pub(crate) fn to_notification(message: Message, api_base: &str) -> InboxMessage {
    InboxMessage {
        id: message.id,
        title: message.title,
        content: message.content,
        category: category(&message.kind, &message.event_key),
        kind: message.kind,
        event_key: message.event_key,
        severity: severity(&message.severity),
        deep_link: absolute_link(api_base, &message.deep_link),
        push: message.push,
        read: message.is_read,
        created_at: message.created_at,
    }
}

/// A 403: the (old) token lacks the message scopes; quiet until it refreshes.
fn is_forbidden(error: &ClientError) -> bool {
    matches!(
        error,
        ClientError::Failed { code, detail }
            if matches!(code, ErrorCode::RequestRejected | ErrorCode::TeamDisabled)
                && detail.contains("-> HTTP 403")
    )
}

impl Client {
    /// Official-push hosts: stop background unread polling and refresh on resume.
    pub fn set_notification_foreground(&self, foreground: bool) {
        if !ppvpn_account::device::official_push(&self.config.platform) {
            return;
        }
        {
            // Serialize the flag and cancellation with sign-in's task install.
            let mut state = self.session_state();
            if self
                .notification_foreground
                .swap(foreground, Ordering::SeqCst)
                == foreground
            {
                return;
            }
            if !foreground {
                state.notifications.reset();
            }
        }
        if foreground {
            if let Ok(session) = self.current_session() {
                self.spawn_notification_loop(session);
            }
        }
    }
}

impl Client {
    /// Resets any active unread stream and restarts it when still in the foreground.
    pub(crate) fn restart_notification_loop(&self, session: u64) {
        {
            let mut state = self.session_state();
            if !state.is_session(session) {
                return;
            }
            state.notifications.reset();
        }
        if self.notification_foreground.load(Ordering::SeqCst) {
            self.spawn_notification_loop(session);
        }
    }

    /// Starts the foreground unread SSE stream loop of `session` (replacing any previous one).
    pub(crate) fn spawn_notification_loop(&self, session: u64) {
        let team_epoch = {
            let state = self.session_state();
            if !state.is_session(session) || !self.notification_foreground.load(Ordering::SeqCst) {
                return;
            }
            state.team_epoch
        };
        let weak = self.this.clone();
        let task = self.runtime.spawn(async move {
            let mut backoff_step = 0usize;
            let mut unestablished_sse = 0u32;
            let mut fallback_mode = false;
            loop {
                let Some(client) = ClientRef::upgrade(&weak) else {
                    return;
                };
                if !client.notification_loop_active(session, team_epoch) {
                    return;
                }

                if fallback_mode {
                    match client.refresh_unread(session).await {
                        Ok(()) => {}
                        Err(ClientError::NotSignedIn) => return,
                        Err(error) if is_forbidden(&error) => {
                            tracing::info!(
                                "unread fallback not permitted yet (token scope): {error}"
                            );
                        }
                        Err(error) => tracing::info!("unread fallback refresh failed: {error}"),
                    }
                    tokio::time::sleep(FALLBACK_POLL_INTERVAL).await;
                    fallback_mode = false;
                    unestablished_sse = 0;
                    backoff_step = 0;
                    continue;
                }

                let opened = client.open_unread_stream(session).await;

                let mut stream = match opened {
                    Ok(stream) => stream,
                    Err(ClientError::NotSignedIn) => return,
                    Err(error) if is_forbidden(&error) => {
                        tracing::info!("unread stream not permitted yet (token scope): {error}");
                        tokio::time::sleep(FORBIDDEN_BACKOFF).await;
                        continue;
                    }
                    Err(error) => {
                        tracing::info!("unread stream open failed: {error}");
                        unestablished_sse = unestablished_sse.saturating_add(1);
                        if unestablished_sse >= SSE_FALLBACK_THRESHOLD {
                            tracing::info!(
                                "unread stream unavailable after {unestablished_sse} attempts; entering low-frequency fallback"
                            );
                            fallback_mode = true;
                            continue;
                        }
                        tokio::time::sleep(next_backoff(&mut backoff_step)).await;
                        continue;
                    }
                };

                let mut established = false;
                let mut established_at: Option<tokio::time::Instant> = None;
                loop {
                    if !client.notification_loop_active(session, team_epoch) {
                        return;
                    }
                    let timeout = if established {
                        STREAM_IDLE_TIMEOUT
                    } else {
                        FIRST_FRAME_TIMEOUT
                    };
                    match stream.next_item(timeout).await {
                        Ok(Some(UnreadStreamItem::Unread(event))) => {
                            if !established {
                                established = true;
                                established_at = Some(tokio::time::Instant::now());
                                unestablished_sse = 0;
                            }
                            backoff_step = 0;
                            client.apply_stream_unread(session, team_epoch, event.total);
                        }
                        Ok(Some(UnreadStreamItem::Heartbeat)) => {
                            if established {
                                backoff_step = 0;
                            }
                        }
                        Ok(None) => {
                            if !established {
                                unestablished_sse = unestablished_sse.saturating_add(1);
                            } else if established_at
                                .is_some_and(|since| since.elapsed() >= STREAM_STABLE_AFTER)
                            {
                                backoff_step = 0;
                            }
                            tracing::info!("unread stream closed by server; reconnecting");
                            break;
                        }
                        Err(error) => {
                            if !established {
                                unestablished_sse = unestablished_sse.saturating_add(1);
                            } else if established_at
                                .is_some_and(|since| since.elapsed() >= STREAM_STABLE_AFTER)
                            {
                                backoff_step = 0;
                            }
                            tracing::info!("unread stream ended: {error}");
                            break;
                        }
                    }
                }

                if !established && unestablished_sse >= SSE_FALLBACK_THRESHOLD {
                    tracing::info!(
                        "unread stream failed to establish after {unestablished_sse} attempts; entering low-frequency fallback"
                    );
                    fallback_mode = true;
                    continue;
                }
                tokio::time::sleep(next_backoff(&mut backoff_step)).await;
            }
        });
        let mut state = self.session_state();
        if state.is_session(session)
            && state.team_epoch == team_epoch
            && self.notification_foreground.load(Ordering::SeqCst)
        {
            if let Some(previous) = state.notifications.task.replace(task) {
                previous.abort();
            }
        } else {
            task.abort();
        }
    }

    async fn open_unread_stream(
        &self,
        session: u64,
    ) -> Result<ppvpn_account::sse::UnreadStream, ClientError> {
        self.bearer(
            session,
            |token| async move {
                self.auth
                    .api()
                    .open_unread_stream(&token, CONNECT_TIMEOUT)
                    .await
            },
            ApiError::into_client_error,
        )
        .await
    }

    fn notification_loop_active(&self, session: u64, team_epoch: u64) -> bool {
        if self.is_shut_down() || !self.notification_foreground.load(Ordering::SeqCst) {
            return false;
        }
        let state = self.session_state();
        state.is_session(session) && state.team_epoch == team_epoch
    }

    fn apply_stream_unread(&self, session: u64, team_epoch: u64, count: u64) {
        let count = u32::try_from(count).unwrap_or(u32::MAX);
        self.update_session(session, |state, snapshot| {
            if state.team_epoch != team_epoch
                || state.notifications.in_flight_mutations > 0
                || !self.notification_foreground.load(Ordering::SeqCst)
            {
                return false;
            }
            state.notifications.started += 1;
            state.notifications.applied = state.notifications.started;
            snapshot.unread_notifications = count;
            true
        });
    }

    async fn refresh_unread(&self, session: u64) -> Result<(), ClientError> {
        let request = {
            let mut state = self.session_state();
            if !state.is_session(session) {
                return Err(ClientError::NotSignedIn);
            }
            state.notifications.started += 1;
            state.notifications.started
        };
        let count = self
            .bearer(
                session,
                |token| async move { self.auth.api().unread_count(&token).await },
                ApiError::into_client_error,
            )
            .await?;
        let count = u32::try_from(count).unwrap_or(u32::MAX);
        self.update_session(session, |state, snapshot| {
            // Only a newer successful refresh supersedes an outstanding reply.
            if request <= state.notifications.applied {
                return false;
            }
            state.notifications.applied = request;
            snapshot.unread_notifications = count;
            true
        });
        Ok(())
    }

    // --- user actions ------------------------------------------------------------

    pub(crate) async fn list_notifications(
        &self,
        page: u32,
        page_size: u32,
    ) -> Result<InboxPage, ClientError> {
        let session = self.current_session()?;
        let (page, page_size) = (page.max(1), page_size.clamp(1, 100));
        let listed = self
            .bearer(
                session,
                |token| async move { self.auth.api().messages(&token, page, page_size).await },
                ApiError::into_client_error,
            )
            .await
            .map_err(|error| self.report(error))?;
        let _ = self.refresh_unread(session).await;
        Ok(InboxPage {
            items: listed
                .items
                .into_iter()
                .map(|message| to_notification(message, &self.config.api_base))
                .collect(),
            total: u32::try_from(listed.total).unwrap_or(u32::MAX),
        })
    }

    pub(crate) async fn read_notification(&self, id: u64) -> Result<(), ClientError> {
        let session = self.current_session()?;
        let _guard = MutationGuard::enter(self, session);
        self.bearer(
            session,
            |token| async move { self.auth.api().mark_message_read(&token, id).await },
            ApiError::into_client_error,
        )
        .await
        .map_err(|error| self.report(error))?;
        let _ = self.refresh_unread(session).await;
        Ok(())
    }

    pub(crate) async fn unread_notification(&self, id: u64) -> Result<(), ClientError> {
        let session = self.current_session()?;
        let _guard = MutationGuard::enter(self, session);
        self.bearer(
            session,
            |token| async move { self.auth.api().mark_message_unread(&token, id).await },
            ApiError::into_client_error,
        )
        .await
        .map_err(|error| self.report(error))?;
        let _ = self.refresh_unread(session).await;
        Ok(())
    }

    /// Marks every message up to the newest one as read.
    pub(crate) async fn read_all_notifications(&self) -> Result<(), ClientError> {
        let session = self.current_session()?;
        let _guard = MutationGuard::enter(self, session);
        let newest = self
            .bearer(
                session,
                |token| async move { self.auth.api().messages(&token, 1, 1).await },
                ApiError::into_client_error,
            )
            .await
            .map_err(|error| self.report(error))?
            .items
            .first()
            .map(|message| message.id);
        if let Some(up_to) = newest {
            self.bearer(
                session,
                |token| async move { self.auth.api().mark_all_messages_read(&token, up_to).await },
                ApiError::into_client_error,
            )
            .await
            .map_err(|error| self.report(error))?;
        }
        let _ = self.refresh_unread(session).await;
        Ok(())
    }

    pub(crate) async fn get_notification_by_delivery(
        &self,
        delivery_id: &str,
    ) -> Result<Option<InboxMessage>, ClientError> {
        let delivery_id = delivery_id.trim();
        if !ppvpn_account::device::valid_apple_delivery_id(delivery_id) {
            return Ok(None);
        }
        let session = self.current_session()?;
        let epoch = self.session_state().team_epoch;
        let found = self
            .bearer(
                session,
                |token| async move {
                    self.auth
                        .api()
                        .message_by_delivery(&token, delivery_id)
                        .await
                },
                ApiError::into_client_error,
            )
            .await?;
        if !self.session_is(session) || self.session_state().team_epoch != epoch {
            return Err(ClientError::Cancelled);
        }
        Ok(found.map(|message| to_notification(message, &self.config.api_base)))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use super::*;
    use crate::auth::test_support::MemoryPlatform;
    use crate::cores::test_support::{FakeLauncher, NoService};
    use crate::test_backend::{
        serve, temp_dir, wait_until, Backend, UnreadStreamAction, UnreadStreamScript,
    };
    use crate::{
        AuthState, ClientConfig, ClientListener, ClientSnapshot, ProbeResult, TrafficSample,
    };

    #[derive(Default)]
    struct Recorder;

    impl ClientListener for Recorder {
        fn on_snapshot(&self, _: ClientSnapshot) {}
        fn on_probe_result(&self, _: ProbeResult) {}
        fn on_traffic(&self, _: TrafficSample) {}
    }

    fn client(base: &str, data_dir: &str) -> Arc<Client> {
        client_for_platform(base, data_dir, "macos")
    }

    fn client_for_platform(base: &str, data_dir: &str, platform: &str) -> Arc<Client> {
        Client::with_parts(
            ClientConfig {
                api_base: base.to_string(),
                data_dir: data_dir.to_string(),
                log_dir: data_dir.to_string(),
                platform: platform.into(),
                app_version: "0.0.0-test".into(),
            },
            MemoryPlatform::with_blob(r#"{"version":1,"active_refresh":"jyr_old"}"#),
            Arc::new(Recorder),
            Arc::new(NoService),
            FakeLauncher::new(),
            Arc::new(crate::sysproxy::tests::FakeWriter::default()),
        )
    }

    fn block_on<T>(future: impl std::future::Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    #[test]
    fn phone_badge_poll_stops_in_background_and_refreshes_on_resume() {
        for platform in ["ios", "android", "macos", "windows"] {
            let backend = Backend::new();
            *backend.unread.lock().unwrap() = 3;
            let base = serve(backend.clone());
            let dir = temp_dir("ppvpn-phone-badge-test");
            let client = client_for_platform(&base, &dir, platform);
            wait_until(|| client.snapshot().unread_notifications == 3);
            wait_until(|| backend.unread_stream_open.load(Ordering::SeqCst) == 1);

            client.set_notification_foreground(false);
            assert!(client.session_state().notifications.task.is_none());
            wait_until(|| backend.unread_stream_open.load(Ordering::SeqCst) == 0);
            let stream_reqs = backend.requests_matching("/messages/unread-stream").len();
            let count_reqs = backend.requests_matching("/messages/unread-count").len();
            *backend.unread.lock().unwrap() = 7;
            std::thread::sleep(Duration::from_millis(120));
            assert_eq!(
                backend.requests_matching("/messages/unread-stream").len(),
                stream_reqs
            );
            assert_eq!(
                backend.requests_matching("/messages/unread-count").len(),
                count_reqs
            );
            assert_eq!(client.snapshot().unread_notifications, 3);
            // Sign-in cannot restart a background app's stream either.
            client.spawn_notification_loop(client.current_session().unwrap());
            assert!(client.session_state().notifications.task.is_none());

            client.set_notification_foreground(true);
            wait_until(|| client.snapshot().unread_notifications == 7);
            block_on(client.logout()).unwrap();
            wait_until(|| backend.unread_stream_open.load(Ordering::SeqCst) == 0);
            client.set_notification_foreground(false);
            client.set_notification_foreground(true);
            assert!(client.session_state().notifications.task.is_none());
            client.shutdown();
            std::fs::remove_dir_all(&dir).ok();
        }
    }

    #[test]
    fn desktop_badge_poll_does_not_follow_mobile_lifecycle() {
        let backend = Backend::new();
        let base = serve(backend.clone());
        let dir = temp_dir("ppvpn-desktop-badge-test");
        let client = client_for_platform(&base, &dir, "linux");
        wait_until(|| matches!(client.snapshot().auth, AuthState::SignedIn));
        client.set_notification_foreground(false);
        *backend.unread.lock().unwrap() = 9;
        wait_until(|| client.snapshot().unread_notifications == 9);
        client.shutdown();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn delivery_lookup_resolves_authorized_message_and_ignores_missing_or_invalid_ids() {
        let backend = Backend::new();
        backend.add_message(42);
        backend
            .deliveries
            .lock()
            .unwrap()
            .insert("push:77".into(), 42);
        let base = serve(backend.clone());
        let dir = temp_dir("ppvpn-delivery-test");
        let client = client_for_platform(&base, &dir, "ios");
        wait_until(|| matches!(client.snapshot().auth, AuthState::SignedIn));

        let resolved = block_on(client.notification_by_delivery("push:77".into()))
            .unwrap()
            .expect("authorized message");
        assert_eq!(resolved.id, 42);
        assert_eq!(resolved.title, "t42");
        assert_eq!(
            backend.requests_matching("/messages/deliveries/"),
            vec!["GET /api/v1/messages/deliveries/push:77"]
        );

        assert!(block_on(client.notification_by_delivery("push:999".into()))
            .unwrap()
            .is_none());
        // Invalid delivery IDs are rejected locally without network calls.
        let count_before = backend.requests_matching("/messages/deliveries/").len();
        assert!(
            block_on(client.notification_by_delivery("push:1/../../users/me".into()))
                .unwrap()
                .is_none()
        );
        assert_eq!(
            backend.requests_matching("/messages/deliveries/").len(),
            count_before
        );

        client.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn badge_list_and_read_state() {
        let backend = Backend::new();
        for id in 5..=8 {
            backend.add_message(id);
        }
        *backend.unread.lock().unwrap() = 3;
        let base = serve(backend.clone());
        let dir = temp_dir("ppvpn-inbox-test");
        let client = client(&base, &dir);

        wait_until(|| client.snapshot().unread_notifications == 3);
        assert!(matches!(client.snapshot().auth, AuthState::SignedIn));
        // The badge is polled; updates are never followed (no pop-ups here).
        *backend.unread.lock().unwrap() = 4;
        wait_until(|| client.snapshot().unread_notifications == 4);
        assert!(backend.requests_matching("/messages/updates").is_empty());

        let page = block_on(client.notifications(1, 2)).unwrap();
        assert_eq!(page.total, 4);
        assert_eq!(
            page.items.iter().map(|n| n.id).collect::<Vec<_>>(),
            vec![8, 7]
        );
        let first = &page.items[0];
        assert_eq!(first.severity, MessageSeverity::Important);
        assert_eq!(first.category, MessageCategory::SubscriptionExpiring);
        assert_eq!(
            first.deep_link.as_deref(),
            Some(format!("{base}/app/subscriptions/88").as_str())
        );

        block_on(client.mark_notification_unread(6)).unwrap();
        assert_eq!(
            backend.requests_matching("/6/unread"),
            vec!["PUT /api/v1/messages/6/unread"]
        );
        block_on(client.mark_notification_read(6)).unwrap();
        assert_eq!(
            backend.requests_matching("/6/read"),
            vec!["PUT /api/v1/messages/6/read"]
        );
        // read-all goes up to the newest message.
        block_on(client.mark_all_notifications_read()).unwrap();
        assert_eq!(
            backend.requests_matching("read-all"),
            vec!["PUT /api/v1/messages/read-all?up_to_id=8"]
        );
        assert!(client.snapshot().last_error.is_none());

        block_on(client.logout()).unwrap();
        assert_eq!(client.snapshot().unread_notifications, 0);
        client.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_late_poll_cannot_undo_a_read_or_unread_badge_refresh() {
        let backend = Backend::new();
        backend.add_message(6);
        *backend.unread.lock().unwrap() = 1;
        let base = serve(backend.clone());
        let dir = temp_dir("ppvpn-badge-test");
        let client = client(&base, &dir);
        wait_until(|| client.snapshot().unread_notifications == 1);

        // Drive the same poll explicitly so a timer tick cannot mask a stale reply.
        let task = client.session_state().notifications.task.take().unwrap();
        task.abort();
        let _ = block_on(task);
        let session = client.current_session().unwrap();
        let hold_poll = || {
            let (release, gate) = std::sync::mpsc::channel();
            *backend.unread_gate.lock().unwrap() = Some(gate);
            let polling = client.clone();
            let poll = std::thread::spawn(move || block_on(polling.refresh_unread(session)));
            wait_until(|| backend.unread_gate.lock().unwrap().is_none());
            move || {
                release.send(()).unwrap();
                poll.join().unwrap().unwrap();
            }
        };

        for count in [0_u32, 1] {
            let resume = hold_poll();
            // The old reply is already captured. Complete the user action first.
            *backend.unread.lock().unwrap() = u64::from(count);
            if count == 0 {
                block_on(client.mark_all_notifications_read()).unwrap();
            } else {
                block_on(client.mark_notification_unread(6)).unwrap();
            }
            assert_eq!(client.snapshot().unread_notifications, count);
            resume();
            assert_eq!(client.snapshot().unread_notifications, count);
        }

        // A newer request with no count must not discard a useful reply.
        *backend.unread.lock().unwrap() = 2;
        let resume = hold_poll();
        *backend.forbidden.lock().unwrap() = true;
        assert!(block_on(client.refresh_unread(session)).is_err());
        resume();
        assert_eq!(client.snapshot().unread_notifications, 2);
        client.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn forbidden_badge_poll_is_quiet() {
        let backend = Backend::new();
        *backend.forbidden.lock().unwrap() = true;
        let base = serve(backend.clone());
        let dir = temp_dir("ppvpn-inbox-test");
        let client = client(&base, &dir);
        wait_until(|| backend.requests_matching("/unread-stream").len() >= 3);
        let snapshot = client.snapshot();
        assert!(matches!(snapshot.auth, AuthState::SignedIn));
        assert!(snapshot.last_error.is_none(), "{:?}", snapshot.last_error);
        std::thread::sleep(Duration::from_millis(10));
        client.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sse_ping_keeps_stream_alive_and_idle_timeout_reconnects() {
        let backend = Backend::new();
        let (release_keepalive, wait_keepalive) = std::sync::mpsc::channel();
        {
            let mut scripts = backend.unread_stream_scripts.lock().unwrap();
            // First stream: initial frame, three pings spaced under STREAM_IDLE_TIMEOUT
            // totaling > STREAM_IDLE_TIMEOUT (proves : ping refreshes idle deadline),
            // then goes silent longer than STREAM_IDLE_TIMEOUT to trigger reconnect.
            scripts.push_back(UnreadStreamScript::Frames(vec![
                UnreadStreamAction::SendRaw(
                    "event: unread\ndata: {\"total\":2,\"ticket\":1,\"unknown\":9}\n\n".into(),
                ),
                UnreadStreamAction::Sleep(Duration::from_millis(140)),
                UnreadStreamAction::SendRaw(": ping\n\n".into()),
                UnreadStreamAction::Sleep(Duration::from_millis(140)),
                UnreadStreamAction::SendRaw(": ping\n\n".into()),
                UnreadStreamAction::Sleep(Duration::from_millis(140)),
                UnreadStreamAction::SendRaw(
                    "event: unread\ndata: {\"total\":5,\"ticket\":2}\n\n".into(),
                ),
                // Stay silent until test releases, exceeding STREAM_IDLE_TIMEOUT (300 ms).
                UnreadStreamAction::Wait(wait_keepalive),
            ]));
            // Second stream after idle-timeout reconnect.
            scripts.push_back(UnreadStreamScript::Frames(vec![
                UnreadStreamAction::SendRaw(
                    "event: unread\ndata: {\"total\":9,\"ticket\":0}\n\n".into(),
                ),
                UnreadStreamAction::Close,
            ]));
        }
        let base = serve(backend.clone());
        let dir = temp_dir("ppvpn-sse-ping-test");
        let client = client(&base, &dir);

        wait_until(|| client.snapshot().unread_notifications == 5);
        // Still on the very first SSE connection across >420 ms of pings.
        assert_eq!(
            backend.requests_matching("/messages/unread-stream").len(),
            1
        );

        // Now silent past STREAM_IDLE_TIMEOUT -> client must reconnect and see total=9.
        wait_until(|| client.snapshot().unread_notifications == 9);
        assert!(backend.requests_matching("/messages/unread-stream").len() >= 2);

        let _ = release_keepalive.send(());
        client.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sse_401_refreshes_access_token_and_retries_once() {
        let backend = Backend::new();
        backend
            .unread_stream_scripts
            .lock()
            .unwrap()
            .push_back(UnreadStreamScript::Status(
                "401 Unauthorized",
                r#"{"code":"UNAUTHORIZED"}"#.into(),
            ));
        *backend.unread.lock().unwrap() = 6;
        let base = serve(backend.clone());
        let dir = temp_dir("ppvpn-sse-401-test");
        let client = client(&base, &dir);

        wait_until(|| client.snapshot().unread_notifications == 6);
        // Initial restore refresh + 401 retry refresh.
        assert!(
            backend
                .requests_matching("/auth/device/refresh/commit")
                .len()
                >= 2
        );
        assert!(backend.requests_matching("/messages/unread-stream").len() >= 2);

        client.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sse_503_backs_off_and_falls_back_to_low_frequency_unread_count() {
        let backend = Backend::new();
        {
            let mut scripts = backend.unread_stream_scripts.lock().unwrap();
            for _ in 0..SSE_FALLBACK_THRESHOLD {
                scripts.push_back(UnreadStreamScript::Status(
                    "503 Service Unavailable",
                    r#"{"code":"SERVICE_UNAVAILABLE"}"#.into(),
                ));
            }
        }
        *backend.unread.lock().unwrap() = 4;
        let base = serve(backend.clone());
        let dir = temp_dir("ppvpn-sse-503-test");
        let client = client(&base, &dir);

        // After 3 unestablished SSE attempts, client enters fallback and fetches unread-count.
        wait_until(|| client.snapshot().unread_notifications == 4);
        assert!(
            backend.requests_matching("/messages/unread-stream").len()
                >= SSE_FALLBACK_THRESHOLD as usize
        );
        assert_eq!(backend.requests_matching("/messages/unread-count").len(), 1);
        // After the fallback window elapses, it re-probes SSE and receives live updates.
        *backend.unread.lock().unwrap() = 8;
        wait_until(|| client.snapshot().unread_notifications == 8);
        assert!(
            backend.requests_matching("/messages/unread-stream").len()
                > SSE_FALLBACK_THRESHOLD as usize
        );

        client.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn team_switch_restarts_unread_stream() {
        let backend = Backend::new();
        *backend.unread.lock().unwrap() = 2;
        let base = serve(backend.clone());
        let dir = temp_dir("ppvpn-sse-team-test");
        let client = client(&base, &dir);

        wait_until(|| client.snapshot().unread_notifications == 2);
        let streams_before = backend.requests_matching("/messages/unread-stream").len();

        *backend.unread.lock().unwrap() = 11;
        *backend.switch_team.lock().unwrap() = Some(serde_json::json!({
            "id": "t2",
            "name": "Team 2",
            "is_personal": false,
            "token": crate::auth::test_support::jwt(r#"{"aud":["ppvpn"]}"#),
        }));
        let _ = block_on(client.switch_team("t2".into()));

        wait_until(|| backend.requests_matching("/messages/unread-stream").len() > streams_before);
        wait_until(|| client.snapshot().unread_notifications == 11);

        client.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn in_flight_local_read_mutation_ignores_stale_sse_frame() {
        let backend = Backend::new();
        backend.add_message(6);
        let (send_stale, wait_stale) = std::sync::mpsc::channel();
        let (hold_done, wait_done) = std::sync::mpsc::channel();
        backend
            .unread_stream_scripts
            .lock()
            .unwrap()
            .push_back(UnreadStreamScript::Frames(vec![
                UnreadStreamAction::SendRaw(
                    "event: unread\ndata: {\"total\":3,\"ticket\":0}\n\n".into(),
                ),
                UnreadStreamAction::Wait(wait_stale),
                UnreadStreamAction::SendRaw(
                    "event: unread\ndata: {\"total\":3,\"ticket\":0}\n\n".into(),
                ),
                UnreadStreamAction::Wait(wait_done),
            ]));
        let base = serve(backend.clone());
        let dir = temp_dir("ppvpn-sse-mutation-race-test");
        let client = client(&base, &dir);
        wait_until(|| client.snapshot().unread_notifications == 3);

        // Hold the post-mutation unread-count refresh so MutationGuard stays active
        // while a stale SSE frame arrives.
        let (release_unread, gate_unread) = std::sync::mpsc::channel();
        *backend.unread_gate.lock().unwrap() = Some(gate_unread);
        *backend.unread.lock().unwrap() = 2;

        let mutating = client.clone();
        let handle =
            std::thread::spawn(move || block_on(mutating.mark_notification_read(6)).unwrap());
        wait_until(|| backend.unread_gate.lock().unwrap().is_none());

        // Deliver a stale SSE frame (total=3) while local read is still in flight.
        send_stale.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(40));

        // Complete the local read refresh (total=2); stale frame must not overwrite it.
        release_unread.send(()).unwrap();
        handle.join().unwrap();
        assert_eq!(client.snapshot().unread_notifications, 2);

        let _ = hold_done.send(());
        client.shutdown();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn categories_follow_type_and_event_key() {
        use MessageCategory::*;
        for (kind, event_key, expected) in [
            (
                "subscription",
                "subscription.expire_reminder_3d",
                SubscriptionExpiring,
            ),
            (
                "subscription",
                "subscription.expire_reminder_1d",
                SubscriptionExpiring,
            ),
            ("subscription", "subscription.expired", SubscriptionExpired),
            (
                "subscription",
                "subscription.suspended",
                SubscriptionExpired,
            ),
            ("subscription", "subscription.past_due", SubscriptionExpired),
            ("subscription", "subscription.renewed", Other),
            ("invoice", "invoice.issued", Billing),
            ("wallet", "wallet.topup_succeeded", Billing),
            ("proxy", "proxy.auto_renew_failed", Billing),
            ("order", "order.paid", Order),
            ("proxy", "proxy.chain_unhealthy", Route),
            ("broadcast", "broadcast:42", Announcement),
            ("campaign", "", Announcement),
            ("marketing", "", Announcement),
            ("", "broadcast:7", Announcement),
            ("ticket", "ticket.replied", Other),
            ("identity", "identity.verified", Other),
            ("", "", Other),
        ] {
            assert_eq!(category(kind, event_key), expected, "{kind} / {event_key}");
        }
    }

    #[test]
    fn deep_links_become_absolute_against_the_site_root() {
        let base = "https://www.example.com/api/prefix/";
        assert_eq!(
            absolute_link(base, "/app/subscriptions/88").as_deref(),
            Some("https://www.example.com/app/subscriptions/88")
        );
        assert_eq!(
            absolute_link(base, "https://example.com/x").as_deref(),
            Some("https://example.com/x")
        );
        assert_eq!(absolute_link(base, "  "), None);
        assert_eq!(absolute_link(base, "javascript:alert(1)"), None);
        assert_eq!(severity(""), MessageSeverity::Unspecified);
        assert_eq!(severity("critical"), MessageSeverity::Critical);
    }
}
