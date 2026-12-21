//! Keeping a live cluster in sync.
//!
//! The first pass lists every kind the IDE can render and records each list's
//! `resourceVersion`. From then on one watcher per kind applies incremental
//! events. A `410 Gone` relists before watching again; a kind whose watch is
//! refused or repeatedly breaks falls back to polling and says so in the
//! connection status. The watcher threads are owned by this connection and end
//! when the cluster component is unloaded.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use crate::api::{SYNC_KINDS, api_for};
use crate::client::{ClientError, KubeClient, WatchEvent, WatchEventKind};
use crate::cluster::{ClusterHandle, ClusterInfo, SyncMode};
use crate::kubeconfig::KubeContext;
use crate::object::Resource;
use crate::store::Store;

/// How long to wait between a full pass and a metrics round.
const INTERVAL: Duration = Duration::from_secs(3);
/// How long to wait when the cluster is unreachable.
const BACKOFF: Duration = Duration::from_secs(6);
/// A watch connection is short-lived: the server closes it at this timeout and
/// the watcher reconnects from the last event's resource version.
const WATCH_TIMEOUT: u32 = 8;
/// How many consecutive watch failures justify a final relist, then polling.
const WATCH_RETRIES: u32 = 3;
#[cfg(not(test))]
const WATCH_RETRY_DELAY: Duration = Duration::from_secs(1);
#[cfg(test)]
const WATCH_RETRY_DELAY: Duration = Duration::from_millis(20);

/// One full pass over every kind. Returns the object count and the first error.
/// Exposed so tests can drive a pass without starting a thread.
pub fn sync_once(client: &KubeClient, store: &Store) -> (usize, Option<String>) {
    let (total, error, _) = sync_once_with_versions(client, store);
    (total, error)
}

/// A full pass that also returns each kind's watch cursor. A kind with no
/// `resourceVersion` is left in polling mode by the caller.
fn sync_once_with_versions(
    client: &KubeClient,
    store: &Store,
) -> (usize, Option<String>, HashMap<&'static str, String>) {
    let custom = crate::api::discovered_kinds();
    let kinds: Vec<&'static str> = SYNC_KINDS
        .iter()
        .copied()
        .chain(custom.into_iter())
        .collect();
    let workers = kinds.len().clamp(1, 8);
    let queue = std::sync::Mutex::new(kinds.into_iter());
    let results = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        // A single slow or unavailable kind must not hold up every other
        // kind; each worker lists one kind at a time against the shared store.
        for _ in 0..workers {
            scope.spawn(|| loop {
                let kind = { queue.lock().unwrap().next() };
                let Some(kind) = kind else { break };
                let result = sync_kind(client, store, kind);
                results.lock().unwrap().push((kind, result));
            });
        }
    });

    let mut total = 0;
    let mut first_error: Option<String> = None;
    let mut versions = HashMap::new();
    for (kind, result) in results.into_inner().unwrap() {
        match result {
            Ok((count, version)) => {
                total += count;
                if let Some(version) = version {
                    versions.insert(kind, version);
                }
            }
            Err(error) => {
                if first_error.is_none() {
                    first_error = Some(error.to_string());
                }
            }
        }
    }
    (total, first_error, versions)
}

/// List one kind and replace its snapshot in a single store version bump.
fn sync_kind(
    client: &KubeClient,
    store: &Store,
    kind: &'static str,
) -> Result<(usize, Option<String>), ClientError> {
    let api = api_for(kind)
        .ok_or_else(|| ClientError::Config(format!("no API path known for `{kind}`")))?;
    let (items, version) = client.list_with_resource_version(&api.path(None))?;
    let mut fresh = Vec::with_capacity(items.len());
    for item in items {
        if let Some(resource) = Resource::parse(kind, item) {
            fresh.push(resource);
        }
    }
    Ok((store.replace_kind(kind, fresh), version))
}

/// Apply one watch frame. An unparseable object is a reason to relist, not a
/// reason to keep a half-updated snapshot.
fn apply_watch_event(store: &Store, kind: &'static str, event: WatchEvent) -> Result<(), String> {
    match event.kind {
        WatchEventKind::Added | WatchEventKind::Modified => {
            let Some(resource) = Resource::parse(kind, event.object) else {
                return Err(format!("watch {kind}: object has no resource identity"));
            };
            store.upsert(resource);
        }
        WatchEventKind::Deleted => {
            let Some(uid) = event
                .object
                .get("metadata")
                .and_then(|meta| meta.get("uid"))
                .and_then(|uid| uid.as_str())
            else {
                return Err(format!("watch {kind}: deleted object has no uid"));
            };
            store.remove(uid);
        }
        WatchEventKind::Bookmark => {}
        WatchEventKind::Error => {
            return Err(format!("watch {kind}: server sent an error frame"));
        }
    }
    Ok(())
}


fn sleep_interruptible(stop: &AtomicBool, duration: Duration) {
    let steps = duration.as_millis().div_ceil(100).max(1) as u32;
    for _ in 0..steps {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// One kind's watcher. The state is local to the thread: no global cursors, no
/// shared watcher registry, and shutdown is one flag owned by the connection.
/// Each frame is applied to the store as it arrives; when the watch path keeps
/// failing even after a relist, the worker reports polling and stays there.
fn watch_kind(
    handle: ClusterHandle,
    client: KubeClient,
    store: Arc<Store>,
    kind: &'static str,
    initial_version: String,
    stop: Arc<AtomicBool>,
) {
    let mut version = initial_version;
    let mut failures = 0u32;
    let mut announced = false;

    loop {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let Some(api) = api_for(kind) else { return };
        let path = api.path(None);
        let mut streamed_version = version.clone();
        let result = client.watch(
            &path,
            &version,
            WATCH_TIMEOUT,
            &stop,
            |event| {
                let next_version = event.resource_version.clone();
                apply_watch_event(&store, kind, event)?;
                if let Some(next) = next_version {
                    streamed_version = next;
                }
                Ok(())
            },
        );
        version = streamed_version;
        match result {
            Ok(()) => {
                if !announced {
                    handle.set_sync_mode(kind, SyncMode::Watch);
                    announced = true;
                }
                failures = 0;
                // A server that closes immediately must not spin a hot
                // reconnect loop; normal streams close after their timeout.
                sleep_interruptible(&stop, Duration::from_millis(100));
                continue;
            }
            Err(error) => {
                failures += 1;
                // `410 Gone` means this cursor expired. Relist to recover the
                // snapshot before retrying, but do not reset the failure count:
                // a server that keeps rejecting watch must still degrade to
                // polling instead of silently reconnecting forever while the
                // status line claims watch.
                if matches!(error, ClientError::Gone(_)) && failures < WATCH_RETRIES {
                    if let Ok((_, Some(next))) = sync_kind(&client, &store, kind) {
                        version = next;
                    }
                }
            }
        }

        if failures >= WATCH_RETRIES {
            // One final relist catches up any missed changes; from here the
            // worker polls and the status reports polling as the active path.
            let _ = sync_kind(&client, &store, kind);
            handle.set_sync_mode(kind, SyncMode::Polling);
            poll_kind(&client, &store, kind, &stop);
            return;
        }
        sleep_interruptible(&stop, WATCH_RETRY_DELAY);
    }
}

/// Fallback for an API server or proxy that cannot sustain a watch. Polling is
/// slower but exact, and the status line says which kinds use it.
fn poll_kind(client: &KubeClient, store: &Store, kind: &'static str, stop: &AtomicBool) {
    while !stop.load(Ordering::Relaxed) {
        sleep_interruptible(stop, INTERVAL);
        if stop.load(Ordering::Relaxed) {
            return;
        }
        if sync_kind(client, store, kind).is_err() {
            sleep_interruptible(stop, BACKOFF);
        }
    }
}

/// Fold one round of metrics-server samples onto the objects.
///
/// `None` means the metrics API is not installed (or not permitted): the UI uses
/// that to say "no metrics" instead of drawing a flat line.
fn sync_metrics(client: &KubeClient, handle: &ClusterHandle, store: &Store) -> Option<usize> {
    let nodes = client.get("/apis/metrics.k8s.io/v1beta1/nodes").ok()?;
    let pods = client.get("/apis/metrics.k8s.io/v1beta1/pods").ok()?;
    let mut samples = crate::metrics::node_samples(&nodes);
    samples.extend(crate::metrics::pod_samples(&pods));
    let applied = store.apply_metrics(&samples);
    handle.record_metric_samples(&samples);
    Some(applied)
}

/// The built-in provider. It becomes one of two sources the UI can show; a
/// Prometheus component replaces it by marking the handle external.
fn metrics_server_info() -> crate::metrics::ProviderInfo {
    crate::metrics::ProviderInfo {
        name: "metrics-server".into(),
        endpoint: None,
        detail: "metrics.k8s.io · one-minute window · nodes and pods".into(),
    }
}

/// One metrics round from the built-in provider, unless a component owns it.
fn poll_builtin_metrics(handle: &ClusterHandle, client: &KubeClient, store: &Store) {
    if handle.has_external_metrics() {
        return;
    }
    let available = sync_metrics(client, handle, store).is_some();
    handle.set_metrics_provider(metrics_server_info());
    handle.set_metrics_available(available);
    if available {
        handle.set_metrics_error(None);
    }
}

/// Start a connection and return at once.
///
/// Everything expensive happens on the worker: resolving credentials (which can
/// mean running an `exec` plugin and waiting for a cloud token), discovery, and
/// the first full pass over every kind. Progress and failure land on the
/// handle's status, which the status bar already renders.
pub fn spawn(info: ClusterInfo, context: KubeContext) -> ClusterHandle {
    let store = Store::new();
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let handle = ClusterHandle::new(info, store.clone(), move || {
        stop.store(true, Ordering::Relaxed);
    });
    let thread_handle = handle.clone();
    let spawned = thread::Builder::new()
        .name("cairn-live-cluster".into())
        .spawn(move || connect(thread_handle, context, store, flag));
    if let Err(error) = spawned {
        handle.mark_failed(format!("cannot start the connection thread: {error}"), 0);
    }
    handle
}

/// How many times a failed initial connection is retried before giving up.
/// Local configuration errors (bad kubeconfig, a refused credential plugin)
/// are not retried: nothing about them changes by waiting.
const CONNECT_RETRIES: u32 = 5;

/// Extra attempts granted to an exec credential plugin that was stopped at its
/// deadline. A cold-start timeout on the first context is often cured because
/// the CLI's own caches are warm by the second run; a plugin that is genuinely
/// stuck is still bounded by the attempt count.
const CREDENTIAL_RETRIES: u32 = 2;

/// Breathing room before restarting a plugin that just timed out, so a first
/// start that is nearly finished is not interrupted twice.
const CREDENTIAL_RETRY_DELAY: Duration = Duration::from_millis(750);

enum CredentialAttempt<T> {
    Acquired(T),
    Failed(String),
    Stopped,
}

/// Run `attempt` until it yields a client, the connection is closed, or the
/// error is one that waiting cannot change. Only deadline stops are retried:
/// bad configuration, a plugin that exited with an error, or a missing binary
/// are reported at once. `on_retry` sees the interim notice while the user is
/// still waiting, so the UI can say that a slow plugin is being given another
/// chance instead of showing a final failure.
fn with_credential_retries<T>(
    stop: &AtomicBool,
    mut on_retry: impl FnMut(&str),
    mut attempt: impl FnMut() -> Result<T, ClientError>,
) -> CredentialAttempt<T> {
    for retry in 0..=CREDENTIAL_RETRIES {
        if stop.load(Ordering::Relaxed) {
            return CredentialAttempt::Stopped;
        }
        match attempt() {
            Ok(value) => return CredentialAttempt::Acquired(value),
            Err(error) if error.is_cancelled() => return CredentialAttempt::Stopped,
            Err(error) if error.is_exec_timeout() && retry < CREDENTIAL_RETRIES => {
                on_retry(&format!(
                    "{error} (retry {}/{CREDENTIAL_RETRIES})",
                    retry + 1
                ));
                sleep_interruptible(stop, CREDENTIAL_RETRY_DELAY);
            }
            Err(error) => return CredentialAttempt::Failed(error.to_string()),
        }
    }
    unreachable!("every iteration returns on its last attempt")
}

fn connect(handle: ClusterHandle, context: KubeContext, store: Arc<Store>, stop: Arc<AtomicBool>) {
    // Switching clusters runs the new context's exec plugin while the old
    // cluster is still visible. A cold CLI can exceed one deadline; the
    // attempt wrapper retries only that case, while stop closes the window on
    // a plugin that is still running.
    let attempt = with_credential_retries(
        &stop,
        |notice| handle.mark_failed(notice.to_string(), 0),
        || KubeClient::from_context_with_cancel(&context, Some(&stop)),
    );
    let client = match attempt {
        CredentialAttempt::Acquired(client) => Arc::new(client),
        CredentialAttempt::Stopped => return,
        CredentialAttempt::Failed(message) => {
            // A local failure: no credential, a certificate that will not parse,
            // a plugin that refused, or one that stayed stuck through every
            // attempt. The reason stays on the handle.
            handle.mark_failed(message, 0);
            return;
        }
    };
    {
        // The credential came through; drop the interim retry notice before
        // the first sync so a slow connect does not keep showing a stale error.
        let mut status = handle.status();
        if status.error.is_some() {
            status.error = None;
            handle.set_status(status);
        }
    }
    handle.attach_client(client.clone());
    if stop.load(Ordering::Relaxed) {
        return;
    }

    let mut probe = None;
    let mut synced = 0;
    let mut error = None;
    let mut versions = HashMap::new();
    for attempt in 0..=CONNECT_RETRIES {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        // Ask the server what it serves before the first pass, so custom
        // resources are part of the very first sync instead of appearing a
        // pass later. Discovery and the first list pass each fan out over
        // several connections; one slow API group no longer serialises all
        // the others behind it.
        crate::api::clear_discovered();
        match crate::client::discover(&client) {
            Ok(discovered) => {
                for item in discovered {
                    if crate::object::kind_info(&item.kind).is_some() {
                        continue; // a built-in kind, already has a static path
                    }
                    let kind = crate::object::intern(&item.kind);
                    crate::api::register_discovered(
                        kind,
                        crate::api::ApiResource {
                            prefix: crate::object::intern(&item.prefix),
                            plural: crate::object::intern(&item.plural),
                            namespaced: item.namespaced,
                        },
                    );
                }
            }
            Err(_) => {
                // Discovery needs cluster-wide read on /api and /apis; a user
                // who cannot read them still gets the built-in kinds.
            }
        }
        if stop.load(Ordering::Relaxed) {
            return;
        }

        // The version probe runs alongside the first full pass instead of
        // before it.
        let (version_result, first_pass) = std::thread::scope(|scope| {
            let version_thread = scope.spawn(|| client.version());
            let first_pass = sync_once_with_versions(&client, &store);
            let version_result = version_thread.join().ok().flatten();
            (version_result, first_pass)
        });
        probe = version_result;
        let (count, pass_error, pass_versions) = first_pass;
        synced = count;
        error = pass_error;
        versions = pass_versions;
        if stop.load(Ordering::Relaxed) {
            return;
        }
        match &error {
            Some(pass_error) if synced == 0 => {
                if attempt == CONNECT_RETRIES {
                    handle.mark_failed(
                        format!("cannot reach {}: {pass_error}", handle.info().server),
                        0,
                    );
                    return;
                }
                // Brief exponential backoff, capped so a recovered server is
                // picked up soon after it comes back.
                let delay = Duration::from_secs(1u64 << attempt.min(3));
                handle.mark_failed(
                    format!(
                        "cannot reach {}: {pass_error} (retry {}/{CONNECT_RETRIES})",
                        handle.info().server,
                        attempt + 1
                    ),
                    0,
                );
                sleep_interruptible(&stop, delay);
            }
            Some(pass_error) => {
                handle.mark_partial(pass_error.clone(), synced);
                break;
            }
            None => {
                handle.mark_connected(synced);
                break;
            }
        }
    }

    if let Some(version) = probe {
        handle.set_version(version);
    }
    {
        // The connection is reported before the optional metrics-server probe
        // runs: a cluster without metrics-server must open at once, not wait
        // for two more timeouts.
        let mut watchers = Vec::new();
        let custom = crate::api::discovered_kinds();
        for kind in SYNC_KINDS.iter().copied().chain(custom.into_iter()) {
            let Some(version) = versions.get(&kind).cloned() else {
                handle.set_sync_mode(kind, SyncMode::Polling);
                let watcher_client = (*client).clone();
                let watcher_store = store.clone();
                let watcher_stop = stop.clone();
                if let Ok(thread) = thread::Builder::new()
                    .name(format!("cairn-poll-{kind}"))
                    .spawn(move || poll_kind(&watcher_client, &watcher_store, kind, &watcher_stop))
                {
                    watchers.push(thread);
                }
                continue;
            };
            let watcher_handle = handle.clone();
            let watcher_client = (*client).clone();
            let watcher_store = store.clone();
            let watcher_stop = stop.clone();
            let spawned = thread::Builder::new()
                .name(format!("cairn-watch-{kind}"))
                .spawn(move || {
                    watch_kind(
                        watcher_handle,
                        watcher_client,
                        watcher_store,
                        kind,
                        version,
                        watcher_stop,
                    )
                });
            if let Ok(thread) = spawned {
                watchers.push(thread);
            }
        }

        // Metrics come after the object plane is already usable.
        poll_builtin_metrics(&handle, &client, &store);
        handle.record_usage_sample();

        // The object plane now lives in the watchers. This loop keeps the metric
        // overlay fresh and records usage history at its own cadence.
        while !stop.load(Ordering::Relaxed) {
            sleep_interruptible(&stop, INTERVAL);
            if stop.load(Ordering::Relaxed) {
                break;
            }
            poll_builtin_metrics(&handle, &client, &store);
            handle.record_usage_sample();
        }

        // Unloading the component sets stop; join so no watcher survives the fiber.
        for watcher in watchers {
            let _ = watcher.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn watch_event(kind: WatchEventKind, uid: &str) -> WatchEvent {
        WatchEvent {
            kind,
            object: json!({
                "apiVersion": "v1",
                "kind": "Pod",
                "metadata": {"name": uid, "namespace": "payments", "uid": uid}
            }),
            resource_version: Some(format!("rv-{uid}")),
        }
    }

    #[test]
    fn watch_events_mutate_the_indexed_store() {
        let store = Store::new();
        apply_watch_event(&store, "Pod", watch_event(WatchEventKind::Added, "pod-1")).unwrap();
        assert_eq!(store.count("Pod"), 1);
        assert!(store.get_by("Pod", Some("payments"), "pod-1").is_some());

        apply_watch_event(&store, "Pod", watch_event(WatchEventKind::Deleted, "pod-1")).unwrap();
        assert_eq!(store.count("Pod"), 0);
    }

    #[test]
    fn repeated_gone_responses_fall_back_to_polling_without_claiming_watch() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        use std::path::PathBuf;
        use std::sync::atomic::AtomicUsize;
        use std::time::Instant;

        use crate::client::KubeClient;
        use crate::cluster::ClusterInfo;
        use crate::kubeconfig::KubeContext;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.set_nonblocking(true).expect("nonblocking");
        let addr = listener.local_addr().expect("addr");
        let stop = Arc::new(AtomicBool::new(false));
        let server_stop = stop.clone();
        let attempts = Arc::new(AtomicUsize::new(0));
        let server_attempts = attempts.clone();
        let server = thread::spawn(move || {
            while !server_stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                        let mut request_line = String::new();
                        if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
                            continue;
                        }
                        loop {
                            let mut header = String::new();
                            if reader.read_line(&mut header).unwrap_or(0) == 0
                                || header.trim().is_empty()
                            {
                                break;
                            }
                        }
                        let (status, body) = if request_line.contains("watch=true") {
                            server_attempts.fetch_add(1, Ordering::SeqCst);
                            (
                                "410 Gone",
                                r#"{"kind":"Status","apiVersion":"v1","status":"Failure","message":"too old resource version","reason":"Expired","code":410}"#
                                    .to_string(),
                            )
                        } else {
                            (
                                "200 OK",
                                r#"{"apiVersion":"v1","kind":"PodList","metadata":{"resourceVersion":"42"},"items":[{"apiVersion":"v1","kind":"Pod","metadata":{"name":"api-0","namespace":"payments","uid":"uid-api-0"}}]}"#
                                    .to_string(),
                            )
                        };
                        let response = format!(
                            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(response.as_bytes());
                        let _ = stream.flush();
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        let context = KubeContext {
            name: "test".into(),
            cluster: "test".into(),
            server: format!("http://{addr}"),
            user: "tester".into(),
            namespace: "payments".into(),
            token: Some("secret-token".into()),
            ca_path: None,
            ca_data: None,
            cert_path: None,
            cert_data: None,
            key_path: None,
            key_data: None,
            insecure: false,
            username: None,
            password: None,
            exec: None,
            auth_provider: None,
            file: None,
            base_dir: PathBuf::from("."),
        };
        let client = KubeClient::from_context(&context).expect("client");
        let store = Store::new();
        let cluster = ClusterHandle::new(ClusterInfo::demo(), store.clone(), || {});
        let watcher = {
            let handle = cluster.clone();
            let client = client.clone();
            let store = store.clone();
            let stop = stop.clone();
            thread::spawn(move || {
                watch_kind(handle, client, store, "Pod", "1".into(), stop)
            })
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while cluster.sync_modes().get("Pod") != Some(&SyncMode::Polling) {
            assert!(
                Instant::now() < deadline,
                "persistent watch failures must switch the kind to polling"
            );
            thread::sleep(Duration::from_millis(20));
        }
        assert!(attempts.load(Ordering::SeqCst) >= WATCH_RETRIES as usize);
        assert_eq!(cluster.status().sync, "polling · 1 kinds");
        assert_eq!(store.count("Pod"), 1, "the final relist must populate the store");
        stop.store(true, Ordering::Relaxed);
        watcher.join().expect("watcher");
        server.join().expect("server");
    }

    #[test]
    fn credential_deadline_stops_are_retried_until_a_client_is_ready() {
        use std::sync::atomic::AtomicU32;

        use crate::client::ClientError;

        let stop = AtomicBool::new(false);
        let attempts = AtomicU32::new(0);
        let mut notices: Vec<String> = Vec::new();
        let outcome = with_credential_retries::<&'static str>(
            &stop,
            |notice| notices.push(notice.to_string()),
            || {
                let attempt = attempts.fetch_add(1, Ordering::SeqCst);
                if attempt < 2 {
                    Err(ClientError::ExecTimeout(
                        "exec plugin `aws` did not answer within 60 s and was stopped".into(),
                    ))
                } else {
                    Ok("client")
                }
            },
        );
        assert!(matches!(outcome, CredentialAttempt::Acquired("client")));
        assert_eq!(attempts.load(Ordering::SeqCst), 3);
        assert_eq!(notices.len(), 2);
        assert!(notices[0].contains("retry 1/2"), "{notices:?}");
        assert!(notices[1].contains("retry 2/2"), "{notices:?}");
    }

    #[test]
    fn credential_configuration_errors_are_not_retried() {
        use std::sync::atomic::AtomicU32;

        use crate::client::ClientError;

        let stop = AtomicBool::new(false);
        let attempts = AtomicU32::new(0);
        let mut notices = 0u32;
        let outcome = with_credential_retries::<&'static str>(
            &stop,
            |_| notices += 1,
            || {
                attempts.fetch_add(1, Ordering::SeqCst);
                Err(ClientError::Config("context `prod`: no such context".into()))
            },
        );
        match outcome {
            CredentialAttempt::Failed(message) => {
                assert!(message.contains("no such context"), "{message}");
            }
            _ => panic!("a configuration error must not be retried"),
        }
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert_eq!(notices, 0);
    }

    #[test]
    fn credential_timeouts_are_bounded_and_reported_after_the_last_attempt() {
        use std::sync::atomic::AtomicU32;

        use crate::client::ClientError;

        let stop = AtomicBool::new(false);
        let attempts = AtomicU32::new(0);
        let mut notices = 0u32;
        let outcome = with_credential_retries::<&'static str>(
            &stop,
            |_| notices += 1,
            || {
                attempts.fetch_add(1, Ordering::SeqCst);
                Err(ClientError::ExecTimeout(
                    "context `prod`: exec plugin `aws` did not answer within 60 s and was stopped"
                        .into(),
                ))
            },
        );
        match outcome {
            CredentialAttempt::Failed(message) => {
                assert!(message.contains("did not answer within 60 s"), "{message}");
            }
            _ => panic!("repeated timeouts must end in a reported failure"),
        }
        assert_eq!(attempts.load(Ordering::SeqCst), CREDENTIAL_RETRIES + 1);
        assert_eq!(notices, CREDENTIAL_RETRIES);
    }

    #[test]
    fn a_closed_connection_stops_credential_attempts_immediately() {
        use std::sync::atomic::AtomicU32;

        use crate::client::ClientError;

        let stop = AtomicBool::new(true);
        let attempts = AtomicU32::new(0);
        let outcome = with_credential_retries::<&'static str>(
            &stop,
            |_| {},
            || {
                attempts.fetch_add(1, Ordering::SeqCst);
                Ok("client")
            },
        );
        assert!(matches!(outcome, CredentialAttempt::Stopped));
        assert_eq!(attempts.load(Ordering::SeqCst), 0);

        let stop = AtomicBool::new(false);
        let attempts = AtomicU32::new(0);
        let outcome = with_credential_retries::<&'static str>(
            &stop,
            |_| {},
            || {
                attempts.fetch_add(1, Ordering::SeqCst);
                Err(ClientError::Cancelled(
                    "exec plugin `aws` was stopped because the connection closed".into(),
                ))
            },
        );
        assert!(matches!(outcome, CredentialAttempt::Stopped));
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
    }
}
