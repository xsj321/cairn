//! The panes.

pub mod catalog;
pub mod composition;
pub mod create;
pub mod declarative;
pub mod detail;
pub mod extensions;
pub mod helm;
pub mod logs;
pub mod markdown;
pub mod overview;
pub mod portforward;
pub mod resources;
pub mod settings;
pub mod assistant;
pub mod terminal;

use cairn_core::Context as CoreContext;
use cairn_kube::ClusterHandle;
use cairn_kube::object::{jarr, jstr};
use gpui_kit::{AnyView, App, AppContext as _, WeakEntity};

use crate::app::Cairn;
use crate::state::TabKind;

/// The host state a pane is allowed to use while it is being mounted.
///
/// `Cairn::open` builds a pane inside an `update` of the workbench entity, so
/// that entity is leased for the whole constructor; during startup it has not
/// even been inserted into the entity map yet. Reading a `WeakEntity<Cairn>`
/// from a constructor is therefore a double-lease panic, and a panic raised in
/// event dispatch aborts the process. The host injects its coeffects as owned
/// values instead: a pane declares what it needs and receives it at mount time.
#[derive(Clone, Default)]
pub struct PaneSeed {
    /// The cluster coeffect, if a cluster component is mounted.
    pub cluster: Option<ClusterHandle>,
    /// The active namespace filter, if one is set.
    pub namespace: Option<String>,
    /// A resource target (for example `pod/api`) a pane was opened with.
    pub target: Option<String>,
    /// Port-forward pane seeding: local and remote port, and whether to start
    /// immediately when opened from a listening-port row.
    pub forward_local: Option<u16>,
    pub forward_remote: Option<u16>,
    pub forward_auto_start: bool,
}

impl PaneSeed {
    /// A pane should only stream from a real API server. A demo cluster has no
    /// `pods/log` endpoint, so its logs are synthesised locally.
    pub fn is_live(&self) -> bool {
        self.cluster
            .as_ref()
            .map_or(false, |cluster| cluster.info().provider != "demo")
    }

    /// The container names of a pod, from the store the host handed down.
    pub fn pod_containers(&self, namespace: &str, pod: &str) -> Vec<String> {
        let Some(cluster) = self.cluster.as_ref() else {
            return Vec::new();
        };
        let Some(object) = cluster.store().get_by("Pod", Some(namespace), pod) else {
            return Vec::new();
        };
        container_names(&object.raw)
    }
}

/// Extract `spec.containers[].name` from a pod document. Malformed or partial
/// objects simply contribute no names.
fn container_names(raw: &serde_json::Value) -> Vec<String> {
    jarr(raw, "spec.containers")
        .iter()
        .filter_map(|container| jstr(container, "name").map(str::to_string))
        .collect()
}

/// Build the overview pane without a window. Session switching runs from
/// delayed callbacks that have no window at hand, and a session that was never
/// opened still needs its default landing pane.
pub fn overview(workbench: WeakEntity<Cairn>, core: CoreContext, cx: &mut App) -> AnyView {
    cx.new(|cx| overview::OverviewView::new(workbench, core, cx)).into()
}

/// Build the view entity for a pane. This is the only place that knows how a
/// [`TabKind`] becomes a widget tree. Constructors must not read the workbench
/// entity; everything they need at mount time arrives in [`PaneSeed`].
pub fn create(
    kind: &TabKind,
    seed: PaneSeed,
    workbench: WeakEntity<Cairn>,
    core: CoreContext,
    window: &mut gpui_kit::Window,
    cx: &mut App,
) -> AnyView {
    match kind {
        TabKind::Overview => cx
            .new(|cx| overview::OverviewView::new(workbench, core, cx))
            .into(),
        TabKind::Catalog => cx
            .new(|cx| catalog::CatalogView::new(workbench, core, cx))
            .into(),
        TabKind::Resources { kind, .. } => {
            let kind = *kind;
            cx.new(|cx| resources::ResourceListView::new(workbench, core, kind, cx))
                .into()
        }
        TabKind::Events => cx
            .new(|cx| resources::ResourceListView::new(workbench, core, "Event", cx))
            .into(),
        TabKind::Logs {
            namespace,
            pod,
            container,
        } => {
            let seed = seed.clone();
            cx.new(|cx| {
                logs::LogsView::new(
                    workbench,
                    core,
                    namespace.clone(),
                    pod.clone(),
                    container.clone(),
                    seed,
                    cx,
                )
            })
            .into()
        }
        TabKind::Helm => cx.new(|cx| helm::HelmView::new(workbench, core, cx)).into(),
        TabKind::Create => {
            let seed = seed.clone();
            cx.new(|cx| create::CreateView::new(workbench, core, window, seed, cx))
                .into()
        }
        TabKind::PortForwards => {
            let seed = seed.clone();
            cx.new(|cx| portforward::PortForwardView::new(workbench, core, seed, cx))
                .into()
        }
        TabKind::Composition => cx
            .new(|cx| composition::CompositionView::new(workbench, core, cx))
            .into(),
        TabKind::Extensions => cx
            .new(|cx| extensions::ExtensionsView::new(workbench, core, cx))
            .into(),
        TabKind::ExtensionPanel {
            extension,
            panel,
            renderer,
            ..
        } => match renderer.as_str() {
            // A renderer id is a host capability, not a vendor check: any
            // extension that declares `cairn.chat` gets this surface.
            "cairn.chat" => cx
                .new(|cx| assistant::AssistantView::new(workbench, core, cx))
                .into(),
            // `cairn.view` is the host's declarative interpreter: one surface
            // for every component that describes its panel as data.
            "cairn.view" => cx
                .new(|cx| {
                    declarative::DeclarativeView::new(
                        workbench,
                        core,
                        extension.clone(),
                        panel.clone(),
                    )
                })
                .into(),
            other => cx
                .new(|cx| {
                    extensions::UnsupportedPanelView::new(
                        extension.clone(),
                        panel.clone(),
                        other.to_string(),
                        cx,
                    )
                })
                .into(),
        },
        TabKind::Settings => cx
            .new(|cx| settings::SettingsView::new(workbench, core, cx))
            .into(),
        TabKind::Terminal { namespace, pod } => cx
            .new(|cx| {
                terminal::TerminalView::new(
                    workbench,
                    core,
                    namespace.clone(),
                    pod.clone(),
                    seed,
                    cx,
                )
            })
            .into(),
    }
}

#[cfg(test)]
mod tests {
    use super::{PaneSeed, container_names};
    use serde_json::json;

    #[test]
    fn a_pane_without_a_cluster_is_not_live_and_has_no_containers() {
        let seed = PaneSeed::default();
        assert!(!seed.is_live());
        assert!(seed.pod_containers("payments", "ledger-0").is_empty());
    }

    #[test]
    fn container_names_tolerate_partial_pod_documents() {
        assert_eq!(
            container_names(&json!({
                "spec": {
                    "containers": [
                        {"name": "ledger"},
                        {"image": "missing-name"},
                        {"name": "sidecar"}
                    ]
                }
            })),
            vec!["ledger".to_string(), "sidecar".to_string()]
        );
        assert!(container_names(&json!({"spec": {}})).is_empty());
    }
}
