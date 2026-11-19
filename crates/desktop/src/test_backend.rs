//! Path-routed mock backend for tests that need several endpoints at once:
//! sign-in restore, account, messages, device registration, the push queue
//! and the health route. Keeps request lines (with query) for assertions.

// Shared by several test modules; not every helper is used by each.
#![allow(dead_code)]

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::auth::test_support::token_set;

pub(crate) const PUSH_TOKEN: &str = "ppd_test_token";

/// Scripted action injected into the active `GET /api/v1/push/stream` socket.
pub(crate) enum StreamAction {
    Raw(Vec<u8>),
    Revoked(&'static str),
    Close,
}

#[derive(Clone, Debug)]
pub(crate) struct MockAppleInstallation {
    pub(crate) secret: String,
    pub(crate) platform: String,
    pub(crate) bundle_id: String,
    pub(crate) environment: String,
    pub(crate) binding_id: Option<String>,
    pub(crate) registration_id: Option<String>,
    pub(crate) user_id: Option<String>,
    pub(crate) session_id: Option<String>,
    pub(crate) closed: bool,
    pub(crate) token: Option<String>,
}

#[derive(Default)]
pub(crate) struct Backend {
    pub(crate) messages: Mutex<Vec<Value>>,
    pub(crate) deliveries: Mutex<HashMap<String, u64>>,
    /// Answer every message endpoint with 403 (old token scope).
    pub(crate) forbidden: Mutex<bool>,
    pub(crate) requests: Mutex<Vec<String>>,
    pub(crate) unread: Mutex<u64>,
    /// Hold the next unread reply after capturing its count.
    pub(crate) unread_gate: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    /// Push queue: items not yet acked are delivered.
    pub(crate) push_items: Mutex<Vec<Value>>,
    pub(crate) acked: Mutex<Vec<u64>>,
    /// The push token the queue accepts (401 otherwise).
    pub(crate) push_token: Mutex<String>,
    /// Request heads (lower-cased) of `GET /api/v1/push/stream`.
    pub(crate) push_stream_heads: Mutex<Vec<String>>,
    /// Optional non-200 HTTP statuses popped in order for `/api/v1/push/stream`.
    pub(crate) push_stream_statuses: Mutex<VecDeque<&'static str>>,
    /// Scripted SSE frames or disconnects sent on the active stream.
    pub(crate) push_stream_actions: Mutex<VecDeque<StreamAction>>,
    /// Optional `: ping` interval on `/api/v1/push/stream` (`None` disables pings).
    pub(crate) push_stream_ping: Mutex<Option<Duration>>,
    /// Format `event: push` payloads across multiple `data:` lines.
    pub(crate) push_stream_multiline: AtomicBool,
    /// Send `200 text/event-stream` headers and withhold `: connected` (proxy buffering).
    pub(crate) push_stream_buffer_body: AtomicBool,
    /// Maximum `wait` accepted by `GET /api/v1/push/pull` (`90` new, `25` legacy).
    pub(crate) push_pull_max_wait: Mutex<u64>,
    /// Optional cap on how long `GET /api/v1/push/pull` actually blocks in tests.
    pub(crate) push_pull_hold_cap: Mutex<Option<Duration>>,
    /// Optional team list.
    pub(crate) teams: Mutex<Option<Value>>,
    /// Hold the next scripted reply after copying its contents.
    pub(crate) teams_gate: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    /// One-shot reply to a team switch.
    pub(crate) switch_team: Mutex<Option<Value>>,
    /// Status for `POST /devices/register` (e.g. 403 before the scope).
    pub(crate) register_status: Mutex<Option<&'static str>>,
    /// Bodies of `POST /devices/register` and `/devices/unregister`.
    pub(crate) device_bodies: Mutex<Vec<Value>>,
    /// Hold the next device removal response until the test releases it.
    pub(crate) unregister_gate: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    /// Refuse device removal, including a captured access token rejected at logout.
    pub(crate) unregister_status: Mutex<Option<&'static str>>,
    /// The refresh credential issued by a test's new login; none answers 404.
    pub(crate) activation_refresh: Mutex<Option<String>>,
    /// Hold the next session revoke response until the test releases it.
    pub(crate) revoke_gate: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    /// Credentials whose revoke handlers completed, including after client cancellation.
    pub(crate) revoked_refreshes: Mutex<Vec<String>>,
    /// Answer of `GET /devices/apple/config`.
    pub(crate) apple_config: Mutex<Value>,
    /// Stateful per-installation CAS records for `/devices/apple/*`.
    pub(crate) apple_installations: Mutex<HashMap<String, MockAppleInstallation>>,
    /// Recorded `("<METHOD> <path>", body)` of `/devices/apple/*` mutations.
    pub(crate) apple_bodies: Mutex<Vec<(String, Value)>>,
    /// One-shot `(path_fragment, status_line, problem_code)` overrides.
    pub(crate) apple_next_errors: Mutex<VecDeque<(&'static str, &'static str, &'static str)>>,
    /// Pause one Apple registration for `token` after recording its body.
    pub(crate) apple_register_gates: Mutex<HashMap<String, Arc<Barrier>>>,
    pub(crate) apple_user_id: Mutex<String>,
    pub(crate) apple_session_id: Mutex<String>,
    /// Request heads (lower-cased) of `GET /api/v1/health`.
    pub(crate) health_heads: Mutex<Vec<String>>,
    /// Body of `GET /api/v1/me/proxy-profile`; none answers 404
    /// `SUBSCRIPTION_NOT_FOUND`.
    pub(crate) profile: Mutex<Option<String>>,
    /// Return a temporary server error for profile downloads.
    pub(crate) profile_unavailable: Mutex<bool>,
    /// Hold the next profile reply after it has been selected.
    pub(crate) profile_gate: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
}

impl Backend {
    pub(crate) fn new() -> Arc<Self> {
        let backend = Self::default();
        *backend.push_token.lock().unwrap() = PUSH_TOKEN.to_string();
        *backend.push_stream_ping.lock().unwrap() = Some(Duration::from_secs(45));
        *backend.push_pull_max_wait.lock().unwrap() = 90;
        *backend.apple_config.lock().unwrap() = json!({
            "configured": true,
            "bundle_id_ios": "com.peakpassvpn.ppvpn",
            "bundle_id_macos": "com.peakpassvpn.ppvpn.desktop",
            "environments": ["sandbox", "production"],
        });
        *backend.apple_user_id.lock().unwrap() = "u7".to_string();
        *backend.apple_session_id.lock().unwrap() = "sid-1".to_string();
        Arc::new(backend)
    }

    fn scripted_teams(&self) -> Option<String> {
        let teams = self.teams.lock().unwrap().clone()?;
        let gate = self.teams_gate.lock().unwrap().take();
        if let Some(gate) = gate {
            let _ = gate.recv_timeout(Duration::from_secs(15));
        }
        Some(teams.to_string())
    }

    fn take_apple_error(&self, path: &str) -> Option<(&'static str, String)> {
        let mut queue = self.apple_next_errors.lock().unwrap();
        let index = queue
            .iter()
            .position(|(needle, _, _)| path.contains(needle))?;
        let (_, status, code) = queue.remove(index)?;
        Some((status, json!({ "code": code }).to_string()))
    }

    pub(crate) fn add_message(&self, id: u64) {
        self.messages.lock().unwrap().push(json!({
            "id": id, "user_id": 7, "title": format!("t{id}"), "content": "c",
            "type": "subscription", "event_key": "subscription.expire_reminder_3d",
            "severity": "important", "deep_link": "/app/subscriptions/88",
            "push": true, "is_read": false, "created_at": "2026-09-29T00:00:00Z",
            "unknown_field": 1
        }));
    }

    pub(crate) fn add_push(&self, id: u64, created_at: &str) {
        self.push_items.lock().unwrap().push(json!({
            "id": id, "title": format!("p{id}"), "body": "b",
            "deep_link": "/app/subscriptions/88", "severity": "critical",
            "event_key": "invoice.issued", "created_at": created_at
        }));
    }

    /// A push about inbox message `message_id` (`add_push` has none, like a
    /// broadcast).
    pub(crate) fn add_push_for_message(&self, id: u64, created_at: &str, message_id: u64) {
        self.add_push(id, created_at);
        let mut items = self.push_items.lock().unwrap();
        if let Some(item) = items.last_mut() {
            item["message_id"] = json!(message_id);
        }
    }

    pub(crate) fn requests_matching(&self, needle: &str) -> Vec<String> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|line| line.contains(needle))
            .cloned()
            .collect()
    }

    fn pending_push(&self, after: u64) -> Vec<Value> {
        let acked = self.acked.lock().unwrap().clone();
        self.push_items
            .lock()
            .unwrap()
            .iter()
            .filter(|item| {
                let id = item["id"].as_u64().unwrap();
                id > after && !acked.contains(&id)
            })
            .cloned()
            .collect()
    }

    fn route(
        &self,
        method: &str,
        path: &str,
        query: &str,
        headers: &str,
        body: &str,
    ) -> (&'static str, String) {
        let param = |name: &str| {
            query
                .split('&')
                .find_map(|pair| pair.strip_prefix(&format!("{name}=")))
                .and_then(|value| value.parse::<u64>().ok())
        };
        if path.starts_with("/api/v1/messages") && *self.forbidden.lock().unwrap() {
            return ("403 Forbidden", r#"{"code":"403001"}"#.into());
        }
        if (method == "DELETE" && path.starts_with("/api/v1/devices/"))
            || path == "/api/v1/devices/unregister"
        {
            let gate = self.unregister_gate.lock().unwrap().take();
            if let Some(gate) = gate {
                let _ = gate.recv_timeout(Duration::from_secs(5));
            }
            if let Some(status) = *self.unregister_status.lock().unwrap() {
                return (status, r#"{"code":"AUTH_ACCESS_TOKEN_INVALID"}"#.into());
            }
        }
        if path.starts_with("/api/v1/push/") {
            let token = self.push_token.lock().unwrap().to_ascii_lowercase();
            if headers.contains("x-push-token: ppd_forbidden") {
                return ("403 Forbidden", r#"{"code":"PUSH_TOKEN_REVOKED"}"#.into());
            }
            if !headers.contains(&format!("x-push-token: {token}")) {
                return (
                    "401 Unauthorized",
                    r#"{"code":"PUSH_TOKEN_INVALID"}"#.into(),
                );
            }
        }
        match (method, path) {
            // The backend's unauthenticated health route (200, no-store).
            ("GET", "/api/v1/health") => {
                self.health_heads.lock().unwrap().push(headers.to_string());
                ("200 OK", r#"{"status":"ok"}"#.into())
            }
            ("POST", "/api/v1/auth/device/refresh") => {
                ("200 OK", r#"{"refresh_token":"jyr_prepared"}"#.into())
            }
            ("POST", "/api/v1/auth/device/refresh/commit") => ("200 OK", token_set("jyr_a")),
            ("POST", "/api/v1/auth/device/activate") => {
                match self.activation_refresh.lock().unwrap().as_deref() {
                    Some(refresh) => ("200 OK", token_set(refresh)),
                    None => ("404 Not Found", r#"{"code":"NOT_FOUND"}"#.into()),
                }
            }
            ("POST", "/api/v1/auth/device/revoke") => {
                let gate = self.revoke_gate.lock().unwrap().take();
                if let Some(gate) = gate {
                    let _ = gate.recv_timeout(Duration::from_secs(10));
                }
                let request: Value = serde_json::from_str(body).unwrap_or_default();
                self.revoked_refreshes.lock().unwrap().push(
                    request["refresh_token"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                );
                ("200 OK", r#"{"revoked":true}"#.into())
            }
            ("GET", "/api/v1/users/me") => {
                ("200 OK", r#"{"id":"u7","name":"N","avatar":""}"#.into())
            }
            ("POST", "/api/v1/me/switch-team") => match self.switch_team.lock().unwrap().take() {
                Some(team) => ("200 OK", team.to_string()),
                None => ("404 Not Found", "{}".into()),
            },
            ("GET", "/api/v1/me/teams") => (
                "200 OK",
                self.scripted_teams().unwrap_or_else(|| {
                    r#"{"items":[{"id":"t1","name":"P","is_personal":true,"is_default":true}]}"#
                        .into()
                }),
            ),
            ("GET", "/api/v1/me/proxy-profile") if *self.profile_unavailable.lock().unwrap() => {
                ("503 Service Unavailable", "{}".into())
            }
            ("GET", "/api/v1/me/proxy-profile") => match self.profile.lock().unwrap().clone() {
                Some(profile) => ("200 OK", profile),
                None => (
                    "404 Not Found",
                    r#"{"code":"SUBSCRIPTION_NOT_FOUND"}"#.into(),
                ),
            },
            ("GET", "/api/v1/messages/unread-count") => {
                let count = *self.unread.lock().unwrap();
                let gate = self.unread_gate.lock().unwrap().take();
                if let Some(gate) = gate {
                    let _ = gate.recv_timeout(Duration::from_secs(15));
                }
                ("200 OK", json!({"count": count}).to_string())
            }
            ("GET", "/api/v1/messages") => {
                let mut all = self.messages.lock().unwrap().clone();
                all.reverse();
                let size = param("page_size").unwrap_or(20) as usize;
                let total = all.len();
                let items: Vec<Value> = all.into_iter().take(size).collect();
                (
                    "200 OK",
                    json!({"items": items, "total": total, "page": 1, "page_size": size})
                        .to_string(),
                )
            }
            ("PUT", path) if path.starts_with("/api/v1/messages/") => {
                ("200 OK", r#"{"updated":true}"#.into())
            }
            ("GET", path) if path.starts_with("/api/v1/messages/deliveries/") => {
                let delivery_id = path.trim_start_matches("/api/v1/messages/deliveries/");
                let target_id = self.deliveries.lock().unwrap().get(delivery_id).copied();
                let found = target_id.and_then(|id| {
                    self.messages
                        .lock()
                        .unwrap()
                        .iter()
                        .find(|message| message["id"].as_u64() == Some(id))
                        .cloned()
                });
                match found {
                    Some(message) => ("200 OK", message.to_string()),
                    None => ("404 Not Found", r#"{"code":"NOT_FOUND"}"#.into()),
                }
            }
            ("GET", "/api/v1/devices/apple/config") => {
                if let Some(error) = self.take_apple_error(path) {
                    return error;
                }
                ("200 OK", self.apple_config.lock().unwrap().to_string())
            }
            ("POST", "/api/v1/devices/apple/installations") => {
                let request: Value = serde_json::from_str(body).unwrap_or_default();
                self.apple_bodies
                    .lock()
                    .unwrap()
                    .push((format!("{method} {path}"), request.clone()));
                if let Some(gate) = self.unregister_gate.lock().unwrap().take() {
                    let _ = gate.recv_timeout(Duration::from_secs(5));
                }
                if let Some(status) = *self.unregister_status.lock().unwrap() {
                    return (
                        status,
                        r#"{"code":"UNAUTHORIZED","title":"unauthorized"}"#.into(),
                    );
                }
                if let Some(error) = self.take_apple_error(path) {
                    return error;
                }
                let id = request["installation_id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                let secret = request["installation_secret"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                let platform = request["platform"].as_str().unwrap_or_default().to_string();
                let bundle_id = request["bundle_id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                let environment = request["environment"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                let user = self.apple_user_id.lock().unwrap().clone();
                let sid = self.apple_session_id.lock().unwrap().clone();
                let mut map = self.apple_installations.lock().unwrap();
                let entry = map
                    .entry(id.clone())
                    .or_insert_with(|| MockAppleInstallation {
                        secret: secret.clone(),
                        platform: platform.clone(),
                        bundle_id: bundle_id.clone(),
                        environment: environment.clone(),
                        binding_id: None,
                        registration_id: None,
                        user_id: None,
                        session_id: None,
                        closed: false,
                        token: None,
                    });
                if entry.secret != secret {
                    return (
                        "403 Forbidden",
                        r#"{"code":"DEVICE_INSTALLATION_PROOF_INVALID"}"#.into(),
                    );
                }
                if entry.platform != platform
                    || entry.bundle_id != bundle_id
                    || entry.environment != environment
                {
                    return (
                        "409 Conflict",
                        r#"{"code":"DEVICE_INSTALLATION_SCOPE_CONFLICT"}"#.into(),
                    );
                }
                let bound_user = entry.user_id.as_deref() == Some(user.as_str());
                let bound_session = bound_user
                    && entry.session_id.as_deref() == Some(sid.as_str())
                    && !entry.closed;
                let registration_id = if bound_session {
                    entry.registration_id.clone()
                } else {
                    None
                };
                (
                    "200 OK",
                    json!({
                        "installation_id": id,
                        "binding_id": entry.binding_id,
                        "registration_id": registration_id,
                        "bound_to_current_user": bound_user,
                        "bound_to_current_session": bound_session,
                    })
                    .to_string(),
                )
            }
            ("POST", path)
                if path.starts_with("/api/v1/devices/apple/installations/")
                    && path.ends_with("/bindings") =>
            {
                let request: Value = serde_json::from_str(body).unwrap_or_default();
                self.apple_bodies
                    .lock()
                    .unwrap()
                    .push((format!("{method} {path}"), request.clone()));
                if let Some(gate) = self.unregister_gate.lock().unwrap().take() {
                    let _ = gate.recv_timeout(Duration::from_secs(5));
                }
                if let Some(status) = *self.unregister_status.lock().unwrap() {
                    return (
                        status,
                        r#"{"code":"UNAUTHORIZED","title":"unauthorized"}"#.into(),
                    );
                }
                if let Some(error) = self.take_apple_error(path) {
                    return error;
                }
                let id = path
                    .trim_start_matches("/api/v1/devices/apple/installations/")
                    .trim_end_matches("/bindings");
                let secret = request["installation_secret"].as_str().unwrap_or_default();
                let expected = request.get("expected_binding_id").and_then(Value::as_str);
                let user = self.apple_user_id.lock().unwrap().clone();
                let sid = self.apple_session_id.lock().unwrap().clone();
                let mut map = self.apple_installations.lock().unwrap();
                let Some(entry) = map.get_mut(id) else {
                    return (
                        "403 Forbidden",
                        r#"{"code":"DEVICE_INSTALLATION_PROOF_INVALID"}"#.into(),
                    );
                };
                if entry.secret != secret {
                    return (
                        "403 Forbidden",
                        r#"{"code":"DEVICE_INSTALLATION_PROOF_INVALID"}"#.into(),
                    );
                }
                if entry.binding_id.as_deref() != expected {
                    return (
                        "409 Conflict",
                        r#"{"code":"DEVICE_BINDING_CONFLICT"}"#.into(),
                    );
                }
                let binding_id = uuid::Uuid::new_v4().to_string();
                entry.binding_id = Some(binding_id.clone());
                entry.registration_id = None;
                entry.user_id = Some(user);
                entry.session_id = Some(sid);
                entry.closed = false;
                (
                    "200 OK",
                    json!({
                        "installation_id": id,
                        "binding_id": binding_id,
                        "registration_id": Value::Null,
                        "bound_to_current_user": true,
                        "bound_to_current_session": true,
                    })
                    .to_string(),
                )
            }
            ("POST", path)
                if path.starts_with("/api/v1/devices/apple/installations/")
                    && path.ends_with("/registrations") =>
            {
                let request: Value = serde_json::from_str(body).unwrap_or_default();
                self.apple_bodies
                    .lock()
                    .unwrap()
                    .push((format!("{method} {path}"), request.clone()));
                let token_str = request["token"].as_str().unwrap_or_default().to_string();
                let gate = self.apple_register_gates.lock().unwrap().remove(&token_str);
                if let Some(gate) = gate {
                    gate.wait();
                }
                if let Some(error) = self.take_apple_error(path) {
                    return error;
                }
                let id = path
                    .trim_start_matches("/api/v1/devices/apple/installations/")
                    .trim_end_matches("/registrations");
                let secret = request["installation_secret"].as_str().unwrap_or_default();
                let binding = request["binding_id"].as_str().unwrap_or_default();
                let expected = request
                    .get("expected_registration_id")
                    .and_then(Value::as_str);
                let user = self.apple_user_id.lock().unwrap().clone();
                let sid = self.apple_session_id.lock().unwrap().clone();
                let mut map = self.apple_installations.lock().unwrap();
                let Some(entry) = map.get_mut(id) else {
                    return (
                        "403 Forbidden",
                        r#"{"code":"DEVICE_INSTALLATION_PROOF_INVALID"}"#.into(),
                    );
                };
                if entry.secret != secret {
                    return (
                        "403 Forbidden",
                        r#"{"code":"DEVICE_INSTALLATION_PROOF_INVALID"}"#.into(),
                    );
                }
                if entry.binding_id.as_deref() != Some(binding)
                    || entry.user_id.as_deref() != Some(user.as_str())
                    || entry.session_id.as_deref() != Some(sid.as_str())
                {
                    return (
                        "409 Conflict",
                        r#"{"code":"DEVICE_BINDING_CONFLICT"}"#.into(),
                    );
                }
                if entry.closed {
                    return (
                        "403 Forbidden",
                        r#"{"code":"DEVICE_BINDING_CLOSED"}"#.into(),
                    );
                }
                if entry.registration_id.as_deref() != expected {
                    return (
                        "409 Conflict",
                        r#"{"code":"DEVICE_REGISTRATION_CONFLICT"}"#.into(),
                    );
                }
                let registration_id = uuid::Uuid::new_v4().to_string();
                entry.registration_id = Some(registration_id.clone());
                entry.token = Some(token_str);
                (
                    "200 OK",
                    json!({
                        "id": 77,
                        "registration_id": registration_id,
                        "token_hash_prefix": "01234567",
                    })
                    .to_string(),
                )
            }
            ("DELETE", path)
                if path.starts_with("/api/v1/devices/apple/installations/")
                    && path.contains("/bindings/") =>
            {
                let request: Value = serde_json::from_str(body).unwrap_or_default();
                self.apple_bodies
                    .lock()
                    .unwrap()
                    .push((format!("{method} {path}"), request.clone()));
                if let Some(gate) = self.unregister_gate.lock().unwrap().take() {
                    let _ = gate.recv_timeout(Duration::from_secs(5));
                }
                if let Some(status) = *self.unregister_status.lock().unwrap() {
                    return (
                        status,
                        r#"{"code":"UNAUTHORIZED","title":"unauthorized"}"#.into(),
                    );
                }
                if let Some(error) = self.take_apple_error(path) {
                    return error;
                }
                let rest = path.trim_start_matches("/api/v1/devices/apple/installations/");
                let Some((id, binding_id)) = rest.split_once("/bindings/") else {
                    return ("404 Not Found", r#"{"code":"NOT_FOUND"}"#.into());
                };
                let secret = request["installation_secret"].as_str().unwrap_or_default();
                let mut map = self.apple_installations.lock().unwrap();
                let Some(entry) = map.get_mut(id) else {
                    return (
                        "403 Forbidden",
                        r#"{"code":"DEVICE_INSTALLATION_PROOF_INVALID"}"#.into(),
                    );
                };
                if entry.secret != secret {
                    return (
                        "403 Forbidden",
                        r#"{"code":"DEVICE_INSTALLATION_PROOF_INVALID"}"#.into(),
                    );
                }
                if entry.binding_id.as_deref() == Some(binding_id) && !entry.closed {
                    entry.binding_id = Some(uuid::Uuid::new_v4().to_string());
                    entry.registration_id = None;
                    entry.closed = true;
                }
                ("204 No Content", String::new())
            }
            ("POST", "/api/v1/devices/register") => {
                if let Some(status) = *self.register_status.lock().unwrap() {
                    return (
                        status,
                        r#"{"code":"DEVICE_DESKTOP_SESSION_REQUIRED"}"#.into(),
                    );
                }
                let request: Value = serde_json::from_str(body).unwrap_or_default();
                self.device_bodies.lock().unwrap().push(request.clone());
                let desktop = request["platform"]
                    .as_str()
                    .is_some_and(|platform| platform.starts_with("desktop-"));
                if desktop {
                    return (
                        "200 OK",
                        json!({"id": 42, "platform": request["platform"],
                               "push_token": *self.push_token.lock().unwrap()})
                        .to_string(),
                    );
                }
                if request["token"].as_str().unwrap_or_default().is_empty() {
                    return (
                        "400 Bad Request",
                        r#"{"code":"DEVICE_TOKEN_REQUIRED"}"#.into(),
                    );
                }
                (
                    "200 OK",
                    json!({"id": 43, "platform": request["platform"], "token_hash_prefix": "0a1b"})
                        .to_string(),
                )
            }
            ("POST", "/api/v1/devices/unregister") => {
                let request: Value = serde_json::from_str(body).unwrap_or_default();
                self.device_bodies.lock().unwrap().push(request);
                ("200 OK", r#"{"message":"device unregistered"}"#.into())
            }
            ("DELETE", "/api/v1/devices/42") => ("204 No Content", String::new()),
            ("GET", "/api/v1/push/pull") => {
                let after = param("after").unwrap_or(0);
                let wait = param("wait").unwrap_or(25);
                let max_wait = *self.push_pull_max_wait.lock().unwrap();
                if wait > max_wait {
                    return ("422 Unprocessable Entity", "{}".into());
                }
                let requested = Duration::from_secs(wait);
                let hold = self
                    .push_pull_hold_cap
                    .lock()
                    .unwrap()
                    .map_or(requested, |cap| requested.min(cap));
                let deadline = Instant::now() + hold;
                loop {
                    let items = self.pending_push(after);
                    if !items.is_empty() || Instant::now() >= deadline {
                        let items: Vec<Value> = items.into_iter().take(50).collect();
                        let cursor = items
                            .iter()
                            .filter_map(|item| item["id"].as_u64())
                            .max()
                            .unwrap_or(after);
                        return (
                            "200 OK",
                            json!({"items": items, "cursor": cursor}).to_string(),
                        );
                    }
                    std::thread::sleep(Duration::from_millis(15));
                }
            }
            ("POST", "/api/v1/push/ack") => {
                let request: Value = serde_json::from_str(body).unwrap_or_default();
                let ids: Vec<u64> = request["ids"]
                    .as_array()
                    .map(|ids| ids.iter().filter_map(Value::as_u64).collect())
                    .unwrap_or_default();
                self.acked.lock().unwrap().extend(&ids);
                ("200 OK", json!({"acked": ids.len()}).to_string())
            }
            _ => ("404 Not Found", r#"{"code":"NOT_FOUND"}"#.into()),
        }
    }

    fn stream_push(&self, mut socket: TcpStream, query: &str, headers: &str) {
        self.push_stream_heads
            .lock()
            .unwrap()
            .push(headers.to_string());
        let write_json = |socket: &mut TcpStream, status: &str, body: &str| {
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(response.as_bytes());
        };
        let token = self.push_token.lock().unwrap().to_ascii_lowercase();
        if headers.contains("x-push-token: ppd_forbidden") {
            write_json(
                &mut socket,
                "403 Forbidden",
                r#"{"code":"PUSH_TOKEN_REVOKED"}"#,
            );
            return;
        }
        if !headers.contains(&format!("x-push-token: {token}")) {
            write_json(
                &mut socket,
                "401 Unauthorized",
                r#"{"code":"PUSH_TOKEN_INVALID"}"#,
            );
            return;
        }
        let forced_status = self.push_stream_statuses.lock().unwrap().pop_front();
        if let Some(status) = forced_status {
            write_json(&mut socket, status, "{}");
            return;
        }
        let after_query = query
            .split('&')
            .find_map(|pair| pair.strip_prefix("after="))
            .and_then(|value| value.parse::<u64>().ok());
        let after_header = headers
            .lines()
            .find_map(|line| line.strip_prefix("last-event-id:"))
            .and_then(|value| value.trim().parse::<u64>().ok());
        let mut sent_up_to = after_query.or(after_header).unwrap_or(0);

        let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n";
        if socket.write_all(head.as_bytes()).is_err() || socket.flush().is_err() {
            return;
        }
        let _ = socket.set_read_timeout(Some(Duration::from_millis(15)));
        if self.push_stream_buffer_body.load(Ordering::SeqCst) {
            let mut probe = [0u8; 1];
            loop {
                match socket.read(&mut probe) {
                    Ok(0) => return,
                    Ok(_) => {}
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::WouldBlock
                                | std::io::ErrorKind::TimedOut
                                | std::io::ErrorKind::Interrupted
                        ) => {}
                    Err(_) => return,
                }
            }
        }
        if socket.write_all(b": connected\n\n").is_err() || socket.flush().is_err() {
            return;
        }
        let mut last_ping = Instant::now();
        loop {
            for item in self.pending_push(sent_up_to) {
                let id = item["id"].as_u64().unwrap();
                let multiline = self.push_stream_multiline.load(Ordering::SeqCst);
                let encoded = if multiline {
                    serde_json::to_string_pretty(&item).unwrap()
                } else {
                    item.to_string()
                };
                let mut frame = format!("event: push\nid: {id}\n");
                for line in encoded.lines() {
                    frame.push_str("data: ");
                    frame.push_str(line);
                    frame.push('\n');
                }
                frame.push('\n');
                if socket.write_all(frame.as_bytes()).is_err() || socket.flush().is_err() {
                    return;
                }
                sent_up_to = sent_up_to.max(id);
            }
            loop {
                let next_action = self.push_stream_actions.lock().unwrap().pop_front();
                let Some(action) = next_action else {
                    break;
                };
                match action {
                    StreamAction::Raw(bytes) => {
                        if socket.write_all(&bytes).is_err() || socket.flush().is_err() {
                            return;
                        }
                    }
                    StreamAction::Revoked(code) => {
                        let frame = format!("event: revoked\ndata: {{\"code\":\"{code}\"}}\n\n");
                        let _ = socket.write_all(frame.as_bytes());
                        let _ = socket.flush();
                        return;
                    }
                    StreamAction::Close => return,
                }
            }
            let ping_due = self
                .push_stream_ping
                .lock()
                .unwrap()
                .is_some_and(|every| last_ping.elapsed() >= every);
            if ping_due {
                if socket.write_all(b": ping\n\n").is_err() || socket.flush().is_err() {
                    return;
                }
                last_ping = Instant::now();
            }
            let mut probe = [0u8; 1];
            match socket.read(&mut probe) {
                Ok(0) => return,
                Ok(_) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock
                            | std::io::ErrorKind::TimedOut
                            | std::io::ErrorKind::Interrupted
                    ) => {}
                Err(_) => return,
            }
        }
    }
}

/// Serves `backend` on a local port; returns the base URL.
pub(crate) fn serve(backend: Arc<Backend>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for socket in listener.incoming() {
            let Ok(mut socket) = socket else { return };
            let backend = backend.clone();
            std::thread::spawn(move || {
                let mut request = Vec::new();
                let mut chunk = [0u8; 4096];
                let (head, body) = loop {
                    let Ok(read) = socket.read(&mut chunk) else {
                        return;
                    };
                    if read == 0 {
                        return;
                    }
                    request.extend_from_slice(&chunk[..read]);
                    let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") else {
                        continue;
                    };
                    let head = String::from_utf8_lossy(&request[..end]).into_owned();
                    let length = head
                        .to_ascii_lowercase()
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length:"))
                        .and_then(|value| value.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if request.len() >= end + 4 + length {
                        let body = String::from_utf8_lossy(&request[end + 4..end + 4 + length])
                            .into_owned();
                        break (head, body);
                    }
                };
                let line = head.lines().next().unwrap_or_default().to_string();
                let mut parts = line.split(' ');
                let method = parts.next().unwrap_or_default().to_string();
                let target = parts.next().unwrap_or_default().to_string();
                backend
                    .requests
                    .lock()
                    .unwrap()
                    .push(format!("{method} {target}"));
                let (path, query) = target.split_once('?').unwrap_or((&target, ""));
                if method == "GET" && path == "/api/v1/push/stream" {
                    backend.stream_push(socket, query, &head.to_ascii_lowercase());
                    return;
                }
                let (status, response_body) =
                    backend.route(&method, path, query, &head.to_ascii_lowercase(), &body);
                if path == "/api/v1/me/proxy-profile" {
                    let gate = backend.profile_gate.lock().unwrap().take();
                    if let Some(gate) = gate {
                        let _ = gate.recv_timeout(Duration::from_secs(15));
                    }
                }
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response_body}",
                    response_body.len()
                );
                let _ = socket.write_all(response.as_bytes());
            });
        }
    });
    base
}

pub(crate) fn temp_dir(prefix: &str) -> String {
    std::env::temp_dir()
        .join(format!("{prefix}-{}", uuid::Uuid::new_v4()))
        .to_string_lossy()
        .into_owned()
}

pub(crate) fn wait_until(what: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !what() {
        assert!(Instant::now() < deadline, "timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
}
