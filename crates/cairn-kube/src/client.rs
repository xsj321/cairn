//! A real Kubernetes API client.
//!
//! Reads the same kubeconfig `kubectl` reads, speaks HTTPS with the certificate
//! authority and the client certificate it finds there, and lists or watches
//! collections as JSON. A watch uses its own short read timeout: an idle stream
//! closes and reconnects instead of pinning a worker until the caller shuts down.

use std::io::{BufRead, BufReader, Read as _};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use parking_lot::Mutex;
use rustls::RootCertStore;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use serde_json::Value;

use crate::exec::{self, ExecCredential};
use crate::kubeconfig::{CredentialKind, ExecSpec, KubeContext};

/// Lists can legitimately exceed ureq's 10 MiB `into_string` cap: a large
/// cluster's Pod collection is routinely tens of megabytes. Keeping a bound
/// (rather than reading without one) means a broken endpoint cannot exhaust
/// memory silently, and the error names the limit and the path.
const MAX_TEXT_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone)]
pub enum ClientError {
    Config(String),
    Transport(String),
    Api(String),
    /// A watch was started from a resource version the server no longer keeps.
    /// The caller must relist before watching again.
    Gone(String),
    /// An exec credential plugin did not answer within its deadline and was
    /// stopped. Kept apart from `Config` because a cold-start timeout is the
    /// one credential failure that a fresh attempt can plausibly cure.
    ExecTimeout(String),
    /// The connection was closed while an exec plugin was running, so the
    /// plugin was stopped. Not a failure of the plugin or the context.
    Cancelled(String),
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClientError::Config(what) => write!(f, "configuration: {what}"),
            ClientError::Transport(what) => write!(f, "transport: {what}"),
            ClientError::Api(what) => write!(f, "api: {what}"),
            ClientError::Gone(what) => write!(f, "api: gone: {what}"),
            ClientError::ExecTimeout(what) => write!(f, "api: {what}"),
            ClientError::Cancelled(what) => write!(f, "api: {what}"),
        }
    }
}

impl ClientError {
    /// Whether the credential plugin was stopped at its deadline. Callers may
    /// retry these; other errors are terminal for the attempt.
    pub fn is_exec_timeout(&self) -> bool {
        matches!(self, ClientError::ExecTimeout(_))
    }

    /// Whether the attempt ended because the connection was closed.
    pub fn is_cancelled(&self) -> bool {
        matches!(self, ClientError::Cancelled(_))
    }
}

impl std::error::Error for ClientError {}

/// One event from a Kubernetes watch stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WatchEventKind {
    Added,
    Modified,
    Deleted,
    Bookmark,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchEvent {
    pub kind: WatchEventKind,
    pub object: Value,
    pub resource_version: Option<String>,
}

/// Parse one newline-delimited watch frame. A blank frame is not an event; a
/// malformed frame is an error because silently dropping it would leave the
/// local snapshot permanently wrong.
pub fn parse_watch_frame(line: &str) -> Result<Option<WatchEvent>, ClientError> {
    if line.trim().is_empty() {
        return Ok(None);
    }
    let value: Value = serde_json::from_str(line)
        .map_err(|error| ClientError::Api(format!("invalid watch frame: {error}")))?;
    let kind = match value.get("type").and_then(|kind| kind.as_str()) {
        Some("ADDED") => WatchEventKind::Added,
        Some("MODIFIED") => WatchEventKind::Modified,
        Some("DELETED") => WatchEventKind::Deleted,
        Some("BOOKMARK") => WatchEventKind::Bookmark,
        Some("ERROR") => WatchEventKind::Error,
        Some(other) => {
            return Err(ClientError::Api(format!("unknown watch type `{other}`")));
        }
        None => return Err(ClientError::Api("watch frame has no type".into())),
    };
    let object = value.get("object").cloned().unwrap_or(Value::Null);
    let resource_version = object
        .get("metadata")
        .and_then(|metadata| metadata.get("resourceVersion"))
        .and_then(|version| version.as_str())
        .map(str::to_string);
    if kind == WatchEventKind::Error {
        let message = object
            .get("message")
            .and_then(|message| message.as_str())
            .unwrap_or("the API server sent a watch error");
        return Err(ClientError::Api(format!(
            "watch error: {message} ({})",
            object.get("reason").and_then(|r| r.as_str()).unwrap_or("unknown")
        )));
    }
    Ok(Some(WatchEvent {
        kind,
        object,
        resource_version,
    }))
}

/// The credential a request carries, and where it came from.
///
/// The distinction is not bookkeeping: when the API server answers 401, the
/// only useful sentence is one that names what was sent. `exec` is the one
/// mechanism whose token can be refreshed mid-session, so it is also the only
/// one with a retry path.
struct Auth {
    kind: CredentialKind,
    token: Mutex<Option<String>>,
    basic: Option<String>,
    exec: Option<ExecSpec>,
    expires: Mutex<Option<SystemTime>>,
    /// Why the last refresh attempt failed, if it did. Kept so a 401 after a
    /// failed plugin run can say what the plugin said.
    last_error: Mutex<Option<String>>,
}

impl Auth {
    fn new(context: &KubeContext, material: &Material) -> Auth {
        Auth {
            kind: context.credential_kind(),
            token: Mutex::new(material.token.clone()),
            basic: material.basic.clone(),
            exec: material.exec.clone(),
            expires: Mutex::new(material.expires),
            last_error: Mutex::new(None),
        }
    }

    fn refreshable(&self) -> bool {
        self.exec.is_some()
    }

    /// Re-run the plugin and adopt what it returned. Only tokens are refreshed:
    /// a certificate baked into the TLS configuration would need a new agent,
    /// so a rotated certificate is reported as "reconnect" rather than silently
    /// keeping the old one.
    fn refresh(&self) -> Result<(), ClientError> {
        let Some(spec) = &self.exec else {
            return Ok(());
        };
        match exec::run(spec) {
            Ok(credential) => {
                if let Some(token) = credential.token {
                    *self.token.lock() = Some(token);
                }
                *self.expires.lock() = credential.expires;
                *self.last_error.lock() = None;
                Ok(())
            }
            Err(error) => {
                let message = error.to_string();
                *self.last_error.lock() = Some(message.clone());
                Err(classify_exec_error(message, error.timed_out(), error.cancelled()))
            }
        }
    }

    /// Cheap check before spending a request: an expired certificate-based
    /// credential cannot be fixed by refreshing, so only tokens are refreshed
    /// here.
    fn token(&self) -> Option<String> {
        let expired = self
            .expires
            .lock()
            .is_some_and(|at| credential_expired(at, SystemTime::now()));
        if expired && self.exec.is_some() && self.token.lock().is_some() {
            // Best effort: if the plugin fails, the request goes out with the
            // stale token and the 401 path reports the plugin's own message.
            let _ = self.refresh();
        }
        self.token.lock().clone()
    }

    fn header(&self) -> Option<String> {
        if let Some(token) = self.token() {
            return Some(format!("Bearer {token}"));
        }
        self.basic.as_ref().map(|basic| format!("Basic {basic}"))
    }

    fn describe(&self) -> String {
        match &self.kind {
            CredentialKind::AuthProvider(name) => {
                format!("auth-provider `{name}` (stored token, not refreshed)")
            }
            other => other.label(),
        }
    }

    /// One sentence that turns "401 Unauthorized" into a next step.
    fn hint(&self) -> &'static str {
        match &self.kind {
            CredentialKind::Exec(_) => {
                "the plugin ran and its credential was rejected; run `kubectl get nodes` to see \
                 the plugin's own error"
            }
            CredentialKind::AuthProvider(_) => {
                "the stored token has probably expired; `kubectl get nodes` refreshes it in the \
                 kubeconfig, then reconnect"
            }
            CredentialKind::BearerToken => {
                "the kubeconfig token may have expired; refresh it and reconnect"
            }
            CredentialKind::ClientCertificate => {
                "the client certificate may be expired or not trusted by this cluster"
            }
            CredentialKind::Basic(_) => "the username or password was rejected",
            CredentialKind::None => {
                "no credential was sent: the kubeconfig user entry declares none that Cairn can \
                 use (token, client certificate, exec plugin, auth-provider or basic auth)"
            }
        }
    }
}

fn credential_expired(at: SystemTime, now: SystemTime) -> bool {
    now + Duration::from_secs(30) >= at
}

/// Everything the connection needs before the first request.
struct Material {
    token: Option<String>,
    basic: Option<String>,
    identity: Option<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>)>,
    exec: Option<ExecSpec>,
    expires: Option<SystemTime>,
}

/// A connection to one API server.
pub struct KubeClient {
    base: String,
    auth: Arc<Auth>,
    agent: ureq::Agent,
    /// Watch connections have a shorter read timeout than ordinary requests:
    /// an idle stream must end so the worker can reconnect and observe `stop`.
    watch_agent: ureq::Agent,
    /// The same TLS configuration the agent uses, kept for transports that
    /// cannot go through `ureq` — the WebSocket exec channel needs a raw stream
    /// with the client certificate and the cluster CA already applied.
    tls: Option<Arc<rustls::ClientConfig>>,
}

impl Clone for KubeClient {
    /// Cheap: the agent, the credential state and the TLS configuration are
    /// already shared. The terminal pane keeps one for its connection attempt
    /// after the cluster handle itself is no longer borrowed.
    fn clone(&self) -> Self {
        KubeClient {
            base: self.base.clone(),
            auth: self.auth.clone(),
            agent: self.agent.clone(),
            watch_agent: self.watch_agent.clone(),
            tls: self.tls.clone(),
        }
    }
}

impl KubeClient {
    pub fn from_context(context: &KubeContext) -> Result<KubeClient, ClientError> {
        Self::from_context_with_cancel(context, None)
    }

    /// Build a client for `context`, passing `cancel` to the exec credential
    /// plugin so closing the connection stops a running CLI instead of leaving
    /// it to finish on its own.
    pub fn from_context_with_cancel(
        context: &KubeContext,
        cancel: Option<&AtomicBool>,
    ) -> Result<KubeClient, ClientError> {
        if context.server.trim().is_empty() {
            return Err(ClientError::Config(format!(
                "context `{}` has no server",
                context.name
            )));
        }
        if context.insecure && context.server.starts_with("https://") {
            return Err(ClientError::Config(
                "insecure-skip-tls-verify is not supported; add a certificate-authority to the context"
                    .into(),
            ));
        }
        if let Some(problem) = context.credential_problem() {
            return Err(ClientError::Config(format!(
                "context `{}`: {problem}",
                context.name
            )));
        }

        let mut material = resolve_credentials(context, cancel)?;
        // The identity goes into the TLS configuration; the rest stays in `Auth`
        // so a rotated token can be adopted without rebuilding the agent.
        let identity = material.identity.take();

        let mut builder = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(8))
            .timeout_read(Duration::from_secs(30))
            .timeout_write(Duration::from_secs(30))
            .user_agent("cairn/0.1 (+gpui)");

        let tls = if context.server.starts_with("https://") {
            let tls = tls_config(context, identity)?;
            builder = builder.tls_config(tls.clone());
            Some(tls)
        } else {
            None
        };

        let mut watch_builder = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(8))
            .timeout_read(Duration::from_secs(12))
            .timeout_write(Duration::from_secs(30))
            .user_agent("cairn/0.1 (+gpui-watch)");
        if let Some(tls) = &tls {
            watch_builder = watch_builder.tls_config(tls.clone());
        }

        Ok(KubeClient {
            base: context.server.trim_end_matches('/').to_string(),
            auth: Arc::new(Auth::new(context, &material)),
            agent: builder.build(),
            watch_agent: watch_builder.build(),
            tls,
        })
    }

    /// The credential as an HTTP header value, for the exec WebSocket.
    pub(crate) fn authorization(&self) -> Option<String> {
        self.auth.header()
    }

    /// The API server root, without a trailing slash.
    pub(crate) fn base(&self) -> &str {
        &self.base
    }

    /// The TLS configuration, if the server is HTTPS.
    pub(crate) fn tls(&self) -> Option<Arc<rustls::ClientConfig>> {
        self.tls.clone()
    }

    /// Which mechanism this connection authenticates with. Shown in the
    /// Extensions/connection diagnostics and in 401 messages.
    pub fn credentials(&self) -> String {
        self.auth.describe()
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base, path)
    }

    fn authorize(&self, request: ureq::Request) -> ureq::Request {
        match self.auth.header() {
            Some(value) => request.set("Authorization", &value),
            None => request,
        }
    }

    /// Send a request; a 401 from a credential plugin whose token has rotated is
    /// retried once with a fresh token. Everything else is returned untouched.
    fn call(
        &self,
        attempt: impl Fn() -> Result<ureq::Response, ureq::Error>,
    ) -> Result<ureq::Response, ureq::Error> {
        match attempt() {
            Err(ureq::Error::Status(401, _)) if self.auth.refreshable() => {
                let _ = self.auth.refresh();
                attempt()
            }
            other => other,
        }
    }

    /// The error for a request the server refused, with the credential that was
    /// used and what to do about it when the answer was 401.
    fn api_error(&self, code: u16, path: &str, body: String) -> ClientError {
        let mut message = format!("HTTP {code} on {path}: {body}");
        if code == 401 {
            message.push_str(&format!(" · credentials: {}", self.auth.describe()));
            message.push_str(" · ");
            message.push_str(self.auth.hint());
            if let Some(error) = self.auth.last_error.lock().as_ref() {
                message.push_str(&format!(" · the plugin said: {error}"));
            }
        }
        ClientError::Api(message)
    }

    /// GET a document and parse it as JSON.
    ///
    /// `into_json` streams the body into serde instead of materialising a
    /// String first, so neither ureq's 10 MiB text cap nor a second copy of the
    /// body sits between the socket and the parser.
    pub fn get(&self, path: &str) -> Result<Value, ClientError> {
        let url = self.url(path);
        match self.call(|| {
            self.authorize(self.agent.get(&url).set("Accept", "application/json"))
                .call()
        }) {
            Ok(response) => serde_json::from_reader(response.into_reader())
                .map_err(|e| ClientError::Transport(format!("{path}: {e}"))),
            Err(ureq::Error::Status(code, response)) => {
                Err(self.api_error(code, path, snippet(response)))
            }
            Err(error) => Err(ClientError::Transport(format!("{path}: {error}"))),
        }
    }

    pub fn get_text(&self, path: &str) -> Result<String, ClientError> {
        let url = self.url(path);
        match self.call(|| {
            self.authorize(self.agent.get(&url).set("Accept", "application/json"))
                .call()
        }) {
            Ok(response) => {
                let mut bytes = Vec::new();
                response
                    .into_reader()
                    .take((MAX_TEXT_BYTES + 1) as u64)
                    .read_to_end(&mut bytes)
                    .map_err(|e| ClientError::Transport(format!("{path}: {e}")))?;
                if bytes.len() > MAX_TEXT_BYTES {
                    return Err(ClientError::Transport(format!(
                        "{path}: response is larger than {} MiB; narrow the namespace or kind",
                        MAX_TEXT_BYTES / (1024 * 1024)
                    )));
                }
                Ok(decode_text(bytes))
            }
            Err(ureq::Error::Status(code, response)) => {
                Err(self.api_error(code, path, snippet(response)))
            }
            Err(error) => Err(ClientError::Transport(format!("{path}: {error}"))),
        }
    }

    /// Read the tail of one container's log. `follow=false` deliberately: the
    /// UI polls once a second, which keeps a stuck or silent follow stream from
    /// pinning a worker and gives the pane a bounded, cancellable request.
    pub fn pod_logs(
        &self,
        namespace: &str,
        pod: &str,
        container: Option<&str>,
        previous: bool,
        tail_lines: usize,
    ) -> Result<String, ClientError> {
        let mut path = format!(
            "/api/v1/namespaces/{}/pods/{}/log?timestamps=true&tailLines={}",
            encode_segment(namespace),
            encode_segment(pod),
            tail_lines.clamp(1, 5000)
        );
        if let Some(container) = container.filter(|name| !name.is_empty()) {
            path.push_str("&container=");
            path.push_str(&encode_segment(container));
        }
        if previous {
            path.push_str("&previous=true");
        }
        self.get_text(&path)
    }

    /// The server's version, as `/version` reports it.
    pub fn version(&self) -> Option<String> {
        self.get("/version")
            .ok()
            .and_then(|v| v.get("gitVersion")?.as_str().map(|s| s.to_string()))
    }

    /// DELETE an object by path.
    pub fn delete(&self, path: &str) -> Result<(), ClientError> {
        let url = self.url(path);
        match self.call(|| self.authorize(self.agent.delete(&url)).call()) {
            Ok(_) => Ok(()),
            Err(ureq::Error::Status(code, response)) => {
                Err(self.api_error(code, &format!("DELETE {path}"), snippet(response)))
            }
            Err(error) => Err(ClientError::Transport(format!("DELETE {path}: {error}"))),
        }
    }

    /// Merge-patch an object. This is what `kubectl scale` and `kubectl annotate`
    /// do under the hood, and what the UI's actions use.
    pub fn merge_patch(&self, path: &str, patch: &Value) -> Result<Value, ClientError> {
        let body = serde_json::to_string(patch)
            .map_err(|e| ClientError::Api(format!("cannot encode patch: {e}")))?;
        let url = self.url(path);
        match self.call(|| {
            self.authorize(
                self.agent
                    .patch(&url)
                    .set("Content-Type", "application/merge-patch+json")
                    .set("Accept", "application/json"),
            )
            .send_string(&body)
        }) {
            Ok(response) => {
                let text = response.into_string().unwrap_or_default();
                serde_json::from_str(&text).map_err(|e| ClientError::Api(e.to_string()))
            }
            Err(ureq::Error::Status(code, response)) => {
                Err(self.api_error(code, &format!("PATCH {path}"), snippet(response)))
            }
            Err(error) => Err(ClientError::Transport(format!("PATCH {path}: {error}"))),
        }
    }

    /// Create an object (POST) from a full manifest.
    pub fn create(&self, path: &str, body: &Value) -> Result<Value, ClientError> {
        self.write_json("POST", path, body)
    }

    /// Replace an object (PUT) from a full manifest. The manifest must carry
    /// the current `metadata.resourceVersion`.
    pub fn replace(&self, path: &str, body: &Value) -> Result<Value, ClientError> {
        self.write_json("PUT", path, body)
    }

    fn write_json(&self, method: &str, path: &str, body: &Value) -> Result<Value, ClientError> {
        let payload = serde_json::to_string(body)
            .map_err(|error| ClientError::Api(format!("cannot encode body: {error}")))?;
        if method != "POST" && method != "PUT" {
            return Err(ClientError::Config(format!("unsupported method {method}")));
        }
        let url = self.url(path);
        let send = || {
            let builder = if method == "POST" {
                self.agent.post(&url)
            } else {
                self.agent.put(&url)
            };
            let request = builder
                .set("Content-Type", "application/json")
                .set("Accept", "application/json");
            self.authorize(request).send_string(&payload)
        };
        match self.call(send) {
            Ok(response) => {
                let text = response.into_string().unwrap_or_default();
                serde_json::from_str(&text)
                    .map_err(|error| ClientError::Api(format!("{method} {path}: {error}")))
            }
            Err(ureq::Error::Status(code, response)) => {
                Err(self.api_error(code, &format!("{method} {path}"), snippet(response)))
            }
            Err(error) => Err(ClientError::Transport(format!("{method} {path}: {error}"))),
        }
    }

    /// List a collection. Returns the decoded items.
    pub fn list(&self, path: &str) -> Result<Vec<Value>, ClientError> {
        Ok(self.list_with_resource_version(path)?.0)
    }

    /// List a collection together with the snapshot's `resourceVersion`, which
    /// is the cursor a watch must start from. A server that omits it leaves the
    /// caller in polling mode instead of inventing a cursor.
    pub fn list_with_resource_version(
        &self,
        path: &str,
    ) -> Result<(Vec<Value>, Option<String>), ClientError> {
        let doc = self.get(path)?;
        let items = doc
            .get("items")
            .and_then(|items| items.as_array())
            .cloned()
            .unwrap_or_default();
        let version = doc
            .get("metadata")
            .and_then(|metadata| metadata.get("resourceVersion"))
            .and_then(|version| version.as_str())
            .map(str::to_string);
        Ok((items, version))
    }

    /// Read one watch connection, delivering each frame as it arrives. The
    /// stream ends on the server's timeout, on EOF, when `stop` is set, or
    /// after the per-connection event bound; callers pass a callback so the
    /// store updates without waiting for the connection to close. `on_event`
    /// errors abort the stream because a half-applied frame sequence would
    /// leave the local snapshot wrong.
    pub fn watch<F>(
        &self,
        path: &str,
        resource_version: &str,
        timeout_seconds: u32,
        stop: &AtomicBool,
        mut on_event: F,
    ) -> Result<(), ClientError>
    where
        F: FnMut(WatchEvent) -> Result<(), String>,
    {
        let mut url = format!(
            "{}{}?watch=true&allowWatchBookmarks=true&timeoutSeconds={}&resourceVersion={}",
            self.base,
            path,
            timeout_seconds.clamp(5, 60),
            encode_segment(resource_version)
        );
        if resource_version == "0" {
            url.push_str("&sendInitialEvents=false");
        }
        let response = self.call(|| {
            self.watch_agent
                .get(&url)
                .set("Accept", "application/json")
                .set("Accept-Encoding", "identity")
                .call()
        });
        let response = match response {
            Ok(response) => response,
            Err(ureq::Error::Status(410, response)) => {
                return Err(ClientError::Gone(format!(
                    "watch {path}: {}",
                    snippet(response)
                )));
            }
            Err(ureq::Error::Status(code, response)) => {
                return Err(self.api_error(code, &format!("watch {path}"), snippet(response)));
            }
            Err(error) => {
                return Err(ClientError::Transport(format!("watch {path}: {error}")));
            }
        };

        const MAX_EVENTS: usize = 20_000;
        let mut seen = 0usize;
        let mut line = String::new();
        let mut reader = BufReader::new(response.into_reader());
        loop {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            line.clear();
            let read = reader
                .read_line(&mut line)
                .map_err(|error| ClientError::Transport(format!("watch {path}: {error}")))?;
            if read == 0 {
                break;
            }
            if line.len() > MAX_TEXT_BYTES {
                return Err(ClientError::Transport(format!(
                    "watch {path}: a frame exceeded {} MiB",
                    MAX_TEXT_BYTES / (1024 * 1024)
                )));
            }
            if let Some(event) = parse_watch_frame(&line)? {
                on_event(event).map_err(ClientError::Api)?;
                seen += 1;
                if seen >= MAX_EVENTS {
                    break;
                }
            }
        }
        Ok(())
    }
}

fn encode_segment(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(*byte as char)
            }
            _ => out.push_str(&format!("%{:02X}", *byte)),
        }
    }
    out
}

/// One resource kind the server says it serves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Discovered {
    pub kind: String,
    /// `api/v1` or `apis/<group>/<version>`.
    pub prefix: String,
    pub plural: String,
    pub namespaced: bool,
}

/// Ask the API server what it serves: `/api`, `/api/v1`, `/apis`, then each
/// group's preferred version. This is exactly what `kubectl api-resources` does.
pub fn discover(client: &KubeClient) -> Result<Vec<Discovered>, ClientError> {
    let mut prefixes = Vec::new();

    if let Ok(core) = client.get("/api") {
        let versions: Vec<String> = core
            .get("versions")
            .and_then(|v| v.as_array())
            .map(|list| {
                list.iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        for version in versions {
            prefixes.push(format!("api/{version}"));
        }
    }

    if let Ok(groups) = client.get("/apis") {
        let entries = groups
            .get("groups")
            .and_then(|g| g.as_array())
            .cloned()
            .unwrap_or_default();
        for group in entries {
            let version = group
                .get("preferredVersion")
                .and_then(|v| v.get("groupVersion"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .or_else(|| {
                    group
                        .get("versions")
                        .and_then(|v| v.as_array())
                        .and_then(|list| list.first())
                        .and_then(|v| v.get("groupVersion"))
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string())
                });
            if let Some(group_version) = version {
                prefixes.push(format!("apis/{group_version}"));
            }
        }
    }

    prefixes.sort();
    prefixes.dedup();
    let workers = prefixes.len().clamp(1, 8);
    let queue = std::sync::Mutex::new(prefixes.into_iter());
    let found = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        // API groups are independent; fanning out means one unresponsive
        // aggregated API no longer delays discovery of every other group.
        for _ in 0..workers {
            scope.spawn(|| loop {
                let prefix = { queue.lock().unwrap().next() };
                let Some(prefix) = prefix else { break };
                let mut local = Vec::new();
                collect_resources(client, &prefix, &mut local);
                found.lock().unwrap().extend(local);
            });
        }
    });

    let mut found = found.into_inner().unwrap();
    found.sort_by(|a, b| a.kind.cmp(&b.kind));
    found.dedup_by(|a, b| a.kind == b.kind);
    Ok(found)
}

fn collect_resources(client: &KubeClient, prefix: &str, out: &mut Vec<Discovered>) {
    let Ok(list) = client.get(&format!("/{prefix}")) else {
        return;
    };
    let Some(resources) = list.get("resources").and_then(|r| r.as_array()) else {
        return;
    };
    for resource in resources {
        let Some(name) = resource.get("name").and_then(|n| n.as_str()) else {
            continue;
        };
        // Subresources (`pods/log`, `deployments/scale`) are not collections.
        if name.contains('/') {
            continue;
        }
        let Some(kind) = resource.get("kind").and_then(|k| k.as_str()) else {
            continue;
        };
        let verbs: Vec<&str> = resource
            .get("verbs")
            .and_then(|v| v.as_array())
            .map(|list| list.iter().filter_map(|v| v.as_str()).collect())
            .unwrap_or_default();
        if !verbs.contains(&"list") || !verbs.contains(&"get") {
            continue;
        }
        if kind.ends_with("List") || kind.is_empty() {
            continue;
        }
        out.push(Discovered {
            kind: kind.to_string(),
            prefix: prefix.to_string(),
            plural: name.to_string(),
            namespaced: resource
                .get("namespaced")
                .and_then(|n| n.as_bool())
                .unwrap_or(true),
        });
    }
}

fn tls_config(
    context: &KubeContext,
    identity: Option<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>)>,
) -> Result<Arc<rustls::ClientConfig>, ClientError> {
    let mut roots = RootCertStore::empty();

    match ca_pem(context)? {
        Some(pem) => {
            let mut added = 0;
            for cert in rustls_pemfile::certs(&mut pem.as_bytes()) {
                let cert = cert.map_err(|e| ClientError::Config(format!("bad CA: {e}")))?;
                roots
                    .add(cert)
                    .map_err(|e| ClientError::Config(format!("bad CA: {e}")))?;
                added += 1;
            }
            if added == 0 {
                return Err(ClientError::Config(
                    "certificate-authority-data contained no certificate".into(),
                ));
            }
        }
        None => {
            // No CA in the kubeconfig: fall back to the public roots, which is
            // what a managed cluster with a public endpoint needs.
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        }
    }

    let builder = rustls::ClientConfig::builder().with_root_certificates(roots);

    let config = match identity {
        Some((certs, key)) => builder
            .with_client_auth_cert(certs, key)
            .map_err(|e| ClientError::Config(format!("client certificate rejected: {e}")))?,
        None => builder.with_no_client_auth(),
    };

    Ok(Arc::new(config))
}

/// Turn the context into the credential the connection will actually send.
///
/// Order follows `kubectl`: an `exec` block wins because a context that has one
/// keeps no usable token in the file; otherwise a certificate pair, then a
/// token (inline, from `tokenFile`, or left behind by an `auth-provider`), then
/// basic auth. A context with none of these is allowed to try anonymously — the
/// cluster may genuinely allow it — and a 401 then says exactly that.
fn classify_exec_error(message: String, timed_out: bool, cancelled: bool) -> ClientError {
    if cancelled {
        ClientError::Cancelled(message)
    } else if timed_out {
        ClientError::ExecTimeout(message)
    } else {
        ClientError::Config(message)
    }
}

fn resolve_credentials(
    context: &KubeContext,
    cancel: Option<&AtomicBool>,
) -> Result<Material, ClientError> {
    if let Some(spec) = &context.exec {
        let credential = exec::run_with_budget(spec, exec::timeout(), cancel).map_err(|error| {
            let message = format!("context `{}`: {error}", context.name);
            classify_exec_error(message, error.timed_out(), error.cancelled())
        })?;
        let identity = identity_from_exec(&credential, context)?;
        return Ok(Material {
            token: credential.token,
            basic: None,
            identity,
            exec: Some(spec.clone()),
            expires: credential.expires,
        });
    }

    let identity = identity_from_context(context)?;
    let basic = context
        .username
        .as_deref()
        .filter(|user| !user.is_empty())
        .map(|user| {
            let joined = format!("{}:{}", user, context.password.clone().unwrap_or_default());
            base64::engine::general_purpose::STANDARD.encode(joined)
        });
    let token = context
        .token
        .clone()
        .filter(|token| !token.trim().is_empty())
        .or_else(|| context.auth_provider_token().map(str::to_string));

    Ok(Material {
        token,
        basic,
        identity,
        exec: None,
        expires: None,
    })
}

fn identity_from_exec(
    credential: &ExecCredential,
    context: &KubeContext,
) -> Result<Option<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>)>, ClientError> {
    match (&credential.client_certificate, &credential.client_key) {
        (Some(cert), Some(key)) => parse_identity(cert, key, "exec plugin"),
        (Some(_), None) => Err(ClientError::Config(format!(
            "context `{}`: the exec plugin returned a client certificate but no key",
            context.name
        ))),
        (None, _) => Ok(None),
    }
}

fn snippet(response: ureq::Response) -> String {
    response
        .into_string()
        .unwrap_or_default()
        .chars()
        .take(240)
        .collect()
}

fn decode_maybe_base64(data: &str) -> Vec<u8> {
    let trimmed = data.trim();
    base64::engine::general_purpose::STANDARD
        .decode(trimmed)
        .unwrap_or_else(|_| trimmed.as_bytes().to_vec())
}

fn read_file_or(path: &Option<String>, data: &Option<String>) -> Option<Vec<u8>> {
    if let Some(data) = data {
        return Some(decode_maybe_base64(data));
    }
    if let Some(path) = path {
        return std::fs::read(path).ok();
    }
    None
}

fn ca_pem(context: &KubeContext) -> Result<Option<String>, ClientError> {
    let Some(bytes) = read_file_or(&context.ca_path, &context.ca_data) else {
        return Ok(None);
    };
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

fn identity_from_context(
    context: &KubeContext,
) -> Result<Option<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>)>, ClientError> {
    let Some(cert_bytes) = read_file_or(&context.cert_path, &context.cert_data) else {
        return Ok(None);
    };
    let Some(key_bytes) = read_file_or(&context.key_path, &context.key_data) else {
        return Ok(None);
    };
    parse_identity(&cert_bytes, &key_bytes, "kubeconfig")
}

fn parse_identity(
    cert_bytes: &[u8],
    key_bytes: &[u8],
    source: &str,
) -> Result<Option<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>)>, ClientError> {
    let certs: Vec<CertificateDer<'static>> = rustls_pemfile::certs(&mut &cert_bytes[..])
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| ClientError::Config(format!("bad client certificate from {source}: {e}")))?;
    if certs.is_empty() {
        return Err(ClientError::Config(format!(
            "client certificate from {source} contained no certificate"
        )));
    }
    let key = rustls_pemfile::private_key(&mut &key_bytes[..])
        .map_err(|e| ClientError::Config(format!("bad client key from {source}: {e}")))?
        .ok_or_else(|| {
            ClientError::Config(format!("client key from {source} contained no key"))
        })?;
    Ok(Some((certs, key)))
}


/// Container logs are bytes, not guaranteed UTF-8. A binary or partially
/// written line must not fail the whole `pods/log` request: decode lossily and
/// let the invalid bytes render as U+FFFD.
fn decode_text(bytes: Vec<u8>) -> String {
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::{ClientError, WatchEventKind, decode_text, parse_watch_frame};

    #[test]
    fn invalid_utf8_in_a_log_response_is_not_fatal() {
        let mut bytes = b"2026-01-01T00:00:00Z INFO ok\n".to_vec();
        bytes.extend_from_slice(&[0xff, 0xfe, b'\n']);
        let text = decode_text(bytes);
        assert!(text.starts_with("2026-01-01T00:00:00Z INFO ok"));
        assert!(text.ends_with("\n"));
        assert!(text.contains('\u{fffd}'));
    }

    #[test]
    fn valid_utf8_is_unchanged() {
        assert_eq!(decode_text("héllo".as_bytes().to_vec()), "héllo");
    }

    #[test]
    fn watch_frames_carry_the_snapshot_cursor() {
        let frame = r#"{"type":"MODIFIED","object":{"metadata":{"name":"api-0","resourceVersion":"442"}}}"#;
        let event = parse_watch_frame(frame).unwrap().unwrap();
        assert_eq!(event.kind, WatchEventKind::Modified);
        assert_eq!(event.resource_version.as_deref(), Some("442"));
        assert_eq!(event.object["metadata"]["name"], "api-0");
    }

    #[test]
    fn watch_bookmarks_keep_the_cursor_without_an_object_change() {
        let frame = r#"{"type":"BOOKMARK","object":{"metadata":{"resourceVersion":"900"}}}"#;
        let event = parse_watch_frame(frame).unwrap().unwrap();
        assert_eq!(event.kind, WatchEventKind::Bookmark);
        assert_eq!(event.resource_version.as_deref(), Some("900"));
        assert!(parse_watch_frame(" \n").unwrap().is_none());
    }

    #[test]
    fn watch_error_frames_become_honest_errors() {
        let frame = r#"{"type":"ERROR","object":{"reason":"Expired","message":"too old"}}"#;
        let error = parse_watch_frame(frame).unwrap_err().to_string();
        assert!(error.contains("too old"));
        assert!(matches!(
            parse_watch_frame("not json"),
            Err(ClientError::Api(_))
        ));
    }
}
