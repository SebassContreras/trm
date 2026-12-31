//! Private VAPID key management, Web Push subscription persistence (`0700`/`0600`),
//! and privacy-preserving push delivery on `done` and `WaitingApproval` transitions.
//!
//! Because Web Push transits Apple/Google push servers, payloads carry ONLY minimal metadata
//! (`daemon_id`, `project`, `tab`, `pane`, `agent`, `session`, `kind`) — never chat text,
//! prompts, approval bodies, or secrets.

use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, Read as _, Write as _},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use axum::http::Uri;
use base64ct::{Base64UrlUnpadded, Encoding as _};
use jiff::Timestamp;
use reqwest::{
    StatusCode,
    dns::{Addrs, Name, Resolve, Resolving},
};
use rustix::fs::{Mode, OFlags};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::{sync::mpsc, task::JoinSet};
use web_push_native::{
    Auth, WebPushBuilder,
    jwt_simple::algorithms::{ECDSAP256PublicKeyLike as _, ES256KeyPair},
    p256::PublicKey,
};

use crate::{
    api::{PushConfigDto, SseEvent},
    daemon::DaemonHub,
};

const VAPID_FILE: &str = "vapid.json";
const SUBSCRIPTIONS_FILE: &str = "push-subscriptions.json";
const MAX_SUBSCRIPTIONS: usize = 20;
const MAX_ENDPOINT_LEN: usize = 2048;
const MAX_P256DH_LEN: usize = 128;
const MAX_AUTH_LEN: usize = 64;
const MAX_STATE_FILE_BYTES: u64 = 128 * 1024;
const PUSH_TIMEOUT: Duration = Duration::from_secs(10);
const DISPATCH_QUEUE_CAPACITY: usize = 64;

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PushEventKind {
    Done,
    WaitingApproval,
}

/// Minimal metadata-only Web Push payload (strictly free of chat text, prompts, or secrets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushPayload {
    pub kind: PushEventKind,
    pub daemon_id: String,
    pub session: u64,
    pub project: String,
    pub tab: String,
    pub pane: String,
    pub agent: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct StoredSubscription {
    endpoint: String,
    p256dh: String,
    auth: String,
    #[serde(skip)]
    generation: u64,
}

#[derive(Serialize, Deserialize)]
struct StoredVapidKey {
    private_key: String,
}

#[derive(Debug, Error)]
pub enum PushError {
    #[error("Web Push is unavailable on this server")]
    Disabled,
    #[error("invalid push endpoint: {0}")]
    InvalidEndpoint(&'static str),
    #[error("invalid push encryption key: {0}")]
    InvalidKey(&'static str),
    #[error("maximum of {MAX_SUBSCRIPTIONS} push subscriptions reached")]
    TooManySubscriptions,
    #[error("cannot initialize push HTTP client: {0}")]
    HttpClient(#[from] reqwest::Error),
    #[error("cannot persist push state: {0}")]
    Io(#[from] io::Error),
    #[error("cannot encode push state: {0}")]
    Json(#[from] serde_json::Error),
}

struct PushInner {
    subscriptions: Vec<StoredSubscription>,
    next_gen: u64,
}

/// Manages VAPID keys, persisted subscriptions, and non-blocking background Web Push delivery.
#[derive(Clone)]
pub struct PushService {
    enabled: bool,
    vapid: Option<Arc<ES256KeyPair>>,
    vapid_public_b64: Arc<String>,
    contact: Arc<String>,
    allow_local_http: bool,
    subs_path: Option<PathBuf>,
    client: Option<reqwest::Client>,
    inner: Arc<RwLock<PushInner>>,
    dispatcher_started: Arc<AtomicBool>,
}

impl PushService {
    /// Loads or creates VAPID keys and push subscriptions in `state_dir` (`0700`/`0600`).
    pub fn load_dir(state_dir: &Path, owner_login: &str) -> Result<Self, PushError> {
        Self::load_dir_inner(state_dir, owner_login, false)
    }

    /// Test-only constructor allowing `http://127.0.0.1` / `http://localhost` push endpoints
    /// so E2E tests can run against a local mock push server.
    #[cfg(any(test, feature = "test-support"))]
    pub fn load_dir_allow_local_http(
        state_dir: &Path,
        owner_login: &str,
    ) -> Result<Self, PushError> {
        Self::load_dir_inner(state_dir, owner_login, true)
    }

    /// Disabled push service (returned when push state cannot be initialized or in non-push tests).
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            vapid: None,
            vapid_public_b64: Arc::new(String::new()),
            contact: Arc::new(String::new()),
            allow_local_http: false,
            subs_path: None,
            client: None,
            inner: Arc::new(RwLock::new(PushInner {
                subscriptions: Vec::new(),
                next_gen: 1,
            })),
            dispatcher_started: Arc::new(AtomicBool::new(false)),
        }
    }

    fn load_dir_inner(
        state_dir: &Path,
        owner_login: &str,
        allow_local_http: bool,
    ) -> Result<Self, PushError> {
        ensure_private_dir(state_dir)?;
        let vapid_path = state_dir.join(VAPID_FILE);
        let vapid = load_or_create_vapid(&vapid_path)?;
        let pub_b64 = encode_vapid_public(&vapid);

        let subs_path = state_dir.join(SUBSCRIPTIONS_FILE);
        let (subscriptions, next_gen) = load_subscriptions(&subs_path, allow_local_http)?;
        let client = build_http_client(allow_local_http)?;

        Ok(Self {
            enabled: true,
            vapid: Some(Arc::new(vapid)),
            vapid_public_b64: Arc::new(pub_b64),
            contact: Arc::new(vapid_contact(owner_login)),
            allow_local_http,
            subs_path: Some(subs_path),
            client: Some(client),
            inner: Arc::new(RwLock::new(PushInner {
                subscriptions,
                next_gen,
            })),
            dispatcher_started: Arc::new(AtomicBool::new(false)),
        })
    }

    pub fn config(&self) -> PushConfigDto {
        let count = if self.enabled {
            self.read().subscriptions.len()
        } else {
            0
        };
        PushConfigDto {
            enabled: self.enabled,
            vapid_public_key: (*self.vapid_public_b64).clone(),
            subscription_count: count,
        }
    }

    pub fn subscription_count(&self) -> usize {
        self.read().subscriptions.len()
    }

    /// Validates and persists one browser Web Push subscription (idempotent upsert by endpoint,
    /// storing canonical base64url keys and bumping the entry's generation ID).
    pub fn subscribe(
        &self,
        endpoint: String,
        p256dh: String,
        auth: String,
    ) -> Result<(), PushError> {
        if !self.enabled {
            return Err(PushError::Disabled);
        }
        let mut sub = validate_subscription(endpoint, p256dh, auth, self.allow_local_http)?;
        let mut guard = self.write();
        let generation = guard.next_gen;
        sub.generation = generation;
        let mut next = guard.subscriptions.clone();
        if let Some(existing) = next.iter_mut().find(|s| s.endpoint == sub.endpoint) {
            *existing = sub;
        } else {
            if next.len() >= MAX_SUBSCRIPTIONS {
                return Err(PushError::TooManySubscriptions);
            }
            next.push(sub);
        }
        self.persist_subscriptions(&next)?;
        guard.subscriptions = next;
        guard.next_gen = guard.next_gen.saturating_add(1);
        Ok(())
    }

    /// Removes a subscription matching `endpoint`. Returns `true` if one was removed.
    pub fn unsubscribe(&self, endpoint: &str) -> Result<bool, PushError> {
        if !self.enabled {
            return Err(PushError::Disabled);
        }
        let trimmed = endpoint.trim();
        let mut guard = self.write();
        let before = guard.subscriptions.len();
        let mut next = guard.subscriptions.clone();
        next.retain(|s| s.endpoint != trimmed);
        if next.len() == before {
            return Ok(false);
        }
        self.persist_subscriptions(&next)?;
        guard.subscriptions = next;
        Ok(true)
    }

    /// Spawns the background Web Push observer + delivery worker at most once (idempotent).
    /// No-ops when the push service is disabled.
    pub(crate) fn spawn_dispatcher(&self, hub: &DaemonHub) {
        if !self.enabled {
            return;
        }
        if self.dispatcher_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let (tx, rx) = mpsc::channel::<PushPayload>(DISPATCH_QUEUE_CAPACITY);
        let observer_hub = hub.clone();
        tokio::spawn(async move {
            run_observer(observer_hub, tx).await;
        });
        let worker_service = self.clone();
        let worker_shutdown = hub.subscribe_shutdown();
        tokio::spawn(async move {
            worker_service.run_delivery_worker(rx, worker_shutdown).await;
        });
    }

    async fn run_delivery_worker(
        self,
        mut queue: mpsc::Receiver<PushPayload>,
        mut shutdown: tokio::sync::watch::Receiver<bool>,
    ) {
        loop {
            if *shutdown.borrow() {
                return;
            }
            tokio::select! {
                _ = shutdown.changed() => return,
                item = queue.recv() => match item {
                    Some(payload) => {
                        tokio::select! {
                            _ = shutdown.changed() => return,
                            _ = self.dispatch(payload) => {}
                        }
                    }
                    None => return,
                }
            }
        }
    }

    /// Encrypts and delivers `payload` concurrently across registered subscriptions, cleaning up
    /// only expired `(endpoint, generation)` pairs that return `404` or `410 Gone`.
    async fn dispatch(&self, payload: PushPayload) {
        let subs = self.read().subscriptions.clone();
        if subs.is_empty() {
            return;
        }
        let body = match serde_json::to_vec(&payload) {
            Ok(b) => Arc::new(b),
            Err(err) => {
                eprintln!("trm-web: failed to serialize push payload: {err}");
                return;
            }
        };

        let mut join_set = JoinSet::new();
        for sub in subs {
            let svc = self.clone();
            let body = body.clone();
            join_set.spawn(async move {
                let outcome = svc.send_one(&sub, &body).await;
                (sub.endpoint, sub.generation, outcome)
            });
        }

        let mut expired: Vec<(String, u64)> = Vec::new();
        while let Some(joined) = join_set.join_next().await {
            let Ok((endpoint, generation, outcome)) = joined else {
                continue;
            };
            match outcome {
                DeliveryOutcome::Delivered => {}
                DeliveryOutcome::Expired => expired.push((endpoint, generation)),
                DeliveryOutcome::Failed(msg) => {
                    eprintln!("trm-web: push delivery failed: {msg}");
                }
            }
        }

        if !expired.is_empty() {
            self.remove_expired(&expired);
        }
    }

    fn remove_expired(&self, expired: &[(String, u64)]) {
        let mut guard = self.write();
        let before = guard.subscriptions.len();
        let mut next = guard.subscriptions.clone();
        next.retain(|s| {
            !expired
                .iter()
                .any(|(ep, generation)| s.endpoint == *ep && s.generation == *generation)
        });
        if next.len() == before {
            return;
        }
        if let Err(err) = self.persist_subscriptions(&next) {
            eprintln!("trm-web: failed to persist expired push cleanup: {err}");
        } else {
            guard.subscriptions = next;
        }
    }

    async fn send_one(&self, sub: &StoredSubscription, body: &[u8]) -> DeliveryOutcome {
        let (Some(vapid), Some(client)) = (&self.vapid, &self.client) else {
            return DeliveryOutcome::Failed("push service disabled".to_owned());
        };
        let Ok(uri) = sub.endpoint.parse::<Uri>() else {
            return DeliveryOutcome::Expired;
        };
        let Ok((ua_public, ua_auth)) = decode_keys(&sub.p256dh, &sub.auth) else {
            return DeliveryOutcome::Expired;
        };
        let built = match WebPushBuilder::new(uri, ua_public, ua_auth)
            .with_valid_duration(Duration::from_secs(60 * 60))
            .with_vapid(vapid, self.contact.as_str())
            .build(body.to_vec())
        {
            Ok(req) => req,
            Err(err) => return DeliveryOutcome::Failed(err.to_string()),
        };

        let (parts, payload) = built.into_parts();
        let mut req = client.post(parts.uri.to_string()).body(payload);
        for (name, value) in &parts.headers {
            if let Ok(val) = value.to_str() {
                req = req.header(name.as_str(), val);
            }
        }
        match req.send().await {
            Ok(res) if res.status().is_success() => DeliveryOutcome::Delivered,
            Ok(res)
                if res.status() == StatusCode::GONE || res.status() == StatusCode::NOT_FOUND =>
            {
                DeliveryOutcome::Expired
            }
            Ok(res) => DeliveryOutcome::Failed(format!("push service returned {}", res.status())),
            // Never log the subscription capability URL from reqwest::Error.
            Err(err) => DeliveryOutcome::Failed(err.without_url().to_string()),
        }
    }

    fn persist_subscriptions(&self, subs: &[StoredSubscription]) -> Result<(), PushError> {
        let Some(path) = &self.subs_path else {
            return Ok(());
        };
        let json = serde_json::to_vec_pretty(subs)?;
        write_private_atomic(path, &json)?;
        Ok(())
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, PushInner> {
        self.inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, PushInner> {
        self.inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

async fn run_observer(hub: DaemonHub, queue: mpsc::Sender<PushPayload>) {
    let mut rx = hub.subscribe();
    let mut shutdown = hub.subscribe_shutdown();
    let initial = hub.snapshot();
    let mut last_daemon_id = initial.daemon_id.clone();
    let mut notified_approvals = waiting_approval_sessions(&initial);

    loop {
        if *shutdown.borrow() {
            return;
        }
        tokio::select! {
            _ = shutdown.changed() => return,
            recv = rx.recv() => match recv {
                Ok(SseEvent::DoneAlert(alert)) => {
                    notified_approvals.remove(&alert.session);
                    let payload = PushPayload {
                        kind: PushEventKind::Done,
                        daemon_id: last_daemon_id.clone(),
                        session: alert.session,
                        project: alert.project,
                        tab: alert.tab,
                        pane: alert.pane,
                        agent: alert.agent,
                    };
                    let _ = queue.try_send(payload);
                }
                Ok(SseEvent::AgentStatus { session, agent, status }) => {
                    if status == "waiting-approval" {
                        if notified_approvals.insert(session) {
                            let (daemon_id, project, tab, pane) = locate_pane_names(&hub, session);
                            let payload = PushPayload {
                                kind: PushEventKind::WaitingApproval,
                                daemon_id,
                                session,
                                project,
                                tab,
                                pane,
                                agent,
                            };
                            let _ = queue.try_send(payload);
                        }
                    } else {
                        notified_approvals.remove(&session);
                    }
                }
                Ok(SseEvent::Snapshot(snap)) => {
                    last_daemon_id = snap.daemon_id.clone();
                    notified_approvals = waiting_approval_sessions(&snap);
                }
                Ok(SseEvent::DaemonStatus { connected: false, .. }) => {
                    notified_approvals.clear();
                }
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    let snap = hub.snapshot();
                    last_daemon_id = snap.daemon_id.clone();
                    notified_approvals = waiting_approval_sessions(&snap);
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
            }
        }
    }
}

fn waiting_approval_sessions(snap: &crate::api::WorkspaceSnapshot) -> HashSet<u64> {
    snap.panes
        .iter()
        .filter(|p| p.running && p.agent_status.as_deref() == Some("waiting-approval"))
        .map(|p| p.id)
        .collect()
}

enum DeliveryOutcome {
    Delivered,
    Expired,
    Failed(String),
}

fn locate_pane_names(hub: &DaemonHub, session: u64) -> (String, String, String, String) {
    let snap = hub.snapshot();
    let Some(pane) = snap.panes.iter().find(|p| p.id == session) else {
        return (
            snap.daemon_id,
            String::new(),
            String::new(),
            format!("pane-{session}"),
        );
    };
    let tab = snap.tabs.iter().find(|t| t.id == pane.tab);
    let project = tab
        .and_then(|t| snap.projects.iter().find(|p| p.id == t.project))
        .map(|p| p.name.clone())
        .unwrap_or_default();
    let tab_title = tab.map(|t| t.title.clone()).unwrap_or_default();
    (snap.daemon_id, project, tab_title, pane.name.clone())
}

/// DNS resolver that rejects any resolved private, loopback, link-local, CGNAT, or multicast IP
/// at connect time (preventing DNS rebinding SSRF into local/tailnet services).
struct SafeDnsResolver {
    allow_local_http: bool,
}

impl Resolve for SafeDnsResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_owned();
        let allow_local = self.allow_local_http;
        Box::pin(async move {
            let addrs = tokio::net::lookup_host((host.as_str(), 0)).await?;
            let mut safe: Vec<SocketAddr> = Vec::new();
            for addr in addrs {
                if is_forbidden_ip(addr.ip(), allow_local) {
                    return Err(Box::new(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "push endpoint resolved to a forbidden non-public IP address",
                    ))
                        as Box<dyn std::error::Error + Send + Sync>);
                }
                safe.push(addr);
            }
            if safe.is_empty() {
                return Err(Box::new(io::Error::new(
                    io::ErrorKind::NotFound,
                    "push endpoint DNS lookup returned no addresses",
                )) as Box<dyn std::error::Error + Send + Sync>);
            }
            Ok(Box::new(safe.into_iter()) as Addrs)
        })
    }
}

fn build_http_client(allow_local_http: bool) -> Result<reqwest::Client, PushError> {
    Ok(reqwest::Client::builder()
        .timeout(PUSH_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .dns_resolver(Arc::new(SafeDnsResolver { allow_local_http }))
        .build()?)
}

fn vapid_contact(owner_login: &str) -> String {
    let trimmed = owner_login.trim();
    if trimmed.contains('@') && !trimmed.contains(char::is_whitespace) {
        format!("mailto:{trimmed}")
    } else {
        "mailto:owner@trm.local".to_owned()
    }
}

fn encode_vapid_public(kp: &ES256KeyPair) -> String {
    let bytes = kp.public_key().public_key().to_bytes_uncompressed();
    Base64UrlUnpadded::encode_string(&bytes)
}

fn decode_b64_strict(raw: &str, max_len: usize) -> Option<Vec<u8>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > max_len {
        return None;
    }
    let eq_count = trimmed.bytes().rev().take_while(|&b| b == b'=').count();
    if eq_count > 2 {
        return None;
    }
    let unpadded = &trimmed[..trimmed.len() - eq_count];
    if unpadded.contains('=') {
        return None;
    }
    let normalized = unpadded.replace('+', "-").replace('/', "_");
    Base64UrlUnpadded::decode_vec(&normalized).ok()
}

fn decode_keys(p256dh: &str, auth: &str) -> Result<(PublicKey, Auth), PushError> {
    let p256_bytes = decode_b64_strict(p256dh, MAX_P256DH_LEN)
        .ok_or(PushError::InvalidKey("p256dh is not valid base64"))?;
    let ua_public = PublicKey::from_sec1_bytes(&p256_bytes)
        .map_err(|_| PushError::InvalidKey("p256dh is not a valid P-256 public key"))?;
    let auth_bytes = decode_b64_strict(auth, MAX_AUTH_LEN)
        .ok_or(PushError::InvalidKey("auth is not valid base64"))?;
    let ua_auth = Auth::try_from(auth_bytes.as_slice())
        .map_err(|_| PushError::InvalidKey("auth secret must be 16 bytes"))?;
    Ok((ua_public, ua_auth))
}

fn validate_subscription(
    endpoint: String,
    p256dh: String,
    auth: String,
    allow_local_http: bool,
) -> Result<StoredSubscription, PushError> {
    let endpoint = endpoint.trim().to_owned();
    if endpoint.is_empty() || endpoint.len() > MAX_ENDPOINT_LEN {
        return Err(PushError::InvalidEndpoint(
            "endpoint must be 1 to 2048 bytes",
        ));
    }
    let uri: Uri = endpoint
        .parse()
        .map_err(|_| PushError::InvalidEndpoint("endpoint is not a valid URI"))?;
    let scheme = uri
        .scheme_str()
        .ok_or(PushError::InvalidEndpoint("endpoint missing scheme"))?;
    let host = uri
        .host()
        .ok_or(PushError::InvalidEndpoint("endpoint missing host"))?;
    let canonical_host = host
        .trim_matches(|c| c == '[' || c == ']')
        .trim_end_matches('.')
        .to_ascii_lowercase();

    if scheme == "https" {
        if is_local_or_private_host(&canonical_host) {
            return Err(PushError::InvalidEndpoint(
                "endpoint host cannot be local or private",
            ));
        }
    } else if allow_local_http
        && scheme == "http"
        && matches!(canonical_host.as_str(), "127.0.0.1" | "localhost")
    {
        // Allowed exclusively for local E2E mock push servers under test-support.
    } else {
        return Err(PushError::InvalidEndpoint("endpoint must use https"));
    }

    let (ua_public, ua_auth) = decode_keys(&p256dh, &auth)?;
    Ok(StoredSubscription {
        endpoint,
        p256dh: Base64UrlUnpadded::encode_string(&ua_public.to_sec1_bytes()),
        auth: Base64UrlUnpadded::encode_string(&ua_auth),
        generation: 0,
    })
}

fn is_forbidden_ipv4(v4: Ipv4Addr, allow_local: bool) -> bool {
    if allow_local && v4.is_loopback() {
        return false;
    }
    let octets = v4.octets();
    let is_cgnat = octets[0] == 100 && (octets[1] & 0b1100_0000) == 64; // 100.64.0.0/10 (Tailscale)
    let is_this_network = octets[0] == 0; // 0.0.0.0/8
    let is_reserved = octets[0] >= 240; // 240.0.0.0/4
    let is_benchmark = octets[0] == 198 && (octets[1] == 18 || octets[1] == 19); // 198.18.0.0/15
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || v4.is_multicast()
        || v4.is_documentation()
        || is_cgnat
        || is_this_network
        || is_reserved
        || is_benchmark
}

fn is_forbidden_ipv6(v6: Ipv6Addr, allow_local: bool) -> bool {
    if let Some(v4) = v6.to_ipv4_mapped() {
        return is_forbidden_ipv4(v4, allow_local);
    }
    if allow_local && v6.is_loopback() {
        return false;
    }
    v6.is_loopback()
        || v6.is_unspecified()
        || v6.is_unique_local()
        || v6.is_unicast_link_local()
        || v6.is_multicast()
}

fn is_forbidden_ip(ip: IpAddr, allow_local: bool) -> bool {
    match ip {
        IpAddr::V4(v4) => is_forbidden_ipv4(v4, allow_local),
        IpAddr::V6(v6) => is_forbidden_ipv6(v6, allow_local),
    }
}

fn is_local_or_private_host(canonical_host: &str) -> bool {
    if canonical_host.is_empty()
        || canonical_host == "localhost"
        || canonical_host.ends_with(".localhost")
        || canonical_host.ends_with(".local")
        || canonical_host.ends_with(".internal")
        || canonical_host.ends_with(".ts.net")
    {
        return true;
    }
    if let Ok(ip) = canonical_host.parse::<IpAddr>() {
        return is_forbidden_ip(ip, false);
    }
    // Reject non-canonical integer/octal/hex IPv4 literals (e.g., 127.1, 0x7f000001, 2130706433).
    canonical_host.split('.').all(|part| {
        !part.is_empty()
            && (part.bytes().all(|b| b.is_ascii_digit())
                || part
                    .strip_prefix("0x")
                    .is_some_and(|hex| !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit())))
    })
}

fn load_or_create_vapid(path: &Path) -> Result<ES256KeyPair, PushError> {
    if let Some(raw) = read_private_file(path)? {
        let stored: StoredVapidKey = serde_json::from_str(&raw)?;
        let bytes = decode_b64_strict(&stored.private_key, 128)
            .ok_or(PushError::InvalidKey("stored VAPID key is corrupted"))?;
        let kp = ES256KeyPair::from_bytes(&bytes)
            .map_err(|_| PushError::InvalidKey("stored VAPID key is invalid"))?;
        return Ok(kp);
    }
    let kp = ES256KeyPair::generate();
    let stored = StoredVapidKey {
        private_key: Base64UrlUnpadded::encode_string(&kp.to_bytes()),
    };
    let json = serde_json::to_vec_pretty(&stored)?;
    write_private_atomic(path, &json)?;
    Ok(kp)
}

fn backup_corrupt(path: &Path) {
    let ts = Timestamp::now().as_second();
    let backup = path.with_file_name(format!("push-subscriptions.broken-{ts}.json"));
    if let Err(err) = fs::rename(path, &backup) {
        eprintln!(
            "trm-web: could not back up corrupt push subscriptions {}: {err}",
            path.display()
        );
    } else {
        eprintln!(
            "trm-web: set aside corrupt push subscriptions to {}",
            backup.display()
        );
    }
}

fn load_subscriptions(
    path: &Path,
    allow_local_http: bool,
) -> Result<(Vec<StoredSubscription>, u64), PushError> {
    let Some(raw) = read_private_file(path)? else {
        return Ok((Vec::new(), 1));
    };
    let entries = match serde_json::from_str::<Vec<StoredSubscription>>(&raw) {
        Ok(list) => list,
        Err(err) => {
            eprintln!("trm-web: invalid JSON in {}: {err}", path.display());
            backup_corrupt(path);
            return Ok((Vec::new(), 1));
        }
    };
    let mut out = Vec::new();
    let mut next_gen = 1u64;
    for entry in entries {
        if out.len() >= MAX_SUBSCRIPTIONS {
            break;
        }
        if let Ok(mut valid) =
            validate_subscription(entry.endpoint, entry.p256dh, entry.auth, allow_local_http)
            && !out
                .iter()
                .any(|s: &StoredSubscription| s.endpoint == valid.endpoint)
        {
            valid.generation = next_gen;
            next_gen = next_gen.saturating_add(1);
            out.push(valid);
        }
    }
    Ok((out, next_gen))
}

fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    match rustix::fs::open(
        dir,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => {
            let file = File::from(fd);
            let meta = file.metadata()?;
            let my_uid = rustix::process::geteuid().as_raw();
            if meta.uid() != my_uid {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "push state dir is not owned by the current user",
                ));
            }
            if meta.permissions().mode() & 0o077 != 0 {
                rustix::fs::fchmod(&file, Mode::from_raw_mode(0o700))
                    .map_err(io::Error::from)?;
            }
            Ok(())
        }
        Err(err) if io::Error::from(err).kind() == io::ErrorKind::NotFound => {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)
        }
        Err(err) => Err(io::Error::from(err)),
    }
}

fn read_private_file(path: &Path) -> io::Result<Option<String>> {
    let fd = match rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(err) if io::Error::from(err).kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(io::Error::from(err)),
    };
    let file = File::from(fd);
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("push state path is not a regular file"));
    }
    let my_uid = rustix::process::geteuid().as_raw();
    if meta.uid() != my_uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "push state file is not owned by current user",
        ));
    }
    if meta.permissions().mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "push state file must have 0600 permissions",
        ));
    }
    if meta.len() > MAX_STATE_FILE_BYTES {
        return Err(io::Error::other("push state file exceeds size limit"));
    }
    let mut buf = Vec::new();
    file.take(MAX_STATE_FILE_BYTES + 1).read_to_end(&mut buf)?;
    if (buf.len() as u64) > MAX_STATE_FILE_BYTES {
        return Err(io::Error::other("push state file exceeds size limit"));
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "push state file is not UTF-8"))
}

fn write_private_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        ensure_private_dir(parent)?;
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let stem = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("push.json");
    let tmp = path.with_file_name(format!(".{stem}.{}.{seq}.tmp", std::process::id()));
    let write_res = (|| -> io::Result<()> {
        let mut f = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .custom_flags(OFlags::NOFOLLOW.bits() as i32)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use web_push_native::p256::SecretKey;

    fn dummy_client_keys(seed: u8) -> Result<(String, String), Box<dyn std::error::Error>> {
        let sk = SecretKey::from_slice(&[seed; 32])?;
        let pk_bytes = sk.public_key().to_sec1_bytes();
        let p256dh = Base64UrlUnpadded::encode_string(&pk_bytes);
        let auth = Base64UrlUnpadded::encode_string(&[seed.wrapping_add(1); 16]);
        Ok((p256dh, auth))
    }

    #[test]
    fn vapid_keys_and_subscriptions_persist_with_0600_and_block_ssrf_and_padding()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700))?;

        let svc = PushService::load_dir(dir.path(), "owner@example.com")?;
        let key1 = svc.config().vapid_public_key;
        assert!(!key1.is_empty());

        let vapid_mode = fs::metadata(dir.path().join(VAPID_FILE))?.permissions().mode() & 0o777;
        assert_eq!(vapid_mode, 0o600);

        let svc2 = PushService::load_dir(dir.path(), "owner@example.com")?;
        assert_eq!(svc2.config().vapid_public_key, key1);

        let (p256dh, auth) = dummy_client_keys(7)?;
        // Reject HTTP, loopback, trailing-dot localhost, IPv4-mapped IPv6, CGNAT, link-local,
        // non-canonical IPv4 literals, and tailnet hosts.
        for bad in [
            "http://push.example.com/sub",
            "https://127.0.0.1/sub",
            "https://localhost./sub",
            "https://[::ffff:127.0.0.1]/sub",
            "https://[::ffff:169.254.169.254]/sub",
            "https://100.64.0.1/sub",
            "https://169.254.169.254/latest",
            "https://[fe80::1]/sub",
            "https://127.1/sub",
            "https://0x7f000001/sub",
            "https://myhost.tail.ts.net/sub",
        ] {
            assert!(
                svc.subscribe(bad.to_owned(), p256dh.clone(), auth.clone())
                    .is_err(),
                "expected {bad} to be rejected"
            );
        }

        // Reject excessive `=` padding in keys.
        let bloated = format!("{p256dh}{}", "=".repeat(50));
        assert!(
            svc.subscribe(
                "https://fcm.googleapis.com/fcm/send/pad".to_owned(),
                bloated,
                auth.clone()
            )
            .is_err()
        );

        // Valid HTTPS subscription persists with 0600 and survives reload.
        let ep = "https://fcm.googleapis.com/fcm/send/abc".to_owned();
        svc.subscribe(ep.clone(), p256dh, auth)?;
        let subs_mode = fs::metadata(dir.path().join(SUBSCRIPTIONS_FILE))?
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(subs_mode, 0o600);
        assert_eq!(svc.subscription_count(), 1);

        // Stale generation cleanup must NOT remove a newer re-subscription of the same endpoint.
        let stale_gen = svc.read().subscriptions[0].generation;
        let (p256dh2, auth2) = dummy_client_keys(9)?;
        svc.subscribe(ep.clone(), p256dh2, auth2)?;
        svc.remove_expired(&[(ep.clone(), stale_gen)]);
        assert_eq!(svc.subscription_count(), 1);

        let svc3 = PushService::load_dir(dir.path(), "owner@example.com")?;
        assert_eq!(svc3.subscription_count(), 1);
        assert!(svc3.unsubscribe(&ep)?);
        assert_eq!(svc3.subscription_count(), 0);
        Ok(())
    }
}
