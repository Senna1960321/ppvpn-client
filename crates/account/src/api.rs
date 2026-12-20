//! Backend HTTP client and response models.
//!
//! A desktop or CLI access token may only call a handful of bearer
//! endpoints; everything else goes through the public device-authorization
//! endpoints ([`crate::auth`]).
//!
//! Errors never carry response bodies or credentials: only the HTTP status and
//! the backend problem `code` travel into [`ApiError`].

use std::sync::Arc;
use std::time::Duration;

use reqwest::{StatusCode, Url};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;

pub const PATH_DEVICE_CODE: &str = "/api/v1/auth/device/code";
pub const PATH_DEVICE_TOKEN: &str = "/api/v1/auth/device/token";
pub const PATH_DEVICE_ACTIVATE: &str = "/api/v1/auth/device/activate";
pub const PATH_DEVICE_REFRESH: &str = "/api/v1/auth/device/refresh";
pub const PATH_DEVICE_REFRESH_COMMIT: &str = "/api/v1/auth/device/refresh/commit";
pub const PATH_DEVICE_REVOKE: &str = "/api/v1/auth/device/revoke";
pub const PATH_USERS_ME: &str = "/api/v1/users/me";
pub const PATH_PROXY_PROFILE: &str = "/api/v1/me/proxy-profile";
pub const PATH_TEAMS: &str = "/api/v1/me/teams";
pub const PATH_SWITCH_TEAM: &str = "/api/v1/me/switch-team";
pub const PATH_MESSAGES: &str = "/api/v1/messages";
pub const PATH_MESSAGES_DELIVERIES: &str = "/api/v1/messages/deliveries";
pub const PATH_MESSAGES_UNREAD: &str = "/api/v1/messages/unread-count";
pub const PATH_MESSAGES_UNREAD_STREAM: &str = "/api/v1/messages/unread-stream";
pub const PATH_MESSAGES_READ_ALL: &str = "/api/v1/messages/read-all";
pub const PATH_DEVICES: &str = "/api/v1/devices";
pub const PATH_DEVICES_REGISTER: &str = "/api/v1/devices/register";
pub const PATH_DEVICES_UNREGISTER: &str = "/api/v1/devices/unregister";
pub const PATH_APPLE_CONFIG: &str = "/api/v1/devices/apple/config";
pub const PATH_APPLE_INSTALLATIONS: &str = "/api/v1/devices/apple/installations";
pub const PATH_TEAMS_BASE: &str = "/api/v1/teams";

/// Longest backend problem code copied into an error detail.
const MAX_PROBLEM_CODE_LEN: usize = 64;
/// Most characters of a problem's `detail` kept for display.
pub const MAX_PROBLEM_DETAIL_LEN: usize = 200;

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// `error` and every `source()` under it, joined with `: ` (#537): reqwest's
/// own message only says the request failed, the cause (a reset, a closed
/// pooled connection, an OS error) is further down. A level whose text the
/// previous one already contains is skipped.
pub fn error_chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut chain = error.to_string();
    let mut last = chain.clone();
    let mut source = error.source();
    while let Some(error) = source {
        let text = error.to_string();
        if !last.contains(&text) {
            chain.push_str(": ");
            chain.push_str(&text);
        }
        last = text;
        source = error.source();
    }
    chain
}

/// A failed backend call, kept structured until the caller decides whether it
/// is terminal for the saved credential.
#[derive(Debug)]
pub enum ApiError {
    /// No HTTP response (DNS, TCP, TLS, timeout).
    Transport(reqwest::Error),
    /// Non-success status with the backend problem code, if any.
    Status {
        /// `METHOD /path` of the request (no query, no credentials).
        request: String,
        status: StatusCode,
        code: Option<String>,
        /// RFC 3339 end of the subscription, on `SUBSCRIPTION_EXPIRED`
        /// problems that carry one.
        expired_at: Option<String>,
        /// The problem's `detail`, for showing to the user as it is (one
        /// line, at most [`MAX_PROBLEM_DETAIL_LEN`] characters). Never
        /// branch on it: the code says what happened.
        detail: Option<String>,
        /// Parsed integer-seconds `Retry-After` header (e.g. on `429`).
        retry_after: Option<Duration>,
    },
    /// A success status with a body we could not decode.
    Decode(&'static str),
    /// The configured API base cannot be used.
    Config(&'static str),
}

impl ApiError {
    /// 401/403 from a credential endpoint: the saved login can never work
    /// again and must be cleared.
    pub fn is_terminal_credential(&self) -> bool {
        // A disabled team is not a dead login: keep the credential so the
        // user can switch teams.
        !self.is_team_disabled()
            && matches!(
                self,
                Self::Status { status, .. }
                    if *status == StatusCode::UNAUTHORIZED || *status == StatusCode::FORBIDDEN
            )
    }

    /// 403 with problem code `403012`: the current team is disabled.
    pub fn is_team_disabled(&self) -> bool {
        matches!(
            self,
            Self::Status { status, code: Some(code), .. }
                if *status == StatusCode::FORBIDDEN && code == PROBLEM_TEAM_DISABLED
        )
    }

    pub fn is_unauthorized(&self) -> bool {
        matches!(self, Self::Status { status, .. } if *status == StatusCode::UNAUTHORIZED)
    }

    /// Worth retrying on the next poll or refresh tick.
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Transport(_) => true,
            Self::Status { status, .. } => {
                *status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error()
            }
            Self::Decode(_) | Self::Config(_) => false,
        }
    }

    pub fn is_rate_limited(&self) -> bool {
        matches!(self, Self::Status { status, .. } if *status == StatusCode::TOO_MANY_REQUESTS)
    }

    /// Server-requested backoff from the `Retry-After` header, when present.
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::Status { retry_after, .. } => *retry_after,
            _ => None,
        }
    }

    pub fn status(&self) -> Option<StatusCode> {
        match self {
            Self::Status { status, .. } => Some(*status),
            _ => None,
        }
    }

    pub fn problem_code(&self) -> Option<&str> {
        match self {
            Self::Status { code, .. } => code.as_deref(),
            _ => None,
        }
    }

    /// See [`subscription_problem`].
    pub fn subscription_problem(&self) -> Option<SubscriptionProblem> {
        match self {
            Self::Status { status, code, .. } => subscription_problem(*status, code.as_deref()),
            _ => None,
        }
    }
}

/// `"<METHOD> <path> -> HTTP <status> <problem code>"`; the backend reuses
/// problem codes across endpoints, so the request tells them apart.
pub fn status_detail(request: &str, status: StatusCode, code: Option<&str>) -> String {
    match code {
        Some(code) => format!("{request} -> HTTP {} {code}", status.as_u16()),
        None => format!("{request} -> HTTP {}", status.as_u16()),
    }
}

/// Backend problem code for a suspended team (e.g. switching into one).
pub const PROBLEM_TEAM_DISABLED: &str = "403012";
/// Backend problem code for a dissolved team; shown like a suspended one.
pub const PROBLEM_TEAM_DISSOLVED: &str = "404011";
/// Backend problem code for an expired subscription; may carry its end.
pub const PROBLEM_SUBSCRIPTION_EXPIRED: &str = "SUBSCRIPTION_EXPIRED";
/// Proxy-profile 404: the team has no live subscription.
pub const PROBLEM_SUBSCRIPTION_REQUIRED: &str = "SUBSCRIPTION_REQUIRED";
/// Proxy-profile 404: the subscription exists, but no endpoint is published
/// for it yet.
pub const PROBLEM_PROXY_NODES_NOT_READY: &str = "PROXY_NODES_NOT_READY";

/// What a failed team-scoped call says about the team's service, on any
/// endpoint and status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubscriptionProblem {
    /// The current team is suspended (`403012`) or dissolved (`404011`).
    TeamDisabled,
    /// The subscription has ended.
    Expired,
    /// No (active) subscription, or payment required.
    NoSubscription,
    /// The subscription exists, but its nodes are not published yet
    /// (`PROXY_NODES_NOT_READY`); they usually arrive within minutes.
    NodesNotReady,
}

/// The [`SubscriptionProblem`] a status and problem code stand for, if any.
pub fn subscription_problem(status: StatusCode, code: Option<&str>) -> Option<SubscriptionProblem> {
    match code {
        Some(PROBLEM_TEAM_DISABLED) if status == StatusCode::FORBIDDEN => {
            Some(SubscriptionProblem::TeamDisabled)
        }
        Some(PROBLEM_TEAM_DISSOLVED) if status == StatusCode::NOT_FOUND => {
            Some(SubscriptionProblem::TeamDisabled)
        }
        Some(PROBLEM_SUBSCRIPTION_EXPIRED) => Some(SubscriptionProblem::Expired),
        Some(PROBLEM_PROXY_NODES_NOT_READY) => Some(SubscriptionProblem::NodesNotReady),
        Some(
            PROBLEM_SUBSCRIPTION_REQUIRED
            | "SUBSCRIPTION_NOT_FOUND"
            | "SUBSCRIPTION_NOT_ACTIVE"
            | "POINTS_NO_ACTIVE_SUBSCRIPTION",
        ) => Some(SubscriptionProblem::NoSubscription),
        _ if status == StatusCode::PAYMENT_REQUIRED => Some(SubscriptionProblem::NoSubscription),
        _ => None,
    }
}

#[derive(Deserialize)]
struct ApiProblem {
    #[serde(default)]
    code: Option<String>,
    /// Subscription end on `SUBSCRIPTION_EXPIRED` (accepted as `expired_at`
    /// or `expires_at`).
    #[serde(default, alias = "expires_at")]
    expired_at: Option<String>,
    /// RFC 9457 `detail`: the explanation shown to the user.
    #[serde(default)]
    detail: Option<String>,
    /// Human-readable backend explanation; logged, never put in details.
    #[serde(default)]
    message: Option<String>,
}

// ---------------------------------------------------------------------------
// Client
// ---------------------------------------------------------------------------

/// What a host configures an [`Api`] with.
#[derive(Clone, Debug)]
pub struct ApiConfig {
    /// Backend base URL, e.g. `https://api.example.com` (a path prefix is
    /// kept). HTTPS only, except loopback hosts in debug builds or with
    /// `trust_local_backend`.
    pub base: String,
    /// Product audience sent as `X-Product-Aud` on device-authorization
    /// calls. `None` sends no header: the backend then runs its CLI device
    /// authorization, which is the only way to obtain a `cli` token (it
    /// rejects `cli` as a header value on purpose).
    pub header_audience: Option<String>,
    /// The audience access tokens must carry, exactly. Usually the header's
    /// value; `cli` for the header-less CLI flow.
    pub token_audience: String,
    /// `Accept-Language` value (e.g. `zh-CN`): the backend localises display
    /// names by it. `None` sends no header.
    pub accept_language: Option<String>,
    /// Test relaxations for a local mock backend: plain `http` and
    /// self-signed TLS, the backend's own `http` verification page, short
    /// device codes. Applied only when `base` is a loopback host.
    pub trust_local_backend: bool,
}

/// The desktop apps' product audience: sent as `X-Product-Aud` so the
/// backend issues desktop sessions, and required on their access tokens.
pub const DESKTOP_AUDIENCE: &str = "ppvpn";

/// The CLI's token audience. The backend issues `cli` tokens only through
/// the device authorization that carries no product header (it rejects
/// `cli` as a header value on purpose), so the CLI sends none.
pub const CLI_AUDIENCE: &str = "cli";

impl ApiConfig {
    /// The desktop apps: product header and token audience
    /// [`DESKTOP_AUDIENCE`].
    pub fn desktop(base: &str, accept_language: Option<String>, trust_local_backend: bool) -> Self {
        Self {
            base: base.to_string(),
            header_audience: Some(DESKTOP_AUDIENCE.to_string()),
            token_audience: DESKTOP_AUDIENCE.to_string(),
            accept_language,
            trust_local_backend,
        }
    }

    /// The CLI: no product header, token audience [`CLI_AUDIENCE`].
    pub fn cli(base: &str, accept_language: Option<String>, trust_local_backend: bool) -> Self {
        Self {
            base: base.to_string(),
            header_audience: None,
            token_audience: CLI_AUDIENCE.to_string(),
            accept_language,
            trust_local_backend,
        }
    }
}

/// HTTP client bound to one configured API base.
pub struct Api {
    /// Through the OS proxy ([`crate::sysproxy`]), read at each request.
    http: reqwest::Client,
    /// No proxy: when the OS proxy cannot be reached.
    direct: reqwest::Client,
    /// Streaming HTTP clients without a global request timeout (for SSE).
    stream_http: reqwest::Client,
    stream_direct: reqwest::Client,
    dns_recovery: Option<Arc<crate::service_dns::RecoveryDns>>,
    base: String,
    header_audience: Option<String>,
    token_audience: String,
    /// `trust_local_backend` and a loopback base.
    trust_local: bool,
}

/// `Accept-Language` with the system locale (e.g. `zh-CN`): the backend
/// localises display names (node entry and line labels) by it, zh for any
/// zh-*, else en, as the apps pick their UI language.
fn language_headers(locale: &str) -> reqwest::header::HeaderMap {
    let mut headers = reqwest::header::HeaderMap::new();
    if let Ok(value) = reqwest::header::HeaderValue::from_str(locale) {
        headers.insert(reqwest::header::ACCEPT_LANGUAGE, value);
    }
    headers
}

/// `base` names this machine (loopback address or `localhost`).
pub fn is_loopback_base(base: &str) -> bool {
    let Ok(url) = Url::parse(base.trim()) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

impl Api {
    pub fn new(config: ApiConfig) -> Self {
        let trust_local = config.trust_local_backend && is_loopback_base(&config.base);
        let dns_recovery = crate::service_dns::RecoveryDns::new(&config.base).map(Arc::new);
        let headers = config
            .accept_language
            .as_deref()
            .map(language_headers)
            .unwrap_or_default();
        // Building only fails when the TLS backend cannot initialise; fall
        // back to the default client instead of panicking (hosts may call
        // this across an FFI boundary).
        let builder = |request_timeout: Option<Duration>| {
            let mut builder = reqwest::Client::builder()
                .default_headers(headers.clone())
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(15))
                // Shorter than the 60 s polls (#537): a connection idle that
                // long is not reused, a path may have dropped it silently.
                .pool_idle_timeout(Duration::from_secs(30))
                // A local mock backend may use a self-signed certificate;
                // only ever for a loopback base under the test switch.
                .danger_accept_invalid_certs(trust_local);
            if let Some(timeout) = request_timeout {
                builder = builder.timeout(timeout);
            }
            match &dns_recovery {
                Some(resolver) => builder.dns_resolver(resolver.clone()),
                None => builder,
            }
        };
        // The OS proxy, as the native apps' HTTP stacks used it (#476).
        let http = builder(Some(Duration::from_secs(20)))
            .proxy(reqwest::Proxy::custom(crate::sysproxy::for_url))
            .build()
            .unwrap_or_default();
        let direct = builder(Some(Duration::from_secs(20)))
            .no_proxy()
            .build()
            .unwrap_or_default();
        let stream_http = builder(None)
            .proxy(reqwest::Proxy::custom(crate::sysproxy::for_url))
            .build()
            .unwrap_or_default();
        let stream_direct = builder(None).no_proxy().build().unwrap_or_default();
        Self {
            http,
            direct,
            stream_http,
            stream_direct,
            dns_recovery,
            base: config.base.trim().to_string(),
            header_audience: config.header_audience,
            token_audience: config.token_audience,
            trust_local,
        }
    }

    /// The audience access tokens must carry.
    pub fn token_audience(&self) -> &str {
        &self.token_audience
    }

    /// The local-backend test relaxations apply.
    pub fn trusts_local_backend(&self) -> bool {
        self.trust_local
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    /// After an explicitly requested diagnostic, recover only when it proves
    /// an alternate TLS-valid API address. This lasts for this Api instance;
    /// it changes no system settings and stores no IP addresses.
    pub fn recover_dns_from(&self, report: &crate::reachability::Report) -> bool {
        self.dns_recovery
            .as_ref()
            .is_some_and(|dns| dns.enable_from(report))
    }

    /// `base` + `path`, keeping any path prefix of the base. HTTPS only,
    /// except loopback hosts in debug builds or under the test switch.
    pub fn endpoint(&self, path: &str) -> Result<Url, ApiError> {
        let mut url =
            Url::parse(&self.base).map_err(|_| ApiError::Config("API base URL is invalid"))?;
        let local_http = url.scheme() == "http"
            && (self.trust_local || (cfg!(debug_assertions) && is_loopback_base(&self.base)));
        if url.scheme() != "https" && !local_http {
            return Err(ApiError::Config("API base URL must use HTTPS"));
        }
        let prefix = url.path().trim_end_matches('/').to_string();
        url.set_path(&format!("{prefix}{path}"));
        url.set_query(None);
        url.set_fragment(None);
        Ok(url)
    }

    /// Sends through the OS proxy; when that proxy cannot be reached (a
    /// proxy app quit and left the setting on), this request goes direct.
    async fn send(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<reqwest::Response, reqwest::Error> {
        self.send_with(&self.http, &self.direct, request).await
    }

    async fn send_with(
        &self,
        http: &reqwest::Client,
        direct: &reqwest::Client,
        request: reqwest::RequestBuilder,
    ) -> Result<reqwest::Response, reqwest::Error> {
        let request = request.build()?;
        let fallback = crate::sysproxy::for_url(request.url())
            .and_then(|proxy| Some((proxy, request.try_clone()?)));
        match http.execute(request).await {
            Err(error) if error.is_connect() => match fallback {
                Some((proxy, request)) => {
                    tracing::warn!(
                        proxy = %proxy.host_str().unwrap_or_default(),
                        port = proxy.port_or_known_default().unwrap_or_default(),
                        error = %error_chain(&error),
                        "API: the system proxy is unreachable, going direct"
                    );
                    direct.execute(request).await
                }
                None => Err(error),
            },
            result => result,
        }
    }

    /// Unauthenticated device-authorization call.
    pub async fn post_public<T: DeserializeOwned>(
        &self,
        path: &str,
        body: &Value,
    ) -> Result<T, ApiError> {
        let mut request = self.http.post(self.endpoint(path)?);
        if let Some(audience) = &self.header_audience {
            request = request.header("X-Product-Aud", audience);
        }
        decode("POST", self.send(request.json(body)).await).await
    }

    async fn get_bearer<T: DeserializeOwned>(
        &self,
        path: &str,
        token: &str,
    ) -> Result<T, ApiError> {
        let request = self.http.get(self.endpoint(path)?).bearer_auth(token);
        decode("GET", self.send(request).await).await
    }

    /// `GET /users/me`.
    pub async fn account(&self, token: &str) -> Result<UserInfo, ApiError> {
        let user: UserResponse = self.get_bearer(PATH_USERS_ME, token).await?;
        Ok(user.into_user_info())
    }

    /// `GET /me/teams`.
    pub async fn teams(&self, token: &str) -> Result<Vec<TeamEntry>, ApiError> {
        let list: TeamListResponse = self.get_bearer(PATH_TEAMS, token).await?;
        Ok(list.items)
    }

    /// `POST /me/switch-team`; returns the team and a fresh access token
    /// bound to it.
    pub async fn switch_team(
        &self,
        token: &str,
        team_id: &str,
    ) -> Result<SwitchTeamResponse, ApiError> {
        let request = self
            .http
            .post(self.endpoint(PATH_SWITCH_TEAM)?)
            .bearer_auth(token)
            .json(&serde_json::json!({ "team_id": team_id }));
        decode("POST", self.send(request).await).await
    }

    async fn get_query<T: DeserializeOwned>(
        &self,
        path: &str,
        token: &str,
        query: &[(&str, String)],
    ) -> Result<T, ApiError> {
        let mut url = self.endpoint(path)?;
        url.query_pairs_mut()
            .extend_pairs(query.iter().map(|(key, value)| (*key, value.as_str())));
        let request = self.http.get(url).bearer_auth(token);
        decode("GET", self.send(request).await).await
    }

    async fn put_query<T: DeserializeOwned>(
        &self,
        path: &str,
        token: &str,
        query: &[(&str, String)],
    ) -> Result<T, ApiError> {
        let mut url = self.endpoint(path)?;
        if !query.is_empty() {
            url.query_pairs_mut()
                .extend_pairs(query.iter().map(|(key, value)| (*key, value.as_str())));
        }
        let request = self.http.put(url).bearer_auth(token);
        decode("PUT", self.send(request).await).await
    }

    /// `GET /messages?page=&page_size=`: newest first.
    pub async fn messages(
        &self,
        token: &str,
        page: u32,
        page_size: u32,
    ) -> Result<MessagePage, ApiError> {
        self.get_query(
            PATH_MESSAGES,
            token,
            &[
                ("page", page.to_string()),
                ("page_size", page_size.to_string()),
            ],
        )
        .await
    }

    /// `GET /messages/unread-count`.
    pub async fn unread_count(&self, token: &str) -> Result<u64, ApiError> {
        let count: UnreadCount = self.get_bearer(PATH_MESSAGES_UNREAD, token).await?;
        Ok(count.count)
    }

    /// `GET /messages/unread-stream`: opens an SSE stream for real-time unread
    /// badge updates using the streaming HTTP client (no global 20 s timeout).
    pub async fn open_unread_stream(
        &self,
        token: &str,
        header_timeout: Duration,
    ) -> Result<crate::sse::UnreadStream, ApiError> {
        let request = self
            .stream_http
            .get(self.endpoint(PATH_MESSAGES_UNREAD_STREAM)?)
            .bearer_auth(token)
            .header(reqwest::header::ACCEPT, "text/event-stream")
            .header(reqwest::header::CACHE_CONTROL, "no-store");
        let response = tokio::time::timeout(
            header_timeout,
            self.send_with(&self.stream_http, &self.stream_direct, request),
        )
        .await
        .map_err(|_| ApiError::Decode("unread stream header timeout"))?
        .map_err(ApiError::Transport)?;
        let response = check_status("GET", response).await?;
        if response.status() != StatusCode::OK {
            return Err(ApiError::Decode("unread stream unexpected status"));
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok());
        if !crate::sse::is_event_stream(content_type) {
            return Err(ApiError::Decode(
                "unread stream did not return text/event-stream",
            ));
        }
        Ok(crate::sse::UnreadStream::new(response))
    }

    /// `PUT /messages/{id}/read` (idempotent).
    pub async fn mark_message_read(&self, token: &str, id: u64) -> Result<(), ApiError> {
        let _: Value = self
            .put_query(&format!("{PATH_MESSAGES}/{id}/read"), token, &[])
            .await?;
        Ok(())
    }

    /// `POST /devices/register`: registers (or re-registers) this install for
    /// push. On the desktop channel the push token is only in this answer.
    pub async fn register_device(
        &self,
        token: &str,
        body: &crate::device::DeviceRegistrationRequest,
    ) -> Result<DeviceRegistration, ApiError> {
        let request = self
            .http
            .post(self.endpoint(PATH_DEVICES_REGISTER)?)
            .bearer_auth(token)
            .json(body);
        decode("POST", self.send(request).await).await
    }

    /// `POST /devices/unregister`: disables the device holding an APNs or
    /// FCM `push_token` (official channels; desktop devices use
    /// [`Self::delete_device`]).
    pub async fn unregister_push_token(
        &self,
        token: &str,
        push_token: &str,
    ) -> Result<(), ApiError> {
        let request = self
            .http
            .post(self.endpoint(PATH_DEVICES_UNREGISTER)?)
            .bearer_auth(token)
            .json(&serde_json::json!({ "token": push_token }));
        let response = self.send(request).await.map_err(ApiError::Transport)?;
        check_status("POST", response).await.map(|_| ())
    }

    /// `DELETE /devices/{id}`; an unknown device counts as deleted.
    pub async fn delete_device(&self, token: &str, id: u64) -> Result<(), ApiError> {
        let request = self
            .http
            .delete(self.endpoint(&format!("{PATH_DEVICES}/{id}"))?)
            .bearer_auth(token);
        let response = self.send(request).await.map_err(ApiError::Transport)?;
        match check_status("DELETE", response).await {
            Ok(_) => Ok(()),
            Err(ApiError::Status { status, .. }) if status == StatusCode::NOT_FOUND => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// `GET /devices/apple/config`: topic and environment availability (#539).
    pub async fn apple_push_config(
        &self,
        token: &str,
    ) -> Result<crate::device::ApplePushConfig, ApiError> {
        self.get_bearer(PATH_APPLE_CONFIG, token).await
    }

    /// `POST /devices/apple/installations`: resolve or create an installation proof.
    pub async fn resolve_apple_installation(
        &self,
        token: &str,
        body: &crate::device::AppleInstallationRequest,
    ) -> Result<crate::device::AppleInstallationResponse, ApiError> {
        if !crate::device::valid_non_nil_uuid(&body.installation_id) {
            return Err(ApiError::Config("invalid Apple installation id"));
        }
        let request = self
            .http
            .post(self.endpoint(PATH_APPLE_INSTALLATIONS)?)
            .bearer_auth(token)
            .json(body);
        decode("POST", self.send(request).await).await
    }

    /// `POST /devices/apple/installations/{id}/bindings`: bind the active login session.
    pub async fn bind_apple_installation(
        &self,
        token: &str,
        installation_id: &str,
        body: &crate::device::AppleBindingRequest,
    ) -> Result<crate::device::AppleInstallationResponse, ApiError> {
        if !crate::device::valid_non_nil_uuid(installation_id)
            || !crate::device::valid_non_nil_uuid(&body.request_id)
            || body
                .expected_binding_id
                .as_deref()
                .is_some_and(|id| !crate::device::valid_non_nil_uuid(id))
        {
            return Err(ApiError::Config("invalid Apple binding request"));
        }
        let path = format!("{PATH_APPLE_INSTALLATIONS}/{installation_id}/bindings");
        let request = self
            .http
            .post(self.endpoint(&path)?)
            .bearer_auth(token)
            .json(body);
        decode("POST", self.send(request).await).await
    }

    /// `POST /devices/apple/installations/{id}/registrations`: register or rotate an APNs token.
    pub async fn register_apple_device(
        &self,
        token: &str,
        installation_id: &str,
        body: &crate::device::AppleRegistrationRequest,
    ) -> Result<crate::device::AppleRegistrationResponse, ApiError> {
        if !crate::device::valid_non_nil_uuid(installation_id)
            || !crate::device::valid_non_nil_uuid(&body.binding_id)
            || !crate::device::valid_non_nil_uuid(&body.request_id)
            || body
                .expected_registration_id
                .as_deref()
                .is_some_and(|id| !crate::device::valid_non_nil_uuid(id))
        {
            return Err(ApiError::Config("invalid Apple registration request"));
        }
        let path = format!("{PATH_APPLE_INSTALLATIONS}/{installation_id}/registrations");
        let request = self
            .http
            .post(self.endpoint(&path)?)
            .bearer_auth(token)
            .json(body);
        decode("POST", self.send(request).await).await
    }

    /// `DELETE /devices/apple/installations/{id}/bindings/{binding_id}` on sign-out.
    pub async fn unbind_apple_installation(
        &self,
        token: &str,
        installation_id: &str,
        binding_id: &str,
        installation_secret: &str,
    ) -> Result<(), ApiError> {
        if !crate::device::valid_non_nil_uuid(installation_id)
            || !crate::device::valid_non_nil_uuid(binding_id)
        {
            return Err(ApiError::Config("invalid Apple unbind identifier"));
        }
        let path = format!("{PATH_APPLE_INSTALLATIONS}/{installation_id}/bindings/{binding_id}");
        let request = self
            .http
            .delete(self.endpoint(&path)?)
            .bearer_auth(token)
            .json(&serde_json::json!({ "installation_secret": installation_secret }));
        let response = self.send(request).await.map_err(ApiError::Transport)?;
        match check_status("DELETE", response).await {
            Ok(_) => Ok(()),
            Err(ApiError::Status { status, .. }) if status == StatusCode::NOT_FOUND => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// `GET /messages/deliveries/{delivery_id}`: exchange a push `delivery_id`
    /// (`push:<id>`) for the current user's authorized inbox message (#539).
    pub async fn message_by_delivery(
        &self,
        token: &str,
        delivery_id: &str,
    ) -> Result<Option<Message>, ApiError> {
        if !crate::device::valid_apple_delivery_id(delivery_id) {
            return Err(ApiError::Config("invalid push delivery id"));
        }
        let path = format!("{PATH_MESSAGES_DELIVERIES}/{delivery_id}");
        match self.get_bearer::<Message>(&path, token).await {
            Ok(message) => Ok(Some(message)),
            Err(ApiError::Status { status, .. }) if status == StatusCode::NOT_FOUND => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// `PUT /messages/{id}/unread`.
    pub async fn mark_message_unread(&self, token: &str, id: u64) -> Result<(), ApiError> {
        let _: Value = self
            .put_query(&format!("{PATH_MESSAGES}/{id}/unread"), token, &[])
            .await?;
        Ok(())
    }

    /// `PUT /messages/read-all?up_to_id=`.
    pub async fn mark_all_messages_read(&self, token: &str, up_to_id: u64) -> Result<(), ApiError> {
        let _: Value = self
            .put_query(
                PATH_MESSAGES_READ_ALL,
                token,
                &[("up_to_id", up_to_id.to_string())],
            )
            .await?;
        Ok(())
    }

    /// `GET /me/proxy-profile` as raw bytes (with any valid `/`-relative
    /// `routing.rule_sets[].url` resolved against `self.base`); the core
    /// validates the document. Explicitly advertises supported ingress
    /// protocols (#1015).
    pub async fn proxy_profile(&self, token: &str) -> Result<Vec<u8>, ApiError> {
        let mut url = self.endpoint(PATH_PROXY_PROFILE)?;
        url.set_query(Some(&format!(
            "protocols={}",
            crate::profile::SUPPORTED_PROTOCOLS_QUERY
        )));
        let request = self
            .http
            .get(url)
            .bearer_auth(token)
            .header("Cache-Control", "no-cache");
        let response = self.send(request).await.map_err(ApiError::Transport)?;
        let response = check_status("GET", response).await?;
        let bytes = response.bytes().await.map_err(ApiError::Transport)?;
        Ok(resolve_profile_rule_set_urls(&bytes, &self.base))
    }

    /// `GET /api/v1/teams/{team_id}/route-dispatch`: fetches per-instance
    /// primary/backup ingress order and failover policy.
    pub async fn route_dispatch(
        &self,
        token: &str,
        team_id: &str,
        instance_id: Option<&str>,
        network_type: Option<crate::route_dispatch::NetworkType>,
    ) -> Result<crate::route_dispatch::RouteDispatchResponse, ApiError> {
        if !crate::route_dispatch::valid_team_id(team_id) {
            return Err(ApiError::Config("invalid team id"));
        }
        let path = format!("{PATH_TEAMS_BASE}/{team_id}/route-dispatch");
        let mut url = self.endpoint(&path)?;
        {
            let mut pairs = url.query_pairs_mut();
            if let Some(instance_id) = instance_id.filter(|id| !id.is_empty()) {
                pairs.append_pair("instance_id", instance_id);
            }
            if let Some(network_type) = network_type {
                pairs.append_pair("network_type", network_type.as_str());
            }
        }
        let existing = url.query().map(str::to_owned);
        let protocols_param = format!("protocols={}", crate::profile::SUPPORTED_PROTOCOLS_QUERY);
        let combined = match existing {
            Some(q) if !q.is_empty() => format!("{q}&{protocols_param}"),
            _ => protocols_param,
        };
        url.set_query(Some(&combined));
        let request = self.http.get(url).bearer_auth(token);
        decode("GET", self.send(request).await).await
    }

    /// `POST /api/v1/teams/{team_id}/route-reports`: submits up to 16
    /// anonymized ingress telemetry samples (`202 Accepted`).
    pub async fn route_reports(
        &self,
        token: &str,
        team_id: &str,
        samples: &[crate::route_dispatch::RouteReportSample],
    ) -> Result<crate::route_dispatch::RouteReportsResponse, ApiError> {
        if !crate::route_dispatch::valid_team_id(team_id) {
            return Err(ApiError::Config("invalid team id"));
        }
        if samples.is_empty() {
            return Ok(crate::route_dispatch::RouteReportsResponse {
                accepted: 0,
                dropped: 0,
            });
        }
        let path = format!("{PATH_TEAMS_BASE}/{team_id}/route-reports");
        let body = crate::route_dispatch::RouteReportsRequest::from_samples_truncated(samples);
        let request = self
            .http
            .post(self.endpoint(&path)?)
            .bearer_auth(token)
            .json(&body);
        decode("POST", self.send(request).await).await
    }
}

fn has_encoded_traversal_char(s: &str) -> bool {
    s.as_bytes().windows(3).any(|w| {
        w[0] == b'%'
            && (w[1..].eq_ignore_ascii_case(b"2e")
                || w[1..].eq_ignore_ascii_case(b"2f")
                || w[1..].eq_ignore_ascii_case(b"5c"))
    })
}

fn clean_rule_set_path(path: &str, allow_empty: bool) -> bool {
    if path.is_empty() {
        return allow_empty;
    }
    path.starts_with('/')
        && !path.starts_with("//")
        && !path.contains("//")
        && !path.bytes().any(|b| b <= b' ' || b == b'\\' || b == b'#')
        && !path.split('/').any(|seg| seg == "." || seg == "..")
        && !has_encoded_traversal_char(path)
}

fn https_rule_set_base(api_base: &str) -> Result<(Url, String), &'static str> {
    let trimmed = api_base.trim();
    if trimmed.is_empty()
        || trimmed
            .bytes()
            .any(|b| b <= b' ' || b == b'\\' || b == b'#' || b == b'?')
    {
        return Err("API base URL is invalid");
    }
    let Some((_, after_scheme)) = trimmed.split_once("://") else {
        return Err("API base URL is invalid");
    };
    if let Some(slash) = after_scheme.find('/') {
        let raw_prefix = after_scheme[slash..].trim_end_matches('/');
        if !clean_rule_set_path(raw_prefix, true) {
            return Err("API base URL path is invalid");
        }
    }
    let mut url = Url::parse(trimmed).map_err(|_| "API base URL is invalid")?;
    if url.scheme() != "https" {
        return Err("API base URL must use HTTPS");
    }
    if url.host_str().is_none_or(str::is_empty)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("API base URL is invalid");
    }
    let prefix = url.path().trim_end_matches('/').to_string();
    if !clean_rule_set_path(&prefix, true) {
        return Err("API base URL path is invalid");
    }
    url.set_path("/");
    Ok((url, prefix))
}

/// Resolves a `/`-relative rule-set path or validates a same-origin `https://`
/// rule-set URL against `api_base` (#667).
pub fn resolve_rule_set_url(api_base: &str, raw: &str) -> Result<String, &'static str> {
    if raw.is_empty() || raw.bytes().any(|b| b <= b' ' || b == b'\\' || b == b'#') {
        return Err("rule set URL is invalid");
    }
    let (mut base, prefix) = https_rule_set_base(api_base)?;
    if raw.starts_with('/') {
        let (raw_path, raw_query) = match raw.split_once('?') {
            Some((path, query)) => (path, Some(query)),
            None => (raw, None),
        };
        if !clean_rule_set_path(raw_path, false) {
            return Err("rule set relative path is invalid");
        }
        base.set_path(&format!("{prefix}{raw_path}"));
        base.set_query(raw_query);
        return Ok(base.into());
    }
    let before_query = raw.split_once('?').map_or(raw, |(path, _)| path);
    let Some((_, after_scheme)) = before_query.split_once("://") else {
        return Err("rule set URL must be an absolute https URL");
    };
    if let Some(slash) = after_scheme.find('/') {
        let raw_path = &after_scheme[slash..];
        if raw_path != "/" && !clean_rule_set_path(raw_path, false) {
            return Err("rule set URL path is invalid");
        }
    }
    let url = Url::parse(raw).map_err(|_| "rule set URL is invalid")?;
    if url.scheme() != "https"
        || url.host_str() != base.host_str()
        || url.port_or_known_default() != base.port_or_known_default()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err("rule set URL must match the API base origin");
    }
    Ok(raw.to_string())
}

/// Rewrites valid `/`-relative `routing.rule_sets[].url` entries onto `api_base`
/// (`https://` only). Profiles whose rule-set URLs are already non-relative are
/// returned byte-for-byte unchanged; malformed or unsafe relative paths stay
/// untouched so `ppvpn-core` rejects them with `RULE_SET_URL_INVALID`.
pub fn resolve_profile_rule_set_urls(raw: &[u8], api_base: &str) -> Vec<u8> {
    let Ok(mut doc) = serde_json::from_slice::<Value>(raw) else {
        return raw.to_vec();
    };
    let Some(sets) = doc
        .pointer_mut("/routing/rule_sets")
        .and_then(Value::as_array_mut)
    else {
        return raw.to_vec();
    };
    if !sets.iter().any(|set| {
        set.get("url")
            .and_then(Value::as_str)
            .is_some_and(|url| url.starts_with('/'))
    }) {
        return raw.to_vec();
    }
    let mut changed = false;
    for set in sets {
        let Some(current) = set.get("url").and_then(Value::as_str) else {
            continue;
        };
        if !current.starts_with('/') {
            continue;
        }
        if let Ok(resolved) = resolve_rule_set_url(api_base, current) {
            if let Some(obj) = set.as_object_mut() {
                obj.insert("url".to_string(), Value::String(resolved));
                changed = true;
            }
        }
    }
    if changed {
        serde_json::to_vec(&doc).unwrap_or_else(|_| raw.to_vec())
    } else {
        raw.to_vec()
    }
}

async fn check_status(
    method: &str,
    response: reqwest::Response,
) -> Result<reqwest::Response, ApiError> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    // Path only: queries (paging cursors) are left out, and credentials
    // travel in headers or bodies, never in the URL.
    let request = format!("{method} {}", response.url().path());
    let retry_after = parse_retry_after(response.headers());
    let problem = response.json::<ApiProblem>().await.ok();
    let (code, message, expired_at, detail) = match problem {
        Some(problem) => (
            problem.code,
            problem.message,
            problem.expired_at,
            problem.detail,
        ),
        None => (None, None, None, None),
    };
    let expired_at = expired_at.filter(|at| is_timestamp(at));
    let code = code.filter(|code| code.len() <= MAX_PROBLEM_CODE_LEN);
    if let Some(message) = message.filter(|message| !message.is_empty()) {
        tracing::info!(
            %request,
            status = status.as_u16(),
            code = code.as_deref().unwrap_or(""),
            "backend problem: {}",
            message.chars().take(300).collect::<String>()
        );
    }
    Err(ApiError::Status {
        request,
        status,
        code,
        expired_at,
        detail: detail.as_deref().and_then(display_detail),
        retry_after,
    })
}

/// Parses an integer-seconds `Retry-After` response header.
fn parse_retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let raw = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?;
    let secs: u64 = raw.trim().parse().ok()?;
    Some(Duration::from_secs(secs))
}

/// `detail` as one printable line of at most [`MAX_PROBLEM_DETAIL_LEN`]
/// characters, or `None` when nothing is left.
fn display_detail(detail: &str) -> Option<String> {
    let line = detail
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_PROBLEM_DETAIL_LEN)
        .collect::<String>();
    (!line.is_empty()).then_some(line)
}

/// Marks the subscription end inside a `SubscriptionExpired` error detail.
pub const EXPIRED_AT_TAG: &str = "expired_at=";

/// A plausible RFC 3339 timestamp (only its characters and length are
/// checked; it is shown, never computed with).
fn is_timestamp(value: &str) -> bool {
    (10..=40).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b':' | b'+' | b'.'))
}

/// The subscription end carried in a `SubscriptionExpired` detail.
pub fn expired_at_from_detail(detail: &str) -> Option<String> {
    detail
        .split(' ')
        .find_map(|part| part.strip_prefix(EXPIRED_AT_TAG))
        .filter(|at| is_timestamp(at))
        .map(str::to_string)
}

async fn decode<T: DeserializeOwned>(
    method: &str,
    sent: Result<reqwest::Response, reqwest::Error>,
) -> Result<T, ApiError> {
    let response = check_status(method, sent.map_err(ApiError::Transport)?).await?;
    let bytes = response.bytes().await.map_err(ApiError::Transport)?;
    serde_json::from_slice(&bytes)
        .map_err(|_| ApiError::Decode("backend returned an invalid response"))
}

// ---------------------------------------------------------------------------
// Response models
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Messages (notifications)
// ---------------------------------------------------------------------------

/// One backend message, parsed leniently (old messages may lack fields).
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct Message {
    pub id: u64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub content: String,
    #[serde(default, rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub event_key: String,
    #[serde(default)]
    pub severity: String,
    #[serde(default)]
    pub deep_link: String,
    #[serde(default)]
    pub push: bool,
    #[serde(default)]
    pub is_read: bool,
    #[serde(default)]
    pub created_at: String,
}

/// `POST /devices/register` answer.
#[derive(Deserialize, Debug)]
pub struct DeviceRegistration {
    pub id: u64,
    /// The self-hosted channel's token (desktop platforms only; empty for
    /// APNs and FCM devices).
    #[serde(default)]
    pub push_token: String,
}

#[derive(Deserialize, Debug, Default)]
pub struct MessagePage {
    #[serde(default)]
    pub items: Vec<Message>,
    #[serde(default)]
    pub total: u64,
}

#[derive(Deserialize)]
struct UnreadCount {
    #[serde(default)]
    count: u64,
}

#[derive(Deserialize)]
struct UserResponse {
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    avatar: Option<String>,
    /// Not in the backend's `/users/me` today (identifiers live in
    /// credentials); read when it is added.
    #[serde(default)]
    email: Option<String>,
}

/// The signed-in user (`GET /users/me`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct UserInfo {
    pub id: String,
    pub name: String,
    pub avatar_url: Option<String>,
    pub email: Option<String>,
}

impl UserResponse {
    fn into_user_info(self) -> UserInfo {
        UserInfo {
            id: self.id,
            name: self.name,
            avatar_url: self.avatar.filter(|url| !url.is_empty()),
            email: self.email.filter(|email| !email.trim().is_empty()),
        }
    }
}

#[derive(Deserialize)]
struct TeamListResponse {
    #[serde(default)]
    items: Vec<TeamEntry>,
}

/// One `GET /me/teams` item.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct TeamEntry {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub is_personal: bool,
    /// The team the current access token is bound to.
    #[serde(default)]
    pub is_default: bool,
    /// `active`, `disabled` or `deleted`; absent means active.
    #[serde(default)]
    pub status: Option<String>,
}

impl TeamEntry {
    /// `active`, or no status at all.
    pub fn is_active(&self) -> bool {
        matches!(self.status.as_deref(), None | Some("active"))
    }
}

#[derive(Deserialize)]
pub struct SwitchTeamResponse {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub is_personal: bool,
    #[serde(default)]
    pub token: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    struct Layer(&'static str, Option<Box<Layer>>);

    impl std::fmt::Display for Layer {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(self.0)
        }
    }

    impl std::error::Error for Layer {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            self.1.as_deref().map(|layer| layer as _)
        }
    }

    #[test]
    fn the_error_chain_names_every_cause_once() {
        let error = Layer(
            "error sending request for url (https://www.example.com/x)",
            Some(Box::new(Layer(
                "client error (SendRequest)",
                Some(Box::new(Layer(
                    "connection closed before message completed",
                    Some(Box::new(Layer(
                        "connection closed before message completed",
                        None,
                    ))),
                ))),
            ))),
        );
        assert_eq!(
            error_chain(&error),
            "error sending request for url (https://www.example.com/x): \
             client error (SendRequest): connection closed before message completed"
        );
        assert_eq!(error_chain(&Layer("timed out", None)), "timed out");
    }

    fn api(base: &str, trust_local_backend: bool) -> Api {
        Api::new(ApiConfig {
            base: base.to_string(),
            header_audience: Some("app".to_string()),
            token_audience: "app".to_string(),
            accept_language: None,
            trust_local_backend,
        })
    }

    #[test]
    fn client_presets_differ_only_in_audience() {
        let desktop = ApiConfig::desktop("https://api.example.com", Some("zh-CN".into()), true);
        assert_eq!(desktop.header_audience.as_deref(), Some("ppvpn"));
        assert_eq!(desktop.token_audience, "ppvpn");
        assert_eq!(desktop.accept_language.as_deref(), Some("zh-CN"));
        assert!(desktop.trust_local_backend);
        let cli = ApiConfig::cli("https://api.example.com", None, false);
        assert_eq!(cli.header_audience, None);
        assert_eq!(cli.token_audience, "cli");
        assert_eq!(cli.base, "https://api.example.com");
        assert!(!cli.trust_local_backend);
    }

    #[test]
    fn requests_carry_the_configured_language() {
        let headers = language_headers("zh-CN");
        assert_eq!(headers[reqwest::header::ACCEPT_LANGUAGE], "zh-CN");
        // Not a valid header value: no header rather than a failed client.
        assert!(language_headers("zh\nCN").is_empty());
    }

    #[test]
    fn team_status_marks_disabled_teams_inactive() {
        let entries: Vec<TeamEntry> = serde_json::from_str(
            r#"[{"id":"a","name":"A","status":"active"},{"id":"b","name":"B","status":"disabled"},{"id":"c","name":"C"},{"id":"d","name":"D","status":"deleted"}]"#,
        )
        .unwrap();
        let active: Vec<bool> = entries.iter().map(TeamEntry::is_active).collect();
        assert_eq!(active, [true, false, true, false]);
    }

    #[test]
    fn user_email_is_optional() {
        let user: UserResponse =
            serde_json::from_str(r#"{"id":"u1","name":"N","avatar":"","email":"a@example.com"}"#)
                .unwrap();
        let info = user.into_user_info();
        assert_eq!(info.email.as_deref(), Some("a@example.com"));
        assert_eq!(info.avatar_url, None);
        let user: UserResponse = serde_json::from_str(r#"{"id":"u1","name":"N"}"#).unwrap();
        assert_eq!(user.into_user_info().email, None);
    }

    #[test]
    fn expired_at_survives_the_detail_round_trip() {
        let detail =
            format!("GET /x -> HTTP 400 SUBSCRIPTION_EXPIRED {EXPIRED_AT_TAG}2026-09-01T00:00:00Z");
        assert_eq!(
            expired_at_from_detail(&detail).as_deref(),
            Some("2026-09-01T00:00:00Z")
        );
        assert_eq!(
            expired_at_from_detail("HTTP 400 SUBSCRIPTION_EXPIRED"),
            None
        );
        let problem: ApiProblem = serde_json::from_str(
            r#"{"code":"SUBSCRIPTION_EXPIRED","expires_at":"2026-09-01T00:00:00Z"}"#,
        )
        .unwrap();
        assert_eq!(problem.expired_at.as_deref(), Some("2026-09-01T00:00:00Z"));
        assert!(!is_timestamp("x y"));
    }

    #[test]
    fn problem_fields_are_read_at_the_root() {
        // The backend's problem+json: root-level fields, no `data` wrapper.
        let problem: ApiProblem = serde_json::from_str(
            r#"{"type":"about:blank","title":"Not Found","status":404,"detail":"no subscription","code":"SUBSCRIPTION_REQUIRED"}"#,
        )
        .unwrap();
        assert_eq!(problem.code.as_deref(), Some(PROBLEM_SUBSCRIPTION_REQUIRED));
        assert_eq!(problem.expired_at, None);
        assert_eq!(problem.detail.as_deref(), Some("no subscription"));
    }

    #[test]
    fn a_problem_detail_is_kept_as_one_short_line() {
        assert_eq!(
            display_detail("  no active\n subscription\t ").as_deref(),
            Some("no active subscription")
        );
        assert_eq!(display_detail("\u{1b}[31m").as_deref(), Some("[31m"));
        assert_eq!(display_detail(" \r\n "), None);
        let long = "x".repeat(MAX_PROBLEM_DETAIL_LEN + 50);
        assert_eq!(
            display_detail(&long).map(|d| d.chars().count()),
            Some(MAX_PROBLEM_DETAIL_LEN)
        );
    }

    #[test]
    fn credential_errors_are_classified() {
        let status = |status: u16, problem: Option<&str>| ApiError::Status {
            expired_at: None,
            detail: None,
            retry_after: None,
            request: "GET /api/v1/users/me".to_string(),
            status: StatusCode::from_u16(status).unwrap(),
            code: problem.map(str::to_string),
        };
        assert!(status(401, None).is_terminal_credential());
        assert!(status(403, None).is_terminal_credential());
        assert!(!status(403, Some(PROBLEM_TEAM_DISABLED)).is_terminal_credential());
        assert!(status(403, Some(PROBLEM_TEAM_DISABLED)).is_team_disabled());
        assert!(!status(500, None).is_terminal_credential());
        assert!(status(503, None).is_transient());
        assert!(status(429, None).is_rate_limited());
    }

    #[test]
    fn subscription_problems_are_classified() {
        let problem = |status: u16, code: Option<&str>| {
            subscription_problem(StatusCode::from_u16(status).unwrap(), code)
        };
        use SubscriptionProblem::*;
        assert_eq!(
            problem(403, Some(PROBLEM_TEAM_DISABLED)),
            Some(TeamDisabled)
        );
        assert_eq!(
            problem(404, Some(PROBLEM_TEAM_DISSOLVED)),
            Some(TeamDisabled)
        );
        // The team codes count only with their own status.
        assert_eq!(problem(400, Some(PROBLEM_TEAM_DISABLED)), None);
        assert_eq!(problem(403, Some(PROBLEM_TEAM_DISSOLVED)), None);
        assert_eq!(problem(400, Some("SUBSCRIPTION_EXPIRED")), Some(Expired));
        for code in [
            "SUBSCRIPTION_NOT_FOUND",
            "SUBSCRIPTION_NOT_ACTIVE",
            "POINTS_NO_ACTIVE_SUBSCRIPTION",
        ] {
            assert_eq!(problem(409, Some(code)), Some(NoSubscription), "{code}");
        }
        assert_eq!(problem(402, None), Some(NoSubscription));
        // The proxy-profile 404 codes; older backends send `NOT_FOUND` or
        // no code for both, which stays unclassified.
        assert_eq!(
            problem(404, Some(PROBLEM_SUBSCRIPTION_REQUIRED)),
            Some(NoSubscription)
        );
        assert_eq!(
            problem(404, Some(PROBLEM_PROXY_NODES_NOT_READY)),
            Some(NodesNotReady)
        );
        assert_eq!(problem(404, Some("NOT_FOUND")), None);
        assert_eq!(problem(404, None), None);
        assert_eq!(problem(404, Some("SOMETHING_NEW")), None);
        assert_eq!(problem(401, None), None);
        assert_eq!(ApiError::Decode("x").subscription_problem(), None);
    }

    #[test]
    fn only_loopback_hosts_are_local() {
        for base in [
            "http://127.0.0.1:8080",
            "http://localhost",
            "http://[::1]:9",
        ] {
            assert!(is_loopback_base(base), "{base}");
        }
        for base in [
            "http://192.0.2.10",
            "https://api.example.com",
            "http://127.0.0.1.nip.io",
            "http://localhost.example.com",
            "not a url",
        ] {
            assert!(!is_loopback_base(base), "{base}");
        }
        // The switch never relaxes a remote backend.
        assert!(!api("http://api.example.com", true).trusts_local_backend());
        assert!(api("http://127.0.0.1:9", true).trusts_local_backend());
    }

    #[test]
    fn endpoint_keeps_base_prefix_and_requires_https() {
        let prefixed = api("https://api.example.com/prefix/", false);
        assert_eq!(
            prefixed.endpoint(PATH_USERS_ME).unwrap().as_str(),
            "https://api.example.com/prefix/api/v1/users/me"
        );
        assert!(api("http://api.example.com", false)
            .endpoint(PATH_USERS_ME)
            .is_err());
        assert!(api("http://api.example.com", true)
            .endpoint(PATH_USERS_ME)
            .is_err());
        // Under the switch plain http works for a loopback base in release
        // builds too; debug builds allow it anyway.
        assert!(api("http://127.0.0.1:8080", true)
            .endpoint(PATH_USERS_ME)
            .is_ok());
    }

    #[test]
    fn rule_set_relative_urls_resolve_onto_https_api_base() {
        let sha = "b2dd6474ef2e88c1e1d7c143fdae5eab913149e34acd47c53061b5fa64e45da6";
        let rel = format!("/api/v1/proxy-profile/rule-sets/ads/{sha}.srs");
        assert_eq!(
            resolve_rule_set_url("https://mirror.example.com", &rel).unwrap(),
            format!("https://mirror.example.com{rel}")
        );
        assert_eq!(
            resolve_rule_set_url("https://203.0.113.9:8443/base/", &rel).unwrap(),
            format!("https://203.0.113.9:8443/base{rel}")
        );
        assert_eq!(
            resolve_rule_set_url(
                "https://WWW.EXAMPLE.COM:443",
                "https://www.example.com/api/v1/proxy-profile/rule-sets/ads/x.srs"
            )
            .unwrap(),
            "https://www.example.com/api/v1/proxy-profile/rule-sets/ads/x.srs"
        );

        for bad in [
            "//evil.example/ads.srs",
            r"/\evil.example/ads.srs",
            "/api/v1/../admin",
            "/./api/v1/ads.srs",
            "/api/v1/%2e%2e/admin",
            "/api/v1/%2F../admin",
            "/api/v1/%5c../admin",
            "/api/v1/ads.srs#frag",
            "http://mirror.example.com/ads.srs",
            "https://evil.example.com/ads.srs",
            "https://mirror.example.com/api/../ads.srs",
        ] {
            assert!(
                resolve_rule_set_url("https://mirror.example.com", bad).is_err(),
                "{bad}"
            );
        }
        assert!(resolve_rule_set_url("http://127.0.0.1:8080", &rel).is_err());
        assert!(resolve_rule_set_url("https://u:p@mirror.example.com", &rel).is_err());
    }

    #[test]
    fn profile_rule_set_rewriting_preserves_existing_bytes_and_leaves_bad_paths_for_core() {
        let absolute = include_bytes!("../tests/fixtures/proxy-profile.json");
        assert_eq!(
            resolve_profile_rule_set_urls(absolute, "https://example.com"),
            absolute,
            "profiles without relative rule-set URLs stay byte-for-byte identical"
        );

        let raw = br#"{"schema_version":1,"revision":"r1","routing":{"rule_sets":[
            {"id":"ads","url":"/api/v1/proxy-profile/rule-sets/ads/0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef.srs","sha256":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"},
            {"id":"bad","url":"//evil.example/x.srs","sha256":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"}
        ]}}"#;
        let rewritten =
            resolve_profile_rule_set_urls(raw, "https://mirror.example.net:8443/prefix");
        let doc: Value = serde_json::from_slice(&rewritten).unwrap();
        assert_eq!(
            doc["routing"]["rule_sets"][0]["url"],
            "https://mirror.example.net:8443/prefix/api/v1/proxy-profile/rule-sets/ads/0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef.srs"
        );
        assert_eq!(
            doc["routing"]["rule_sets"][1]["url"],
            "//evil.example/x.srs"
        );
    }

    #[tokio::test]
    async fn apple_push_and_delivery_reject_malformed_identifiers_before_network() {
        let client = api("https://api.example.com", false);
        assert!(matches!(
            client
                .message_by_delivery("tok", "push:1/../../users/me")
                .await,
            Err(ApiError::Config(_))
        ));
        assert!(matches!(
            client.message_by_delivery("tok", "push:0").await,
            Err(ApiError::Config(_))
        ));
        assert!(matches!(
            client
                .unbind_apple_installation("tok", "../bad", "not-uuid", "secret")
                .await,
            Err(ApiError::Config(_))
        ));
    }

    async fn serve_once(
        status_line: &'static str,
        extra_headers: &'static str,
        body: &'static str,
    ) -> (String, tokio::task::JoinHandle<String>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let mut content_length = 0usize;
            let mut header_end = None;
            loop {
                let n = stream.read(&mut chunk).await.unwrap();
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                if header_end.is_none() {
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = Some(pos + 4);
                        let headers = String::from_utf8_lossy(&buf[..pos]);
                        for line in headers.lines() {
                            if let Some((k, v)) = line.split_once(':') {
                                if k.eq_ignore_ascii_case("content-length") {
                                    content_length = v.trim().parse().unwrap_or(0);
                                }
                            }
                        }
                    }
                }
                if let Some(end) = header_end {
                    if buf.len() >= end + content_length {
                        break;
                    }
                }
            }
            let response = format!(
                "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{extra_headers}\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
            let _ = stream.shutdown().await;
            String::from_utf8_lossy(&buf).into_owned()
        });
        (format!("http://{addr}"), handle)
    }

    #[tokio::test]
    async fn route_dispatch_fetches_plan_and_sends_optional_query_params() {
        let body = r#"{
            "schema_version": 1,
            "generated_at": "2026-12-17T12:00:00Z",
            "carrier": "cu",
            "period": "day",
            "ttl_seconds": 300,
            "policy": {
                "min_dwell_seconds": 60,
                "recovery_hysteresis_seconds": 120,
                "handshake_timeout_ms": 2000,
                "stall_window_seconds": 10,
                "stall_min_bps": 32768
            },
            "instances": [{
                "instance_id": "inst-1",
                "node_id": "node-1",
                "entry_key": "sg-1",
                "ttl_seconds": 180,
                "primary": {
                    "endpoint_key": "ep-1",
                    "tier_rank": 1,
                    "entry_latency_threshold_ms": 100,
                    "health_state": "healthy"
                },
                "backups": [{
                    "endpoint_key": "ep-2",
                    "tier_rank": 2,
                    "entry_latency_threshold_ms": 150,
                    "health_state": "degraded"
                }]
            }]
        }"#;
        let (base, server) = serve_once("200 OK", "", body).await;
        let client = api(&base, true);
        let resp = client
            .route_dispatch(
                "tok-1",
                "team-42",
                Some("inst-1"),
                Some(crate::route_dispatch::NetworkType::Wifi),
            )
            .await
            .unwrap();
        let req = server.await.unwrap();
        assert!(req.starts_with(
            "GET /api/v1/teams/team-42/route-dispatch?instance_id=inst-1&network_type=wifi&protocols=anytls,vless,shadowsocks,sail HTTP/1.1"
        ));
        assert!(
            req.contains("authorization: Bearer tok-1")
                || req.contains("Authorization: Bearer tok-1")
        );
        assert_eq!(resp.schema_version, 1);
        assert_eq!(resp.instances[0].primary.endpoint_key, "ep-1");
        assert_eq!(
            resp.instances[0].backups[0].health_state,
            crate::route_dispatch::RouteHealthState::Degraded
        );
    }

    #[tokio::test]
    async fn route_reports_accepts_202_truncates_to_16_and_handles_empty() {
        let client = api("http://127.0.0.1:1", true);
        let empty = client.route_reports("tok", "team-1", &[]).await.unwrap();
        assert_eq!(empty.accepted, 0);
        assert_eq!(empty.dropped, 0);

        let (base, server) = serve_once("202 Accepted", "", r#"{"accepted":16,"dropped":0}"#).await;
        let client = api(&base, true);
        let samples: Vec<crate::route_dispatch::RouteReportSample> = (0..20)
            .map(|i| crate::route_dispatch::RouteReportSample {
                endpoint_key: format!("ep-{i}"),
                sampled_at: "2026-12-17T12:00:00Z".into(),
                window_seconds: 60,
                network_type: crate::route_dispatch::NetworkType::Cellular,
                attempts: 5,
                successes: 5,
                handshake_timeouts: 0,
                rtt_p50_ms: 50,
                rtt_p90_ms: 90,
                loss_ppm: 0,
                download_bps_p50: 5_000_000,
                stall_events: 0,
            })
            .collect();
        let resp = client
            .route_reports("tok-2", "team-42", &samples)
            .await
            .unwrap();
        let req = server.await.unwrap();
        assert!(req.starts_with("POST /api/v1/teams/team-42/route-reports HTTP/1.1"));
        let (_, json_body) = req.split_once("\r\n\r\n").unwrap();
        let sent: crate::route_dispatch::RouteReportsRequest =
            serde_json::from_str(json_body).unwrap();
        assert_eq!(
            sent.samples.len(),
            crate::route_dispatch::MAX_ROUTE_REPORT_SAMPLES
        );
        assert_eq!(resp.accepted, 16);
        assert_eq!(resp.dropped, 0);
    }

    #[tokio::test]
    async fn route_dispatch_maps_429_retry_after_and_subscription_errors() {
        let (base, server) = serve_once(
            "429 Too Many Requests",
            "Retry-After: 45\r\n",
            r#"{"code":"RATE_LIMITED","detail":"slow down"}"#,
        )
        .await;
        let err = api(&base, true)
            .route_dispatch("tok", "team-1", None, None)
            .await
            .unwrap_err();
        let _ = server.await.unwrap();
        assert!(err.is_rate_limited());
        assert!(err.is_transient());
        assert_eq!(err.retry_after(), Some(Duration::from_secs(45)));

        for (status_line, body, expected) in [
            (
                "404 Not Found",
                r#"{"code":"SUBSCRIPTION_REQUIRED"}"#,
                SubscriptionProblem::NoSubscription,
            ),
            (
                "400 Bad Request",
                r#"{"code":"SUBSCRIPTION_EXPIRED","expired_at":"2026-12-01T00:00:00Z"}"#,
                SubscriptionProblem::Expired,
            ),
            (
                "404 Not Found",
                r#"{"code":"PROXY_NODES_NOT_READY"}"#,
                SubscriptionProblem::NodesNotReady,
            ),
        ] {
            let (base, server) = serve_once(status_line, "", body).await;
            let err = api(&base, true)
                .route_dispatch("tok", "team-1", None, None)
                .await
                .unwrap_err();
            let _ = server.await.unwrap();
            assert_eq!(err.subscription_problem(), Some(expected), "{body}");
        }
    }

    #[tokio::test]
    async fn route_dispatch_and_reports_reject_malformed_team_id_before_network() {
        let client = api("https://api.example.com", false);
        assert!(matches!(
            client.route_dispatch("tok", "../other", None, None).await,
            Err(ApiError::Config(_))
        ));
        assert!(matches!(
            client.route_reports("tok", "team/1", &[]).await,
            Err(ApiError::Config(_))
        ));
    }
}
