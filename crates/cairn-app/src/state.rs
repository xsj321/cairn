//! Application state: the core context, the declarative configuration, the panes.
//!
//! This is where the paper meets the product. The cluster and the catalog are
//! fibers of the root context; every open pane is a fiber too, with `cluster` and
//! `catalog` declared as coeffects. Closing a pane retires its fiber, which
//! withdraws everything the pane installed. Disabling the cluster component
//! deactivates every pane at once, and re-enabling it brings them back — with no
//! restart, because nothing was ever torn down at the process level.
//!
//! Third-party components join the same configuration tree: `configured_entries`
//! appends the host's schema-ified cluster snapshot and every discovered
//! extension. Enabling or disabling one only flips that entry's `disabled` flag,
//! so `Loader::render` keeps every unrelated fiber where it is.

use std::sync::{Arc, OnceLock};

use cairn_core::loader::{Entry, Loader};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use std::collections::BTreeSet;

use cairn_core::{Component, ConfigValue, Context, Fiber, Runtime};
use cairn_ext::ExtensionSet;
use cairn_kube::cluster::ClusterHandle;
use cairn_kube::component::{ClusterConfig, ClusterSource};
use cairn_kube::object::Summary;
use cairn_kube::{catalog_component, cluster_component};
use gpui_kit::{AnyView, App};

use crate::port_forward::{self, Forward};

/// What a pane shows.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum TabKind {
    Overview,
    Catalog,
    Resources {
        kind: &'static str,
        namespace: Option<String>,
    },
    Logs {
        namespace: String,
        pod: String,
        container: Option<String>,
    },
    Terminal {
        namespace: String,
        pod: String,
    },
    /// Create one object from a YAML manifest (LIVE: POST, DEMO: store).
    Create,
    /// Local port forwards managed as fibers with a rollback effect.
    PortForwards,
    Events,
    Helm,
    Composition,
    Extensions,
    /// A panel contributed by an installed extension. The renderer is a host
    /// capability (`cairn.chat` today); the extension only declares it.
    ExtensionPanel {
        extension: String,
        panel: String,
        title: String,
        renderer: String,
    },
    Settings,
}

impl TabKind {
    /// Panes are identified by what they show, so opening the same thing twice
    /// focuses the existing pane instead of duplicating it.
    pub fn key(&self) -> String {
        match self {
            TabKind::Overview => "overview".into(),
            TabKind::Catalog => "catalog".into(),
            TabKind::Resources { kind, namespace } => {
                format!("res:{kind}:{}", namespace.clone().unwrap_or_default())
            }
            TabKind::Logs { namespace, pod, .. } => format!("logs:{namespace}:{pod}"),
            TabKind::Terminal { namespace, pod } => format!("term:{namespace}:{pod}"),
            TabKind::Create => "create".into(),
            TabKind::PortForwards => "port-forwards".into(),
            TabKind::Events => "events".into(),
            TabKind::Helm => "helm".into(),
            TabKind::Composition => "composition".into(),
            TabKind::Extensions => "extensions".into(),
            TabKind::ExtensionPanel {
                extension, panel, ..
            } => format!("extpanel:{extension}:{panel}"),
            TabKind::Settings => "settings".into(),
        }
    }

    /// Parse a pane spec such as `Pod`, `Pod:payments`, `logs:ns/pod`,
    /// `composition`, `catalog`, `settings`.
    pub fn parse(spec: &str) -> Option<TabKind> {
        let spec = spec.trim();
        match spec.to_ascii_lowercase().as_str() {
            "overview" | "cluster" => return Some(TabKind::Overview),
            "catalog" => return Some(TabKind::Catalog),
            "composition" => return Some(TabKind::Composition),
            "extensions" | "ext" => return Some(TabKind::Extensions),
            "ai" | "assistant" => {
                return Some(TabKind::ExtensionPanel {
                    extension: "cairn.ai.assistant".into(),
                    panel: "assistant".into(),
                    title: "AI Assistant".into(),
                    renderer: "cairn.chat".into(),
                });
            }
            "settings" => return Some(TabKind::Settings),
            "events" => return Some(TabKind::Events),
            "helm" => return Some(TabKind::Helm),
            "create" | "new" | "new resource" => return Some(TabKind::Create),
            "port-forward" | "portforwards" | "forwards" => {
                return Some(TabKind::PortForwards)
            }
            _ => {}
        }
        // `panel:<extension>/<panel-id>` opens a declarative extension panel
        // directly. Deep links and screenshot scripts need a way to name a
        // panel without going through the navigator, and the manifest remains
        // the only place the title and the view key are defined.
        if let Some(rest) = spec.strip_prefix("panel:") {
            let (extension, panel) = rest.split_once('/')?;
            return Some(TabKind::ExtensionPanel {
                extension: extension.to_string(),
                panel: panel.to_string(),
                title: panel.to_string(),
                renderer: cairn_ext::VIEW_RENDERER.to_string(),
            });
        }
        if let Some(rest) = spec.strip_prefix("logs:") {
            let (namespace, pod) = rest.split_once('/')?;
            return Some(TabKind::Logs {
                namespace: namespace.to_string(),
                pod: pod.to_string(),
                container: None,
            });
        }
        if let Some(rest) = spec.strip_prefix("term:") {
            let (namespace, pod) = rest.split_once('/')?;
            return Some(TabKind::Terminal {
                namespace: namespace.to_string(),
                pod: pod.to_string(),
            });
        }
        let (kind, namespace) = match spec.split_once(':') {
            Some((k, ns)) => (k, Some(ns.to_string())),
            None => (spec, None),
        };
        let canonical = crate::state::canonical_kind(kind)?;
        Some(TabKind::Resources {
            kind: canonical,
            namespace,
        })
    }

    pub fn title(&self) -> String {
        match self {
            TabKind::Overview => "Cluster".into(),
            TabKind::Catalog => "Catalog".into(),
            TabKind::Resources { kind, .. } => plural(kind),
            TabKind::Logs { pod, .. } => format!("Logs · {pod}"),
            TabKind::Terminal { pod, .. } => format!("Terminal · {}", short_pod(pod)),
            TabKind::Create => "Create resource".into(),
            TabKind::PortForwards => "Port forwards".into(),
            TabKind::Events => "Events".into(),
            TabKind::Helm => "Helm".into(),
            TabKind::Composition => "Composition".into(),
            TabKind::Extensions => "Extensions".into(),
            TabKind::ExtensionPanel { title, .. } => title.clone(),
            TabKind::Settings => "Settings".into(),
        }
    }
}

/// Map a kind name as typed by a human ("pods", "deploy", "svc") to the
/// canonical kind the store uses.
pub fn canonical_kind(input: &str) -> Option<&'static str> {
    let lower = input.trim().to_ascii_lowercase();
    let table: &[(&[&str], &'static str)] = &[
        (&["pod", "pods", "po"], "Pod"),
        (&["deployment", "deployments", "deploy"], "Deployment"),
        (&["statefulset", "statefulsets", "sts"], "StatefulSet"),
        (&["daemonset", "daemonsets", "ds"], "DaemonSet"),
        (&["replicaset", "replicasets", "rs"], "ReplicaSet"),
        (&["job", "jobs"], "Job"),
        (&["cronjob", "cronjobs", "cj"], "CronJob"),
        (&["service", "services", "svc"], "Service"),
        (&["ingress", "ingresses", "ing"], "Ingress"),
        (&["endpointslice", "endpointslices"], "EndpointSlice"),
        (&["configmap", "configmaps", "cm"], "ConfigMap"),
        (&["secret", "secrets"], "Secret"),
        (&["node", "nodes", "no"], "Node"),
        (&["namespace", "namespaces", "ns"], "Namespace"),
        (&["event", "events", "ev"], "Event"),
        (&["persistentvolumeclaim", "pvc", "pvcs"], "PersistentVolumeClaim"),
        (&["persistentvolume", "pv", "pvs"], "PersistentVolume"),
        (&["storageclass", "sc"], "StorageClass"),
        (&["serviceaccount", "sa"], "ServiceAccount"),
        (&["role", "roles"], "Role"),
        (&["clusterrole", "clusterroles"], "ClusterRole"),
        (&["rolebinding", "rolebindings"], "RoleBinding"),
        (&["horizontalpodautoscaler", "hpa"], "HorizontalPodAutoscaler"),
    ];
    table
        .iter()
        .find(|(aliases, _)| aliases.contains(&lower.as_str()))
        .map(|(_, kind)| *kind)
        .or_else(|| {
            cairn_kube::KINDS
                .iter()
                .find(|info| info.kind.eq_ignore_ascii_case(input.trim()))
                .map(|info| info.kind)
        })
}

/// Pod names carry two generated suffixes; the tab strip only needs the part a
/// human recognises.
fn short_pod(pod: &str) -> String {
    let mut parts = pod.split('-');
    match (parts.next(), parts.next()) {
        (Some(name), Some(_)) if pod.len() > 24 => format!("{name}-…"),
        _ => pod.to_string(),
    }
}

pub fn plural(kind: &str) -> String {
    match kind {
        "Pod" => "Pods".into(),
        "Deployment" => "Deployments".into(),
        "StatefulSet" => "Stateful Sets".into(),
        "DaemonSet" => "Daemon Sets".into(),
        "ReplicaSet" => "Replica Sets".into(),
        "Service" => "Services".into(),
        "Ingress" => "Ingresses".into(),
        "ConfigMap" => "Config Maps".into(),
        "Secret" => "Secrets".into(),
        "PersistentVolumeClaim" => "Persistent Volume Claims".into(),
        "PersistentVolume" => "Persistent Volumes".into(),
        "StorageClass" => "Storage Classes".into(),
        "ServiceAccount" => "Service Accounts".into(),
        "ClusterRole" => "Cluster Roles".into(),
        "RoleBinding" => "Role Bindings".into(),
        "Node" => "Nodes".into(),
        "Namespace" => "Namespaces".into(),
        "Event" => "Events".into(),
        "HorizontalPodAutoscaler" => "Horizontal Pod Autoscalers".into(),
        "CronJob" => "Cron Jobs".into(),
        other => format!("{other}s"),
    }
}

pub struct Tab {
    pub id: String,
    pub kind: TabKind,
    pub title: String,
    pub view: AnyView,
    /// The pane's fiber: retiring it is what "close" means.
    pub fiber: Option<Fiber>,
    pub pinned: bool,
}

pub struct Workspace {
    pub runtime: Arc<Runtime>,
    pub ctx: Context,
    pub loader: Loader,
    pub entries: Vec<Entry>,
    pub tabs: Vec<Tab>,
    pub active: Option<String>,
    pub cluster_source: ClusterSource,
    /// Set when the user disables the cluster component from the inspector.
    pub cluster_disabled: bool,
    /// The primary namespace for actions that need exactly one (Create, Helm,
    /// the assistant). Kept in step with `namespaces`: the first selected name,
    /// or `None` for all namespaces.
    pub namespace: Option<String>,
    /// Namespace filter for resource tables. Empty means all namespaces.
    pub namespaces: BTreeSet<String>,
    pub notifications: Vec<Notification>,
    /// Discovered third-party components and their enabled flags.
    pub extensions: ExtensionSet,
    /// Running port forwards, owned by the session rather than by one pane.
    /// Their fibers are loaded into this workspace's root context.
    pub port_forwards: Vec<Forward>,
    next_forward_id: u64,
}

#[derive(Clone)]
pub struct Notification {
    pub title: String,
    pub body: String,
    pub level: u8,
}

impl Workspace {
    /// Build the workbench around one cluster source. Startup decides which
    /// (see `Cairn::new`): a kubeconfig context when there is one, otherwise
    /// `ClusterSource::None` — a normal build never opens on a simulator.
    pub fn new(source: ClusterSource) -> Workspace {
        let runtime = Runtime::new();
        let ctx = Context::root(runtime.clone());
        let (factories, _) = cairn_ext::default_factories();
        // The AI assistant is a first-party component: it ships a real manifest
        // and is reconciled like any extension, but its code is compiled in
        // (P1). `load_default_with` lets the manifest on disk be validated while
        // the host's component is the one that actually loads.
        let extensions =
            ExtensionSet::load_default_with(&factories, cairn_ai::builtin_specs());
        let entries = configured_entries(
            &source,
            &extensions,
            crate::prefs::prometheus_url(),
            crate::prefs::prometheus_auto(),
        );
        let mut loader = Loader::new(ctx.clone());
        loader.render(&entries);

        let mut notifications = Vec::new();
        for error in &extensions.report.errors {
            eprintln!("cairn: extension: {error}");
            notifications.push(Notification {
                title: "Extension".into(),
                body: error.clone(),
                level: 2,
            });
        }

        Workspace {
            runtime,
            ctx,
            loader,
            entries,
            tabs: Vec::new(),
            active: None,
            cluster_source: source,
            cluster_disabled: false,
            namespace: None,
            namespaces: BTreeSet::new(),
            notifications,
            extensions,
            port_forwards: Vec::new(),
            next_forward_id: 1,
        }
    }

    pub fn cluster(&self) -> Option<ClusterHandle> {
        self.ctx
            .get::<ClusterHandle>("cluster")
            .map(|handle| (*handle).clone())
    }

    /// The error the cluster component failed with, if it failed.
    pub fn cluster_failure(&self) -> Option<String> {
        match self.loader.fiber("cluster").map(|fiber| fiber.state()) {
            Some(cairn_core::State::Failed(error)) => Some(error),
            _ => None,
        }
    }

    /// What to say when there is no cluster data. Two different situations
    /// look alike from the outside and must not share one sentence: nothing is
    /// configured at all, or a configured context has not produced data yet.
    pub fn disconnected_message(&self) -> (String, String) {
        match &self.cluster_source {
            ClusterSource::None => (
                "No cluster connected".to_string(),
                "Cairn uses your kubeconfig's current context. Point it at a cluster with \
                 `kubectl config use-context`, or pick one — including the simulated \
                 cluster — from the menu in the title bar."
                    .to_string(),
            ),
            source => {
                let status = self.connection_status().unwrap_or_default();
                if status.is_connecting() {
                    // A handle exists and the first pass is in flight: this is
                    // not a failure, and showing an error here would teach the
                    // operator to ignore the real one.
                    return (
                        format!("Connecting to {}", source.label()),
                        "The first request is on its way; the window stays responsive while it \
                         is answered."
                            .to_string(),
                    );
                }
                (
                    format!("Cannot reach {}", source.label()),
                    status
                        .error
                        .or_else(|| self.cluster_failure())
                        .unwrap_or_else(|| "the connection failed, and no reason was reported".into()),
                )
            }
        }
    }

    /// What the connection is doing: connected, syncing, or broken.
    /// Replace the namespace filter. Empty clears it (all namespaces). The
    /// primary namespace follows the first selected name so single-namespace
    /// actions still have a default.
    pub fn set_namespaces(&mut self, namespaces: BTreeSet<String>) {
        self.namespace = namespaces.iter().next().cloned();
        self.namespaces = namespaces;
    }

    pub fn namespace_filter(&self) -> Vec<String> {
        self.namespaces.iter().cloned().collect()
    }

    /// What the topbar says when several namespaces are selected.
    pub fn namespace_label(&self) -> String {
        match self.namespaces.len() {
            0 => "All namespaces".into(),
            1 => self.namespaces.iter().next().cloned().unwrap_or_default(),
            count => format!("{count} namespaces"),
        }
    }

    pub fn connection_status(&self) -> Option<cairn_kube::ConnectionStatus> {
        self.cluster().map(|handle| handle.status())
    }

    pub fn summary(&self) -> Option<Summary> {
        self.cluster().map(|c| c.store().summary())
    }

    /// The AI session binding, if the assistant component is loaded.
    pub fn ai(&self) -> Option<cairn_ai::AiHandle> {
        self.ctx
            .get::<cairn_ai::AiHandle>(cairn_ai::handle_key())
            .map(|handle| (*handle).clone())
    }

    /// Panels declared by installed extensions, host renderers resolved later.
    pub fn panels(&self) -> Vec<cairn_ext::PanelEntry> {
        self.extensions.panels()
    }

    pub fn store_version(&self) -> u64 {
        self.cluster().map(|c| c.version()).unwrap_or(0)
    }

    pub fn has_tab(&self, key: &str) -> Option<usize> {
        self.tabs.iter().position(|t| t.kind.key() == key)
    }

    pub fn active_tab(&self) -> Option<&Tab> {
        let active = self.active.as_ref()?;
        self.tabs.iter().find(|t| &t.id == active)
    }

    /// Switch the cluster component's configuration through the loader. Only
    /// the cluster entry's `config` changes; its fingerprint change rebuilds
    /// that one fiber and its dependents react, while every extension is kept.
    pub fn set_cluster_source(&mut self, source: ClusterSource) {
        // A tunnel addresses one cluster; switching away from it must stop the
        // child instead of leaving a forward to the previous cluster alive.
        self.stop_port_forwards();
        self.cluster_source = source.clone();
        self.cluster_disabled = false;
        if let Some(entry) = self.entries.iter_mut().find(|e| e.id == "cluster") {
            entry.config = ConfigValue::new(ClusterConfig {
                source: source.clone(),
            });
            entry.disabled = false;
        }
        self.loader.render(&self.entries);
        self.runtime.refresh_all();
    }

    /// Turn the cluster component off and on again — the inspector's demo of
    /// reactive coeffects, and a real administrative control.
    pub fn set_cluster_enabled(&mut self, enabled: bool) {
        if !enabled {
            // Disabling the cluster component deactivates its dependents; the
            // forward fibers would retire through their own inverse anyway, but
            // dropping the handles keeps the list from showing retired rows.
            self.stop_port_forwards();
        }
        self.cluster_disabled = !enabled;
        if let Some(entry) = self.entries.iter_mut().find(|e| e.id == "cluster") {
            entry.disabled = !enabled;
        }
        self.loader.render(&self.entries);
        self.runtime.refresh_all();
    }

    /// Enable or disable one third-party component. Flipping the flag in place
    /// keeps component identities stable, so the loader retires/rebuilds only
    /// that fiber and notifies only its dependents.
    pub fn set_extension_enabled(&mut self, name: &str, enabled: bool) -> bool {
        let id = format!("ext/{name}");
        if !self.extensions.set_enabled(name, enabled) {
            return false;
        }
        let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) else {
            return false;
        };
        entry.disabled = !enabled;
        self.loader.render(&self.entries);
        self.runtime.refresh_all();
        true
    }

    /// Start one local port forward as a component fiber in this workspace.
    ///
    /// This is the single entry point for every UI surface: the detail sidebar
    /// prompt, the Port forwards page and the Network menu all call it, so the
    /// same validation, the same fiber and the same inverse apply everywhere.
    pub fn start_port_forward(
        &mut self,
        namespace: &str,
        target: &str,
        local_port: u16,
        remote_port: u16,
        open_after: bool,
    ) -> Result<u64, String> {
        let cluster = self
            .cluster()
            .ok_or_else(|| "No cluster connection is active.".to_string())?;
        if cluster.client().is_none() {
            return Err(
                "Port forwarding needs a LIVE cluster with kubectl on PATH. The DEMO cluster has no real pod to forward to."
                    .into(),
            );
        }
        let namespace = namespace.trim();
        let target = target.trim();
        if namespace.is_empty() || target.is_empty() {
            return Err("Fill in the namespace and the target name.".into());
        }
        if !port_forward::validate_target(target) {
            return Err(
                "Target must be a pod name or TYPE/NAME (pod, service, deployment or replicaset)."
                    .into(),
            );
        }
        if local_port == 0 || remote_port == 0 {
            return Err("Ports must be numbers between 1 and 65535.".into());
        }
        if self.port_forwards.iter().any(|f| f.local_port == local_port) {
            return Err(format!("Local port {local_port} is already forwarded."));
        }
        if std::net::TcpListener::bind(("127.0.0.1", local_port)).is_err() {
            return Err(format!(
                "Local port {local_port} on 127.0.0.1 is already in use by another process."
            ));
        }
        let info = cluster.info();
        let (fiber, status) = port_forward::start_component(
            &self.ctx,
            &info.name,
            info.kubeconfig.as_deref(),
            namespace,
            target,
            local_port,
            remote_port,
        )?;
        let id = self.next_forward_id;
        self.next_forward_id += 1;
        self.port_forwards.push(port_forward::build_forward(
            id,
            namespace.to_string(),
            target.to_string(),
            local_port,
            remote_port,
            open_after,
            fiber,
            status,
        ));
        Ok(id)
    }

    /// Stop one forward without blocking the UI thread on the child process.
    pub fn stop_port_forward(&mut self, id: u64) -> bool {
        if let Some(index) = self.port_forwards.iter().position(|f| f.id == id) {
            let forward = self.port_forwards.remove(index);
            port_forward::retire_on_worker(forward);
            true
        } else {
            false
        }
    }

    /// Retire every forward in the background.
    pub fn stop_port_forwards(&mut self) {
        for forward in self.port_forwards.drain(..) {
            port_forward::retire_on_worker(forward);
        }
    }

    pub fn notify(&mut self, title: impl Into<String>, body: impl Into<String>, level: u8) {
        self.notifications.push(Notification {
            title: title.into(),
            body: body.into(),
            level,
        });
    }

    /// Tear a session down when it is closed. Panes are retired first, then the
    /// loader is rendered against an empty configuration (which unloads the
    /// cluster, catalog and every extension through their own inverses), and
    /// only then is the root context disposed. Nothing is left watching or
    /// polling a cluster nobody is looking at.
    pub fn shutdown(&mut self) {
        // Session teardown must not leave a kubectl child running, so the
        // forwards are retired to completion before the root context goes.
        for forward in self.port_forwards.drain(..) {
            port_forward::retire_now(forward);
        }
        for tab in self.tabs.drain(..) {
            if let Some(fiber) = tab.fiber {
                fiber.retire();
            }
        }
        self.loader.render(&[]);
        self.ctx.dispose();
    }
}

pub fn base_entries(
    source: &ClusterSource,
    prometheus_url: Option<String>,
    prometheus_auto: bool,
) -> Vec<Entry> {
    let url = prometheus_url.unwrap_or_default();
    // A context from a file: `kubectl port-forward` needs both halves. Auto
    // discovery is meaningless for the simulator, and a URL still wins.
    let (context, kubeconfig) = match source {
        ClusterSource::Kubeconfig { context, path, .. } => (
            context.clone(),
            if path.trim().is_empty() {
                None
            } else {
                Some(path.clone())
            },
        ),
        _ => (String::new(), None),
    };
    let live = matches!(source, ClusterSource::Kubeconfig { .. });
    let explicit = !url.trim().is_empty();
    let mut prometheus = Entry::new(
        "prometheus",
        prometheus_component(),
        ConfigValue::new(PrometheusConfig {
            url: url.clone(),
            auto: prometheus_auto,
            token: std::env::var("CAIRN_PROMETHEUS_TOKEN").ok(),
            context,
            kubeconfig,
        }),
    );
    // The component stays in the configuration (so the inspector can show it)
    // but is only loaded when it has something to do.
    prometheus.disabled = !explicit && !(prometheus_auto && live);
    vec![
        Entry::new(
            "cluster",
            cluster_component(),
            ConfigValue::new(ClusterConfig {
                source: source.clone(),
            }),
        ),
        Entry::new("catalog", catalog_component(), ()),
        prometheus,
    ]
}

#[derive(Clone, Debug)]
pub struct PrometheusConfig {
    /// Explicit endpoint. When non-empty it wins over discovery.
    pub url: String,
    /// Look for a Prometheus service and forward it with `kubectl`.
    pub auto: bool,
    pub token: Option<String>,
    /// Context and file for the `kubectl` child. Empty context means the
    /// source was not a kubeconfig and discovery cannot run.
    pub context: String,
    pub kubeconfig: Option<String>,
}

static PROMETHEUS: OnceLock<Component> = OnceLock::new();

/// Sleep in small steps so a disposed component does not wait out a retry
/// interval. Returns true when it is time to stop.
fn wait_or_stop(stop: &AtomicBool, duration: Duration) -> bool {
    let deadline = std::time::Instant::now() + duration;
    while std::time::Instant::now() < deadline {
        if stop.load(Ordering::Relaxed) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

fn report_metrics_error(handle: &cairn_kube::ClusterHandle, last: &mut Option<String>, error: String) {
    handle.set_metrics_available(false);
    handle.set_metrics_error(Some(error.clone()));
    if last.as_deref() != Some(error.as_str()) {
        crate::startup::note(format!("metrics provider: {error}"));
        *last = Some(error);
    }
}

/// The first external metrics provider: an ordinary component that injects the
/// cluster and publishes the same numbers the built-in source does.
///
/// With an explicit URL it polls that endpoint. Without one, it discovers a
/// Prometheus service and owns a `kubectl port-forward` child for the lifetime
/// of the fiber; the child is killed when the fiber is disposed, not leaked.
/// Discovery failure leaves metrics-server in charge and reports why — it never
/// claims a provider that is not answering.
fn prometheus_component() -> Component {
    PROMETHEUS
        .get_or_init(|| {
            Component::builder("cairn.prometheus/metrics@1")
                .inject(["cluster"])
                .apply(|ctx, config| {
                    let Some(cfg) = config.with::<PrometheusConfig, _>(Clone::clone) else {
                        return Err("prometheus: invalid component configuration".into());
                    };
                    let explicit = !cfg.url.trim().is_empty();
                    let auto = cfg.auto && !cfg.context.is_empty();
                    if !explicit && !auto {
                        return Err("prometheus: no endpoint configured and discovery is off".into());
                    }
                    let cluster = ctx
                        .resolve::<cairn_kube::ClusterHandle>("cluster")
                        .map_err(|error| error.to_string())?;

                    let stop = Arc::new(AtomicBool::new(false));
                    let thread_stop = stop.clone();
                    let handle = cluster.clone();
                    let spawned = if explicit {
                        let handle = (*cluster).clone();
                        let client = Arc::new(cairn_kube::prometheus::PrometheusClient::new(
                            &cfg.url,
                            cfg.token.clone(),
                        )?);
                        let info = cairn_kube::metrics::ProviderInfo {
                            name: "Prometheus".into(),
                            endpoint: Some(client.endpoint().to_string()),
                            detail: "pod usage · nodes summed from pods".into(),
                        };
                        let generation = cluster.claim_external_metrics();
                        cluster.set_metrics_provider(info.clone());
                        let _ = ctx.set(
                            cairn_kube::metrics::PROVIDER_KEY,
                            cairn_kube::metrics::ProviderBinding {
                                name: info.name.clone(),
                                endpoint: info.endpoint.clone(),
                            },
                        );
                        std::thread::Builder::new()
                            .name("cairn-prometheus".into())
                            .spawn(move || {
                                run_poller(handle, client, thread_stop, generation, true);
                            })
                    } else {
                        // Discovery publishes no binding until it has an
                        // endpoint; `ClusterHandle::metrics_provider` is the
                        // authoritative state either way.
                        let handle = (*cluster).clone();
                        let config = cfg.clone();
                        std::thread::Builder::new()
                            .name("cairn-prometheus-discover".into())
                            .spawn(move || {
                                run_discovery(handle, config, thread_stop);
                            })
                    };
                    let thread = match spawned {
                        Ok(thread) => thread,
                        Err(error) => {
                            cluster.release_external_metrics(u64::MAX);
                            return Err(format!("prometheus: cannot start the poll thread: {error}").into());
                        }
                    };

                    let cleanup_cluster = cluster.clone();
                    let _ = ctx.effect(move |scope| {
                        scope.on_dispose(move || {
                            stop.store(true, Ordering::Relaxed);
                            let _ = thread.join();
                            // A claim is released inside the thread; this is a
                            // second, idempotent release for the explicit path.
                            cleanup_cluster.release_external_metrics(u64::MAX);
                        });
                    });
                    Ok(())
                })
                .build()
        })
        .clone()
}

/// Poll a fixed endpoint. Shared with the discovered path once it is ready.
fn run_poller(
    handle: cairn_kube::ClusterHandle,
    client: Arc<cairn_kube::prometheus::PrometheusClient>,
    stop: Arc<AtomicBool>,
    generation: u64,
    claims: bool,
) {
    handle.set_prometheus_client(Some(client.clone()));
    let mut last_error: Option<String> = None;
    let mut interval = Duration::from_secs(2);
    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        match client.pod_samples() {
            Ok(pods) => {
                let nodes = cairn_kube::prometheus::node_samples(&handle.store(), &pods);
                let mut samples = pods;
                samples.extend(nodes);
                let applied = handle.store().apply_metrics(&samples);
                handle.record_metric_samples(&samples);
                handle.set_metrics_available(applied > 0);
                handle.set_metrics_error(None);
                last_error = None;
                interval = if applied > 0 {
                    Duration::from_secs(15)
                } else {
                    Duration::from_secs(1)
                };
            }
            Err(error) => {
                report_metrics_error(&handle, &mut last_error, error);
                interval = Duration::from_secs(15);
            }
        }
        handle.record_usage_sample();
        if wait_or_stop(&stop, interval) {
            break;
        }
    }
    if claims {
        handle.release_external_metrics(generation);
    }
}

/// Discover, forward, verify, then poll. If the forward dies or the endpoint
/// stops answering, release the claim so metrics-server takes over again and
/// start over after a pause.
fn run_discovery(
    handle: cairn_kube::ClusterHandle,
    config: PrometheusConfig,
    stop: Arc<AtomicBool>,
) {
    let mut last_error: Option<String> = None;
    loop {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let Some(client) = handle.client() else {
            // The component is applied as soon as the cluster fiber publishes
            // its handle, which is before the connection attempt finishes.
            // Absence here is "not yet", not a provider failure.
            if wait_or_stop(&stop, Duration::from_secs(2)) {
                return;
            }
            continue;
        };
        let found = match cairn_kube::prometheus::discover(&client) {
            Ok(found) => found,
            Err(error) => {
                handle.set_metrics_discovery(Some(error.clone()));
                report_metrics_error(&handle, &mut last_error, error);
                if wait_or_stop(&stop, Duration::from_secs(20)) {
                    return;
                }
                continue;
            }
        };
        let mut forward = match cairn_kube::prometheus::LocalForward::start(
            config.kubeconfig.as_deref(),
            &config.context,
            &found.namespace,
            &found.name,
            found.port,
        ) {
            Ok(forward) => forward,
            Err(error) => {
                handle.set_metrics_discovery(Some(error.clone()));
                report_metrics_error(&handle, &mut last_error, error);
                if wait_or_stop(&stop, Duration::from_secs(20)) {
                    return;
                }
                continue;
            }
        };
        let prometheus = match cairn_kube::prometheus::PrometheusClient::new(
            &forward.url(),
            config.token.clone(),
        ) {
            Ok(client) => Arc::new(client),
            Err(error) => {
                handle.set_metrics_discovery(Some(error.clone()));
                report_metrics_error(&handle, &mut last_error, error);
                if wait_or_stop(&stop, Duration::from_secs(20)) {
                    return;
                }
                continue;
            }
        };
        if let Err(error) = forward.wait_ready(&prometheus, Duration::from_secs(12)) {
            handle.set_metrics_discovery(Some(error.clone()));
            report_metrics_error(&handle, &mut last_error, error);
            if wait_or_stop(&stop, Duration::from_secs(20)) {
                return;
            }
            continue;
        }

        let endpoint = format!("{}/{}", found.namespace, found.name);
        let info = cairn_kube::metrics::ProviderInfo {
            name: "Prometheus (discovered)".into(),
            endpoint: Some(endpoint.clone()),
            detail: format!(
                "{} · forwarded to 127.0.0.1:{}",
                found.evidence, forward.local_port
            ),
        };
        let generation = handle.claim_external_metrics();
        handle.set_prometheus_client(Some(prometheus.clone()));
        handle.set_metrics_provider(info);
        handle.set_metrics_available(true);
        handle.set_metrics_error(None);
        handle.set_metrics_discovery(None);
        last_error = None;
        crate::startup::note(format!(
            "metrics provider: discovered Prometheus at {endpoint} ({})",
            found.evidence
        ));
        let mut interval = Duration::from_secs(2);
        loop {
            if stop.load(Ordering::Relaxed) {
                handle.release_external_metrics(generation);
                return;
            }
            if !forward.is_alive() {
                let error = "discovered Prometheus port-forward exited".to_string();
                handle.set_metrics_discovery(Some(error.clone()));
                report_metrics_error(&handle, &mut last_error, error);
                break;
            }
            match prometheus.pod_samples() {
                Ok(pods) => {
                    let nodes = cairn_kube::prometheus::node_samples(&handle.store(), &pods);
                    let mut samples = pods;
                    samples.extend(nodes);
                    let applied = handle.store().apply_metrics(&samples);
                    handle.record_metric_samples(&samples);
                    handle.set_metrics_available(applied > 0);
                    handle.set_metrics_error(None);
                    last_error = None;
                    interval = if applied > 0 {
                        Duration::from_secs(15)
                    } else {
                        Duration::from_secs(1)
                    };
                }
                Err(error) => {
                    report_metrics_error(&handle, &mut last_error, error);
                    interval = Duration::from_secs(15);
                }
            }
            handle.record_usage_sample();
            if wait_or_stop(&stop, interval) {
                handle.release_external_metrics(generation);
                return;
            }
        }
        handle.release_external_metrics(generation);
        if wait_or_stop(&stop, Duration::from_secs(5)) {
            return;
        }
    }
}

impl Workspace {
    /// Reconfigure the Prometheus provider in place. Only its entry changes, so
    /// the cluster and every extension keep their identity.
    pub fn set_prometheus_settings(&mut self, url: Option<String>, auto: bool) {
        crate::prefs::set_prometheus_url(url.clone());
        crate::prefs::set_prometheus_auto(auto);
        let url = url.unwrap_or_default();
        let live = matches!(self.cluster_source, ClusterSource::Kubeconfig { .. });
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.id == "prometheus") {
            let (context, kubeconfig) = match &self.cluster_source {
                ClusterSource::Kubeconfig { context, path, .. } => (
                    context.clone(),
                    if path.trim().is_empty() {
                        None
                    } else {
                        Some(path.clone())
                    },
                ),
                _ => (String::new(), None),
            };
            entry.config = ConfigValue::new(PrometheusConfig {
                url: url.clone(),
                auto,
                token: std::env::var("CAIRN_PROMETHEUS_TOKEN").ok(),
                context,
                kubeconfig,
            });
            entry.disabled = url.trim().is_empty() && !(auto && live);
            self.loader.render(&self.entries);
            self.runtime.refresh_all();
        }
    }
}

static HOST_SNAPSHOT: OnceLock<Component> = OnceLock::new();

/// The host publishes its own capability through the *same* schema protocol a
/// third-party component uses. It is an ordinary component that injects
/// `cluster`; there is no privileged host API and no special extension point.
fn host_snapshot_component() -> Component {
    HOST_SNAPSHOT
        .get_or_init(|| {
            Component::builder("host:cluster-snapshot")
                .inject(["cluster"])
                .apply(|ctx, _| {
                    let cluster = ctx
                        .resolve::<ClusterHandle>("cluster")
                        .map_err(|e| e.to_string())?;
                    let objects = cluster.store().list_all().len();
                    let connected = cluster.status().connected;
                    let key = cairn_ext::intern_key(cairn_ext::HOST_SNAPSHOT_KEY);
                    let _ = ctx.set(
                        key,
                        cairn_ext::HostBinding::new(
                            key,
                            cairn_ext::HOST_SNAPSHOT_SCHEMA,
                            serde_json::json!({
                                "objects": objects,
                                "connected": connected,
                            }),
                            "cairn.host",
                        ),
                    );
                    Ok(())
                })
                .build()
        })
        .clone()
}

/// The full declarative configuration: built-in components, the host's
/// schema-ified snapshot, and every discovered extension.
pub fn configured_entries(
    source: &ClusterSource,
    extensions: &ExtensionSet,
    prometheus_url: Option<String>,
    prometheus_auto: bool,
) -> Vec<Entry> {
    let mut entries = base_entries(source, prometheus_url, prometheus_auto);
    entries.push(Entry::new("host", host_snapshot_component(), ()));
    entries.extend(extensions.entries());
    entries
}

/// A pane of the workbench, as a component: it declares what it needs and
/// installs a marker binding, so the inspector can show it and the runtime can
/// deactivate it when the cluster goes away.
pub fn pane_component() -> cairn_core::Component {
    use cairn_core::Component;
    Component::builder("ui:pane")
        .inject(["cluster", "catalog"])
        .apply(|ctx, config| {
            let id = config
                .with::<PaneConfig, _>(|c| c.id.clone())
                .unwrap_or_default();
            // Each pane isolates the key, so panes never contend for one
            // binding: two panes are two independent realm symbols (§3.2.3).
            let _ = ctx.isolate("ui/pane").set("ui/pane", PaneMarker { id });
            Ok(())
        })
        .build()
}

#[derive(Clone, Debug)]
pub struct PaneConfig {
    pub id: String,
}

#[derive(Clone)]
pub struct PaneMarker {
    pub id: String,
}

/// Create the pane fiber for a tab. Called by the workbench after the view entity
/// exists.
pub fn mount_pane(workspace: &Workspace, id: &str) -> Option<Fiber> {
    if workspace.ctx.get::<ClusterHandle>("cluster").is_none() {
        // Still instantiate: the fiber waits at its L-Begin until the cluster is
        // provided, which is exactly the behaviour we want to demonstrate.
    }
    Some(workspace.ctx.use_component(
        pane_component(),
        ConfigValue::new(PaneConfig { id: id.to_string() }),
    ))
}

pub fn app_context(_cx: &mut App) {}
