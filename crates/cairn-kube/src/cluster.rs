//! The cluster handle every view depends on.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;

use crate::store::Store;

/// Identity and address of a cluster.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClusterInfo {
    pub id: String,
    pub name: String,
    pub server: String,
    pub version: String,
    /// `demo` for the built-in simulated cluster, `kubeconfig` for a real one.
    pub provider: String,
    pub user: String,
    pub namespace: String,
    /// The kubeconfig this context came from, when it did. `kubectl`-backed
    /// transports pass this as `--kubeconfig`; without it a context from a
    /// file outside the default path is invisible to them.
    pub kubeconfig: Option<String>,
}

impl ClusterInfo {
    /// Stable identity for state that must not cross cluster boundaries
    /// (for example a confirmed AI action proposal). Includes the transport
    /// provider, kubeconfig context id, server, user and kubeconfig path.
    pub fn identity(&self) -> String {
        format!(
            "{}|{}|{}|{}|{}",
            self.provider,
            self.id,
            self.server,
            self.user,
            self.kubeconfig.as_deref().unwrap_or("")
        )
    }

    pub fn demo() -> ClusterInfo {
        ClusterInfo {
            id: "cairn-demo".into(),
            name: "cairn-demo".into(),
            server: "https://demo.cairn.local:6443".into(),
            version: "v1.31.2".into(),
            provider: "demo".into(),
            user: "demo".into(),
            namespace: "default".into(),
            kubeconfig: None,
        }
    }
}

/// What the connection is doing right now, for the status bar and the cluster
/// pill. A client that cannot reach its cluster should say so, not look empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncMode {
    Watch,
    Polling,
}

#[derive(Clone, Debug, Default)]
pub struct ConnectionStatus {
    pub connected: bool,
    /// Objects the last full sync landed.
    pub synced: usize,
    /// The last error, kept until a sync succeeds again.
    pub error: Option<String>,
    /// Human-readable data path: watch, polling, or a mix after a fallback.
    pub sync: String,
}

impl ConnectionStatus {
    /// A handle that exists but has neither connected nor failed is still
    /// connecting: the first pass runs off the UI thread, and saying
    /// "disconnected" during it would be a lie in the other direction.
    pub fn is_connecting(&self) -> bool {
        !self.connected && self.error.is_none()
    }
}

/// One sample of cluster-wide usage, in percent.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MetricPoint {
    pub cpu: f32,
    pub mem: f32,
}

/// One per-object sample kept for the expandable charts. Network fields use
/// `-1` for "provider has no series", so a point stays a compact fixed record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MetricHistoryPoint {
    pub at: u64,
    pub cpu_millis: i64,
    pub memory_mib: i64,
    pub rx_bps: i64,
    pub tx_bps: i64,
}

/// Twelve hours at one sample per 30 seconds. The UI asks for at most 12h.
const METRIC_HISTORY_SECONDS: u64 = 12 * 60 * 60;
const METRIC_HISTORY_INTERVAL: u64 = 30;

/// A short rolling window of usage, for the sparklines on the overview.
#[derive(Clone, Debug, Default)]
pub struct MetricsHistory {
    pub points: Vec<MetricPoint>,
    /// False until the first real sample arrives; the UI says so instead of
    /// drawing a flat line that looks like an idle cluster.
    pub available: bool,
}

impl MetricsHistory {
    const CAPACITY: usize = 60;
}

pub struct HandleInner {
    /// Mutable only for the server version, which arrives from the first
    /// background probe rather than from the kubeconfig.
    pub info: Mutex<ClusterInfo>,
    pub store: Arc<Store>,
    status: Mutex<ConnectionStatus>,
    /// Per-kind data path. A proxy that cannot sustain a watch must not be
    /// reported as streaming.
    sync_modes: Mutex<HashMap<String, SyncMode>>,
    /// Bumped on every status change so the window can repaint when a
    /// connection succeeds or fails without any object having moved.
    status_rev: AtomicU64,
    /// Present for live clusters: the actions that write need a real endpoint.
    client: Mutex<Option<Arc<crate::client::KubeClient>>>,
    /// Present while a Prometheus provider owns metrics: history queries for
    /// the drawer go to the same endpoint instead of inventing old samples.
    prometheus: Mutex<Option<Arc<crate::prometheus::PrometheusClient>>>,
    history: Mutex<MetricsHistory>,
    metric_history: Mutex<HashMap<String, VecDeque<MetricHistoryPoint>>>,
    /// Which provider is answering, and whether it answered last round.
    metrics: Mutex<crate::metrics::ProviderState>,
    /// Why automatic discovery has not taken over, kept separately from the
    /// provider error: metrics-server can be answering at the same time, and
    /// its successful poll must not erase the discovery explanation.
    metrics_discovery: Mutex<Option<String>>,
    /// Set by an external provider component; the cluster's own metrics-server
    /// poll stands down while it is set, so two sources never overwrite one
    /// another.
    external_metrics: AtomicBool,
    /// Bumped on every claim, so a retiring provider only hands the source back
    /// when it is still the current one (a reconfigured component replaces the
    /// old fiber and the new one may apply before the old one disposes).
    metrics_generation: AtomicU64,
    stop: Mutex<Option<Box<dyn FnOnce() + Send + Sync>>>,
}

impl Drop for HandleInner {
    fn drop(&mut self) {
        // Unloading the cluster component drops the last handle, which stops the
        // watch loop: temporal composability, at the level of a connection.
        if let Some(stop) = self.stop.lock().take() {
            stop();
        }
    }
}

/// The coeffect a cluster component provides. Views depend on this, never on the
/// transport: a demo cluster and a real one are interchangeable.
#[derive(Clone)]
pub struct ClusterHandle(Arc<HandleInner>);

impl ClusterHandle {
    pub fn new(info: ClusterInfo, store: Arc<Store>, stop: impl FnOnce() + Send + Sync + 'static) -> ClusterHandle {
        ClusterHandle(Arc::new(HandleInner {
            info: Mutex::new(info),
            store,
            status: Mutex::new(ConnectionStatus::default()),
            sync_modes: Mutex::new(HashMap::new()),
            status_rev: AtomicU64::new(0),
            client: Mutex::new(None),
            prometheus: Mutex::new(None),
            history: Mutex::new(MetricsHistory::default()),
            metric_history: Mutex::new(HashMap::new()),
            metrics: Mutex::new(crate::metrics::ProviderState::default()),
            metrics_discovery: Mutex::new(None),
            external_metrics: AtomicBool::new(false),
            metrics_generation: AtomicU64::new(0),
            stop: Mutex::new(Some(Box::new(stop))),
        }))
    }

    pub fn info(&self) -> ClusterInfo {
        self.0.info.lock().clone()
    }

    /// Fill in the server version once the first probe answered. Separate from
    /// `info` because it is the only field learned after the handle exists.
    pub fn set_version(&self, version: String) {
        self.0.info.lock().version = version;
        self.0.status_rev.fetch_add(1, Ordering::Relaxed);
    }

    pub fn store(&self) -> Arc<Store> {
        self.0.store.clone()
    }

    pub fn version(&self) -> u64 {
        self.0.store.version()
    }

    /// Give this handle a live client, which is what makes delete/scale/restart
    /// reach the API server instead of the local store.
    pub fn attach_client(&self, client: Arc<crate::client::KubeClient>) {
        *self.0.client.lock() = Some(client);
    }

    pub fn client(&self) -> Option<Arc<crate::client::KubeClient>> {
        self.0.client.lock().clone()
    }

    pub fn set_prometheus_client(&self, client: Option<Arc<crate::prometheus::PrometheusClient>>) {
        *self.0.prometheus.lock() = client;
    }

    pub fn prometheus_client(&self) -> Option<Arc<crate::prometheus::PrometheusClient>> {
        self.0.prometheus.lock().clone()
    }

    /// Record a usage sample for the sparklines.
    pub fn push_metric(&self, point: MetricPoint, available: bool) {
        let mut history = self.0.history.lock();
        history.available = available;
        history.points.push(point);
        if history.points.len() > MetricsHistory::CAPACITY {
            let excess = history.points.len() - MetricsHistory::CAPACITY;
            history.points.drain(0..excess);
        }
    }

    pub fn metrics_history(&self) -> MetricsHistory {
        self.0.history.lock().clone()
    }

    /// Record the samples the current provider just returned. One point per
    /// object every 30 seconds is enough for the chart ranges and keeps a
    /// twelve-hour window bounded.
    pub fn record_metric_samples(&self, samples: &[crate::metrics::MetricSample]) {
        let now = unix_now();
        let mut all = self.0.metric_history.lock();
        all.retain(|_, points| {
            points
                .back()
                .map(|point| now.saturating_sub(point.at) <= METRIC_HISTORY_SECONDS)
                .unwrap_or(false)
        });
        for sample in samples {
            let Some(resource) =
                self.0
                    .store
                    .get_by(sample.kind, sample.namespace.as_deref(), &sample.name)
            else {
                continue;
            };
            let points = all.entry(resource.uid.clone()).or_default();
            if points
                .back()
                .map(|point| now.saturating_sub(point.at) < METRIC_HISTORY_INTERVAL)
                .unwrap_or(false)
            {
                continue;
            }
            points.push_back(MetricHistoryPoint {
                at: now,
                cpu_millis: sample.cpu_millis,
                memory_mib: sample.memory_mib,
                rx_bps: sample.rx_bps.unwrap_or(-1),
                tx_bps: sample.tx_bps.unwrap_or(-1),
            });
            while points
                .front()
                .map(|point| now.saturating_sub(point.at) > METRIC_HISTORY_SECONDS)
                .unwrap_or(false)
            {
                points.pop_front();
            }
        }
    }

    /// Read the retained history for one object, oldest first.
    pub fn metric_history(&self, uid: &str) -> Vec<MetricHistoryPoint> {
        self.0
            .metric_history
            .lock()
            .get(uid)
            .map(|points| points.iter().copied().collect())
            .unwrap_or_default()
    }

    /// Demo mode mutates metrics inside the store rather than returning a
    /// sample list; scan the two metric-bearing kinds for the same history.
    pub fn record_store_metrics(&self) {
        let mut samples = Vec::new();
        for kind in ["Pod", "Node"] {
            for resource in self.0.store.list(kind, None) {
                let Some(cpu_millis) = crate::object::jint(&resource.raw, "metrics.cpu_millis")
                else {
                    continue;
                };
                samples.push(crate::metrics::MetricSample {
                    kind: if kind == "Pod" { "Pod" } else { "Node" },
                    namespace: resource.namespace.clone(),
                    name: resource.name.clone(),
                    cpu_millis,
                    memory_mib: crate::object::jint(&resource.raw, "metrics.memory_mib")
                        .unwrap_or(0),
                    rx_bps: crate::object::jint(&resource.raw, "metrics.network_rx_bps"),
                    tx_bps: crate::object::jint(&resource.raw, "metrics.network_tx_bps"),
                    containers: Vec::new(),
                });
            }
        }
        self.record_metric_samples(&samples);
    }

    /// Record a usage sample for the sparklines, labelled with whatever the
    /// current provider reported last round.
    pub fn record_usage_sample(&self) {
        let summary = self.0.store.summary();
        let percent = |used: i64, capacity: i64| {
            if capacity <= 0 {
                0.0
            } else {
                (used as f32 / capacity as f32) * 100.0
            }
        };
        let available = self.metrics_provider().available;
        self.push_metric(
            MetricPoint {
                cpu: percent(summary.cpu_used, summary.cpu_capacity),
                mem: percent(summary.mem_used, summary.mem_capacity),
            },
            available,
        );
    }

    pub fn metrics_provider(&self) -> crate::metrics::ProviderState {
        self.0.metrics.lock().clone()
    }

    pub fn metrics_discovery_error(&self) -> Option<String> {
        self.0.metrics_discovery.lock().clone()
    }

    pub fn set_metrics_discovery(&self, error: Option<String>) {
        let mut state = self.0.metrics_discovery.lock();
        if *state == error {
            return;
        }
        *state = error;
        drop(state);
        self.0.status_rev.fetch_add(1, Ordering::Relaxed);
    }

    /// Name the provider. Called every round, so the endpoint and the line of
    /// scope stay accurate even if the source was reconfigured in place.
    pub fn set_metrics_provider(&self, provider: crate::metrics::ProviderInfo) {
        let mut state = self.0.metrics.lock();
        state.provider = Some(provider);
        drop(state);
        self.0.status_rev.fetch_add(1, Ordering::Relaxed);
    }

    pub fn set_metrics_available(&self, available: bool) {
        let mut state = self.0.metrics.lock();
        if state.available != available {
            state.available = available;
            drop(state);
            self.0.status_rev.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn set_metrics_error(&self, error: Option<String>) {
        let mut state = self.0.metrics.lock();
        if state.error != error {
            state.error = error;
            drop(state);
            self.0.status_rev.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// An external provider component takes over; the cluster stops polling
    /// metrics.k8s.io, because two writers would race on the same fields.
    /// Returns the claim's generation, which the caller passes back on dispose.
    pub fn claim_external_metrics(&self) -> u64 {
        let generation = self.0.metrics_generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.0.external_metrics.store(true, Ordering::SeqCst);
        generation
    }

    /// Hand the source back, but only if this claim is still the current one.
    pub fn release_external_metrics(&self, generation: u64) {
        if self.0.metrics_generation.load(Ordering::SeqCst) != generation {
            return;
        }
        self.0.external_metrics.store(false, Ordering::SeqCst);
        self.0.prometheus.lock().take();
        let mut state = self.0.metrics.lock();
        state.provider = None;
        state.available = false;
        drop(state);
        self.0.status_rev.fetch_add(1, Ordering::Relaxed);
    }

    pub fn has_external_metrics(&self) -> bool {
        self.0.external_metrics.load(Ordering::Relaxed)
    }


    pub fn status(&self) -> ConnectionStatus {
        self.0.status.lock().clone()
    }

    /// Monotonic counter over status changes, cheap enough to poll at the
    /// window's 220 ms tick.
    pub fn status_rev(&self) -> u64 {
        self.0.status_rev.load(Ordering::Relaxed)
    }

    pub fn set_status(&self, status: ConnectionStatus) {
        *self.0.status.lock() = status;
        self.0.status_rev.fetch_add(1, Ordering::Relaxed);
    }

    /// Mark the connection as ready with `synced` objects.
    pub fn mark_connected(&self, synced: usize) {
        let mut status = self.0.status.lock();
        status.connected = true;
        status.synced = synced;
        status.error = None;
        drop(status);
        self.0.status_rev.fetch_add(1, Ordering::Relaxed);
    }

    /// Some kinds synced, one did not. The API is reachable and the workbench
    /// has usable data; calling that disconnected painted the dot red while a
    /// table full of objects sat behind it. Keep the reason for the status bar.
    pub fn mark_partial(&self, error: impl Into<String>, synced: usize) {
        let mut status = self.0.status.lock();
        status.connected = true;
        status.synced = synced;
        status.error = Some(error.into());
        drop(status);
        self.0.status_rev.fetch_add(1, Ordering::Relaxed);
    }

    /// Mark the connection as broken, keeping the reason.
    pub fn mark_failed(&self, error: impl Into<String>, synced: usize) {
        let mut status = self.0.status.lock();
        status.connected = false;
        status.synced = synced;
        status.error = Some(error.into());
        drop(status);
        self.0.status_rev.fetch_add(1, Ordering::Relaxed);
    }

    /// Record how one kind is currently kept in sync. A kind that falls back to
    /// polling stays in that mode until the component reloads: silently
    /// flipping back would make the status line lie about the active path.
    pub fn set_sync_mode(&self, kind: &str, mode: SyncMode) {
        {
            let mut modes = self.0.sync_modes.lock();
            modes.insert(kind.to_string(), mode);
            let watching = modes.values().filter(|m| **m == SyncMode::Watch).count();
            let polling = modes.len() - watching;
            let mut status = self.0.status.lock();
            status.sync = match (watching, polling) {
                (0, 0) => "initial sync".into(),
                (watching, 0) => format!("watch · {watching} kinds"),
                (0, polling) => format!("polling · {polling} kinds"),
                (watching, polling) => format!("watch {watching} · polling {polling}"),
            };
        }
        self.0.status_rev.fetch_add(1, Ordering::Relaxed);
    }

    pub fn sync_modes(&self) -> HashMap<String, SyncMode> {
        self.0.sync_modes.lock().clone()
    }

    pub fn shutdown(&self) {
        if let Some(stop) = self.0.stop.lock().take() {
            stop();
        }
    }
}


fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default()
}

#[cfg(test)]
mod metric_history_tests {
    use super::{ClusterHandle, ClusterInfo};
    use crate::metrics::MetricSample;
    use crate::object::Resource;
    use crate::store::Store;

    #[test]
    fn samples_are_recorded_per_uid_with_network_sentinel() {
        let store = Store::new();
        let value = serde_json::json!({
            "apiVersion": "v1",
            "kind": "Pod",
            "metadata": {"name": "api-0", "namespace": "demo", "uid": "uid-api-0"},
            "spec": {},
            "status": {}
        });
        store.upsert(Resource::parse("Pod", value).unwrap());
        let handle = ClusterHandle::new(ClusterInfo::demo(), store, || {});
        handle.record_metric_samples(&[MetricSample {
            kind: "Pod",
            namespace: Some("demo".into()),
            name: "api-0".into(),
            cpu_millis: 125,
            memory_mib: 64,
            rx_bps: None,
            tx_bps: None,
            containers: Vec::new(),
        }]);
        let points = handle.metric_history("uid-api-0");
        assert_eq!(points.len(), 1);
        assert_eq!(points[0].cpu_millis, 125);
        assert_eq!(points[0].memory_mib, 64);
        assert_eq!(points[0].rx_bps, -1);
    }
}

#[cfg(test)]
mod sync_mode_tests {
    use super::{ClusterHandle, ClusterInfo, SyncMode};
    use crate::store::Store;

    #[test]
    fn status_reports_watch_and_polling_honestly() {
        let handle = ClusterHandle::new(ClusterInfo::demo(), Store::new(), || {});
        handle.set_sync_mode("Pod", SyncMode::Watch);
        handle.set_sync_mode("Service", SyncMode::Watch);
        handle.set_sync_mode("Node", SyncMode::Polling);
        assert_eq!(handle.status().sync, "watch 2 · polling 1");
    }
}
