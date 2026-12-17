//! The detail drawer: everything about one object, without leaving the list.
use cairn_ui::theme::px;

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use cairn_core::Context as CoreContext;
use cairn_kube::metrics::{parse_cpu_millis, parse_memory_mib};
use cairn_kube::cluster::MetricHistoryPoint;
use cairn_kube::object::{
    Resource, format_cpu, format_cpu_usage, format_mem, format_rate, jarr, jbool, jint, jstr,
    now_secs, parse_rfc3339,
};
use cairn_ui::theme::{FONT_MONO, RADIUS, palette};
use cairn_ui::widget::{
    TextBox, badge, begin_text_selection, copy_button, dot, empty, icon, icon_button, kv, kv_mono,
    section_title, segmented, selectable_text,
};
use cairn_ui::widget::code::yaml_view;
use gpui_kit::base::{Scrollbar, ScrollbarMode, TextSelectionHandle};
use gpui_kit::component::chart::LineChart;
use gpui_kit::component::input::{Editor, EditorState};
use gpui_kit::{
    AnyElement, App, ClipboardItem, Entity, MouseButton, Render, ScrollHandle, SharedString,
    UniformListScrollHandle, WeakEntity, Window, div, prelude::*, relative,
};
use gpui_kit::assets::IconName;

use crate::app::Cairn;
use crate::state::TabKind;

#[derive(Clone, Copy, PartialEq, Eq)]
enum PendingAction {
    Delete,
    Rollback,
}

fn resource_fingerprint(resource: &Resource) -> String {
    serde_json::to_string(resource.raw.as_ref()).unwrap_or_default()
}

/// Keep the button busy until the store reflects the action. The store is the
/// shared state the workbench and every pane read, so it is also the signal
/// that a delete or rollout has actually landed.
fn watch_pending_action(
    weak: WeakEntity<DetailView>,
    action: PendingAction,
    uid: String,
    before: String,
    cx: &mut App,
) {
    cx.spawn(async move |cx| {
        for _ in 0..20 {
            cx.background_executor()
                .timer(Duration::from_millis(500))
                .await;
            let complete = weak
                .update(cx, |this, cx| {
                    if this.uid != uid {
                        this.clear_pending_action(action, cx);
                        return true;
                    }
                    let Some(cluster) = this
                        .workbench
                        .upgrade()
                        .and_then(|workbench| workbench.read(cx).cluster())
                    else {
                        return false;
                    };
                    let current = cluster.store().get(&uid);
                    let complete = match action {
                        PendingAction::Delete => current.is_none(),
                        PendingAction::Rollback => current
                            .map(|resource| resource_fingerprint(&resource) != before)
                            .unwrap_or(false),
                    };
                    if complete {
                        this.clear_pending_action(action, cx);
                        if action == PendingAction::Delete {
                            let _ = this.workbench.update(cx, |workbench, cx| {
                                workbench.select(None, cx);
                            });
                        }
                    }
                    complete
                })
                .unwrap_or(false);
            if complete {
                return;
            }
        }
        let _ = weak.update(cx, |this, cx| {
            this.clear_pending_action(action, cx);
            let _ = this.workbench.update(cx, |workbench, cx| {
                workbench.toast("Action is still applying; check the resource list", 2, cx);
            });
        });
    })
    .detach();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum MetricKind {
    Cpu,
    Mem,
    Rx,
    Tx,
}

impl MetricKind {
    fn index(self) -> usize {
        match self {
            MetricKind::Cpu => 0,
            MetricKind::Mem => 1,
            MetricKind::Rx => 2,
            MetricKind::Tx => 3,
        }
    }

    fn label(self) -> &'static str {
        match self {
            MetricKind::Cpu => "CPU",
            MetricKind::Mem => "Memory",
            MetricKind::Rx => "Net In",
            MetricKind::Tx => "Net Out",
        }
    }

    fn value(self, point: &MetricHistoryPoint) -> Option<f32> {
        match self {
            MetricKind::Cpu => Some(point.cpu_millis as f32),
            MetricKind::Mem => Some(point.memory_mib as f32),
            MetricKind::Rx => (point.rx_bps >= 0).then_some(point.rx_bps as f32),
            MetricKind::Tx => (point.tx_bps >= 0).then_some(point.tx_bps as f32),
        }
    }

    fn format(self, value: f64) -> String {
        match self {
            MetricKind::Cpu => format_cpu_usage(value as i64),
            MetricKind::Mem => format_mem(value as i64),
            MetricKind::Rx | MetricKind::Tx => format_rate(value as i64),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum ChartRange {
    M30,
    H1,
    H3,
    H8,
    H12,
}

impl ChartRange {
    const ALL: [ChartRange; 5] = [
        ChartRange::M30,
        ChartRange::H1,
        ChartRange::H3,
        ChartRange::H8,
        ChartRange::H12,
    ];

    fn label(self) -> &'static str {
        match self {
            ChartRange::M30 => "30m",
            ChartRange::H1 => "1h",
            ChartRange::H3 => "3h",
            ChartRange::H8 => "8h",
            ChartRange::H12 => "12h",
        }
    }

    fn seconds(self) -> u64 {
        match self {
            ChartRange::M30 => 30 * 60,
            ChartRange::H1 => 60 * 60,
            ChartRange::H3 => 3 * 60 * 60,
            ChartRange::H8 => 8 * 60 * 60,
            ChartRange::H12 => 12 * 60 * 60,
        }
    }

    fn index(self) -> usize {
        Self::ALL.iter().position(|range| *range == self).unwrap_or(1)
    }

    /// Target spacing for a Prometheus range query: about sixty points across
    /// the selected interval, so a 12h chart is not denser than a 30m one.
    fn step_seconds(self) -> u64 {
        (self.seconds() / 60).max(15)
    }
}

/// One expandable chart. `Metric` is the Pod/Node totals chart; `Container`
/// gives each container row its own CPU and memory chart so two containers in
/// the same Pod do not share expansion or range state.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum ChartSlot {
    Metric(MetricKind),
    Container { container: String, kind: MetricKind },
}

type ExpandHandler = std::rc::Rc<dyn Fn(ChartSlot, &mut Window, &mut App)>;
type RangeHandler = std::rc::Rc<dyn Fn(ChartSlot, ChartRange, &mut App)>;

struct ChartOverlay<'a> {
    label: &'a str,
    color: gpui_kit::Rgba,
    value: i64,
}

struct MetricChartData<'a> {
    kind: MetricKind,
    slot: ChartSlot,
    id: String,
    points: &'a [(u64, f32)],
    ceiling: i64,
    overlays: &'a [ChartOverlay<'a>],
    expanded: bool,
    range: ChartRange,
    on_expand: ExpandHandler,
    on_range: RangeHandler,
}

pub struct DetailView {
    workbench: WeakEntity<Cairn>,
    #[allow(dead_code)]
    core: CoreContext,
    uid: String,
    tab: usize,
    /// Armed by the first Delete click, spent by the second.
    confirm_delete: bool,
    /// A destructive or rollout action is on screen until the store shows the
    /// resulting object state (or the action fails).
    pending_action: Option<PendingAction>,
    /// Expanded charts, keyed by chart slot. Totals and every container CPU/
    /// memory card expand independently.
    expanded_charts: HashSet<ChartSlot>,
    /// Each chart keeps its own selected range.
    chart_ranges: HashMap<ChartSlot, ChartRange>,
    /// Prometheus history fetched for `(chart slot, range)`. Absence falls
    /// back to the live in-memory samples.
    prom_chart_points: HashMap<(ChartSlot, ChartRange), Vec<(u64, f32)>>,
    prom_chart_loading: HashSet<(ChartSlot, ChartRange)>,
    chart_ticker_running: bool,
    editing: bool,
    edit_state: Option<Entity<EditorState>>,
    edit_error: Option<String>,
    applying: bool,
    /// Secret values stay masked until the operator asks for them.
    secret_revealed: bool,
    /// Shared by every selectable text run in the drawer, so a drag can span
    /// labels and values and Ctrl+C copies the selected slice.
    text_selection: TextSelectionHandle,
    scroll: ScrollHandle,
    events_scroll: ScrollHandle,
    yaml_scroll: UniformListScrollHandle,
    /// Latest usage per pod/container key; the drawer keeps a small window so
    /// each container can show a sparkline even though the metrics API is a
    /// point-in-time sample.
    usage_history: HashMap<String, VecDeque<(i64, i64)>>,
    last_usage: HashMap<String, (i64, i64)>,
    last_sample_at: HashMap<String, Instant>,
    /// Inline port-forward prompt; present while the operator is choosing a
    /// local port, and cleared once the forward has been started.
    forward_prompt: Option<ForwardPrompt>,
    forward_error: Option<String>,
    forward_ticker_running: bool,
}

struct ForwardPrompt {
    namespace: String,
    target: String,
    remote_port: u16,
    local_port: Entity<TextBox>,
    open_after: bool,
}

struct ContainerInfo {
    name: String,
    init: bool,
    default: bool,
    image: String,
    image_pull: String,
    ready: bool,
    restarts: i64,
    state: String,
    state_detail: Option<String>,
    last_state: Option<String>,
    ports: Vec<String>,
    mounts: Vec<String>,
    probes: Vec<&'static str>,
    command: Option<String>,
    requests_cpu: i64,
    requests_mem: i64,
    limits_cpu: i64,
    limits_mem: i64,
    usage_cpu: i64,
    usage_mem: i64,
}

impl DetailView {
    pub fn new(
        workbench: WeakEntity<Cairn>,
        core: CoreContext,
        uid: String,
        _cx: &mut gpui_kit::Context<Self>,
    ) -> DetailView {
        DetailView {
            workbench,
            core,
            uid,
            tab: 0,
            confirm_delete: false,
            pending_action: None,
            // Debug hook: open a CPU chart for screenshots without a click.
            expanded_charts: match std::env::var("CAIRN_METRICS").ok().as_deref() {
                Some("cpu") => HashSet::from([ChartSlot::Metric(MetricKind::Cpu)]),
                Some(value) if value.starts_with("container:") => HashSet::from([ChartSlot::Container {
                    container: value.trim_start_matches("container:").to_string(),
                    kind: MetricKind::Cpu,
                }]),
                _ => HashSet::new(),
            },
            chart_ranges: HashMap::new(),
            prom_chart_points: HashMap::new(),
            prom_chart_loading: HashSet::new(),
            chart_ticker_running: false,
            editing: false,
            edit_state: None,
            edit_error: None,
            applying: false,
            secret_revealed: false,
            text_selection: TextSelectionHandle::new("", _cx),
            scroll: ScrollHandle::new(),
            events_scroll: ScrollHandle::new(),
            yaml_scroll: UniformListScrollHandle::new(),
            usage_history: HashMap::new(),
            last_usage: HashMap::new(),
            last_sample_at: HashMap::new(),
            forward_prompt: None,
            forward_error: None,
            forward_ticker_running: false,
        }
    }

    /// Refresh the inline prompt and active-forward rows while anything they
    /// show can change underneath the drawer.
    fn ensure_forward_ticker(&mut self, cx: &mut gpui_kit::Context<Self>) {
        if self.forward_ticker_running {
            return;
        }
        self.forward_ticker_running = true;
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
                let alive = weak
                    .update(cx, |this, cx| {
                        if this.forward_prompt.is_some() || this.resource_has_forwards(cx) {
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        })
        .detach();
    }

    fn resource_has_forwards(&self, cx: &App) -> bool {
        let Some((resource, _)) = self.resource(cx) else {
            return false;
        };
        let namespace = resource.namespace.clone().unwrap_or_default();
        match self.workbench.upgrade() {
            Some(workbench) => workbench
                .read(cx)
                .workspace
                .port_forwards
                .iter()
                .any(|forward| forward_matches(&forward.target, &resource.name)
                    && forward.namespace == namespace),
            None => false,
        }
    }

    fn open_forward_prompt(
        &mut self,
        target: String,
        namespace: String,
        remote_port: u16,
        cx: &mut gpui_kit::Context<Self>,
    ) {
        let local_default = crate::port_forward::free_local_port()
            .unwrap_or(remote_port)
            .to_string();
        let local_port = cx.new(|cx| {
            let mut input = TextBox::new("local-port", cx);
            input.set_text(local_default, cx);
            input
        });
        self.forward_prompt = Some(ForwardPrompt {
            namespace,
            target,
            remote_port,
            local_port,
            open_after: true,
        });
        self.forward_error = None;
        self.ensure_forward_ticker(cx);
        cx.notify();
    }

    fn cancel_forward_prompt(&mut self, cx: &mut gpui_kit::Context<Self>) {
        self.forward_prompt = None;
        self.forward_error = None;
        cx.notify();
    }

    fn confirm_forward(&mut self, cx: &mut gpui_kit::Context<Self>) {
        let Some(prompt) = self.forward_prompt.as_ref() else {
            return;
        };
        let local_text = prompt.local_port.read(cx).text().trim().to_string();
        let local_port = match crate::port_forward::parse_port(&local_text, "Local port") {
            Ok(port) => port,
            Err(error) => {
                self.forward_error = Some(error);
                cx.notify();
                return;
            }
        };
        let namespace = prompt.namespace.clone();
        let target = prompt.target.clone();
        let remote_port = prompt.remote_port;
        let open_after = prompt.open_after;
        let result = match self.workbench.upgrade() {
            Some(workbench) => workbench.update(cx, |cairn, _| {
                cairn
                    .workspace
                    .start_port_forward(&namespace, &target, local_port, remote_port, open_after)
            }),
            None => Err("the workbench is gone".to_string()),
        };
        match result {
            Ok(_) => {
                self.forward_prompt = None;
                self.forward_error = None;
            }
            Err(error) => self.forward_error = Some(error),
        }
        cx.notify();
    }

    /// The object this drawer is showing. The AI panel attaches it as context.
    pub fn uid(&self) -> &str {
        &self.uid
    }

    fn resource(&self, cx: &App) -> Option<(Resource, cairn_kube::ClusterHandle)> {        let wb = self.workbench.upgrade()?;
        let cluster = wb.read(cx).cluster()?;
        let resource = cluster.store().get(&self.uid)?;
        Some((resource, cluster))
    }

    fn begin_edit(
        &mut self,
        yaml: String,
        window: &mut Window,
        cx: &mut gpui_kit::Context<Self>,
    ) {
        let state = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("yaml")
                .default_value(yaml)
        });
        self.edit_state = Some(state);
        self.editing = true;
        self.edit_error = None;
        self.applying = false;
        self.tab = 1;
        cx.notify();
    }

    fn cancel_edit(&mut self, cx: &mut gpui_kit::Context<Self>) {
        self.editing = false;
        self.edit_state = None;
        self.edit_error = None;
        self.applying = false;
        cx.notify();
    }

    fn yaml_editor(&self, cx: &mut gpui_kit::Context<Self>) -> AnyElement {
        let p = palette(cx);
        let Some(state) = self.edit_state.clone() else {
            return div().into_any_element();
        };
        let live = self
            .resource(cx)
            .and_then(|(_, cluster)| cluster.client())
            .is_some();
        let notice = if live {
            "Editing YAML · Apply sends a PUT to the API server (cannot be undone)"
        } else {
            "Editing YAML · DEMO: Apply only changes the local simulator"
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .px(px(10.0))
                    .py(px(5.0))
                    .border_b_1()
                    .border_color(p.border)
                    .child(icon(IconName::FilePen, 12.0, p.warning))
                    .child(
                        div()
                            .text_size(px(10.0))
                            .text_color(p.text_muted)
                            .child(notice),
                    )
                    .child(div().flex_1())
                    .child(action_button(
                        "cancel-yaml-edit",
                        IconName::X,
                        "Cancel",
                        p.text_faint,
                        cx.listener(|this, _, _, cx| this.cancel_edit(cx)),
                    ))
                    .child(action_button(
                        "apply-yaml-edit",
                        IconName::Save,
                        if self.applying { "Applying…" } else { "Apply" },
                        if self.applying { p.text_faint } else { p.success },
                        cx.listener(|this, _, _, cx| this.apply_edit(cx)),
                    )),
            )
            .when_some(self.edit_error.clone(), |el, error| {
                el.child(
                    div()
                        .px(px(10.0))
                        .py(px(4.0))
                        .text_size(px(9.5))
                        .text_color(p.danger)
                        .bg(p.danger.opacity(0.12))
                        .child(error),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .m(px(6.0))
                    .rounded(px(RADIUS))
                    .border_1()
                    .border_color(p.border)
                    .bg(p.panel)
                    .child(
                        Editor::new(&state)
                            .appearance(false)
                            .bordered(false)
                            .h(relative(1.0)),
                    ),
            )
            .into_any_element()
    }

    fn apply_edit(&mut self, cx: &mut gpui_kit::Context<Self>) {
        if self.applying {
            return;
        }
        let Some(state) = self.edit_state.clone() else {
            return;
        };
        let text = state.read(cx).value().to_string();
        let document: serde_json::Value = match parse_manifest(&text) {
            Ok(document) => document,
            Err(error) => {
                self.edit_error = Some(error);
                cx.notify();
                return;
            }
        };
        let Some((resource, cluster)) = self.resource(cx) else {
            self.edit_error = Some("The object is no longer in the store.".into());
            cx.notify();
            return;
        };
        let doc_kind = jstr(&document, "kind").unwrap_or("");
        if doc_kind != resource.kind {
            self.edit_error = Some("Changing the resource kind is not supported here.".into());
            cx.notify();
            return;
        }
        let kind = resource.kind;
        let name = jstr(&document, "metadata.name").unwrap_or("");
        if name != resource.name {
            self.edit_error = Some("Renaming an object is not supported by Apply.".into());
            cx.notify();
            return;
        }
        let Some(path) = live_path(&resource) else {
            self.edit_error = Some("No API path is known for this kind.".into());
            cx.notify();
            return;
        };

        self.applying = true;
        self.edit_error = None;
        let store = cluster.store();
        let workbench = self.workbench.clone();
        if let Some(client) = cluster.client() {
            let weak = cx.entity().downgrade();
            let document_for_request = document.clone();
            cx.spawn(async move |_, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        client.replace(&path, &document_for_request)
                    })
                    .await;
                let _ = weak.update(cx, |this, cx| {
                    this.applying = false;
                    match result {
                        Ok(value) => {
                            if let Some(parsed) = Resource::parse(&kind, value) {
                                store.upsert(parsed);
                            }
                            this.editing = false;
                            this.edit_state = None;
                            this.edit_error = None;
                            this.tab = 0;
                            let _ = workbench.update(cx, |wb, cx| {
                                wb.toast("YAML applied", 1, cx);
                            });
                        }
                        Err(error) => {
                            this.edit_error = Some(format!("Apply failed: {error}"));
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        } else {
            match Resource::parse(&kind, document) {
                Some(parsed) => {
                    store.upsert(parsed);
                    self.editing = false;
                    self.edit_state = None;
                    self.applying = false;
                    self.tab = 0;
                    let _ = workbench.update(cx, |wb, cx| {
                        wb.toast("YAML applied to the simulator", 1, cx);
                    });
                }
                None => {
                    self.applying = false;
                    self.edit_error = Some("The simulator rejected this manifest.".into());
                }
            }
            cx.notify();
        }
    }

    fn close(&self, cx: &mut gpui_kit::Context<Self>) {
        let _ = self.workbench.update(cx, |wb, cx| wb.select(None, cx));
    }
}


/// Normalize the common editor artifacts that YAML itself rejects, then
/// accept both JSON-compatible YAML and YAML-native scalars. A manifest is a
/// single object; extra documents after `---` are not silently applied.
fn parse_manifest(text: &str) -> Result<serde_json::Value, String> {
    let normalized = text.strip_prefix('\u{feff}').unwrap_or(text).replace("\r\n", "\n");
    let mut lines = Vec::new();
    let mut started = false;
    for line in normalized.lines() {
        let trimmed = line.trim_end();
        if trimmed == "---" {
            if started {
                break;
            }
            started = true;
            continue;
        }
        if started && trimmed == "..." {
            break;
        }
        let indent = line.len() - line.trim_start_matches('\t').len();
        if indent > 0 {
            lines.push(format!("{}{}", "  ".repeat(indent), &line[indent..]));
        } else {
            lines.push(line.to_string());
        }
    }
    let document = lines.join("\n");
    let value = match serde_yaml::from_str::<serde_json::Value>(&document) {
        Ok(value) => value,
        Err(_) => match serde_yaml::from_str::<serde_yaml::Value>(&document) {
            Ok(value) => yaml_to_json(value).ok_or_else(|| {
                "YAML contains a value that cannot be sent to the API server.".to_string()
            })?,
            Err(error) => return Err(format!("YAML parse error: {error}")),
        },
    };
    if !value.is_object() {
        return Err("YAML must contain a single object at the top level.".into());
    }
    Ok(value)
}

fn yaml_to_json(value: serde_yaml::Value) -> Option<serde_json::Value> {
    use serde_json::json;
    Some(match value {
        serde_yaml::Value::Null => serde_json::Value::Null,
        serde_yaml::Value::Bool(flag) => json!(flag),
        serde_yaml::Value::Number(number) => {
            if let Some(number) = number.as_i64() {
                json!(number)
            } else if let Some(number) = number.as_u64() {
                json!(number)
            } else if let Some(number) = number.as_f64() {
                json!(number)
            } else {
                return None;
            }
        }
        serde_yaml::Value::String(text) => json!(text),
        serde_yaml::Value::Sequence(items) => {
            serde_json::Value::Array(items.into_iter().map(yaml_to_json).collect::<Option<Vec<_>>>()?)
        }
        serde_yaml::Value::Mapping(mapping) => {
            let mut object = serde_json::Map::new();
            for (key, value) in mapping {
                let key = match key {
                    serde_yaml::Value::String(text) => text,
                    other => serde_yaml::to_string(&other).ok()?.trim().to_string(),
                };
                object.insert(key, yaml_to_json(value)?);
            }
            serde_json::Value::Object(object)
        }
        serde_yaml::Value::Tagged(tagged) => yaml_to_json(tagged.value)?,
    })
}

/// The drawer; the workbench embeds this beside the content.
pub fn panel(entity: Entity<DetailView>, cx: &App) -> impl IntoElement {
    let p = palette(cx);
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .h_full()
        .bg(p.panel)
        .border_l_1()
        .border_color(p.border)
        .child(entity)
}

impl Render for DetailView {
    fn render(&mut self, _window: &mut Window, cx: &mut gpui_kit::Context<Self>) -> AnyElement {
        let p = palette(cx);
        let _selection = begin_text_selection(self.text_selection.clone());
        let Some((resource, cluster)) = self.resource(cx) else {
            return div()
                .flex()
                .flex_col()
                .flex_1()
                .child(empty(
                    IconName::Info,
                    "Object is gone",
                    "It was deleted, or the cluster connection dropped",
                ))
                .into_any_element();
        };

        let severity = resource.severity();
        let status = resource.status();
        let status_color = p.severity(severity);
        let namespace = resource.namespace.clone();
        let weak = self.workbench.clone();

        let header = div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .px(px(12.0))
            .py(px(10.0))
            .border_b_1()
            .border_color(p.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(icon(kind_icon(&resource), 15.0, p.accent))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(12.5))
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child(selectable_text(
                                "detail-name",
                                resource.name.clone(),
                                12.5,
                                p.text,
                                false,
                                gpui_kit::FontWeight::SEMIBOLD,
                            )),
                    )
                    .child(copy_button(
                        format!("copy-resource-name-{}", resource.uid),
                        resource.name.clone(),
                        p.text_faint,
                    ))
                    .child(icon_button(
                        "close-detail",
                        IconName::X,
                        "Close",
                        p.text_faint,
                        cx.listener(|this, _, _, cx| this.close(cx)),
                    )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(dot(status_color, 7.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(p.text_muted)
                            .child(selectable_text(
                                "detail-kind",
                                format!("{} · {}", resource.kind, status),
                                11.0,
                                p.text_muted,
                                false,
                                gpui_kit::FontWeight::NORMAL,
                            )),
                    )
                    .when_some(namespace.clone(), |el, ns| el.child(badge(ns, p.cyan, None)))
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_size(px(10.0))
                            .font_family(FONT_MONO)
                            .text_color(p.text_faint)
                            .child(selectable_text(
                                "detail-age",
                                format!("{} old", resource.age()),
                                10.0,
                                p.text_faint,
                                true,
                                gpui_kit::FontWeight::NORMAL,
                            )),
                    ),
            )
            .child(self.actions(&resource, &cluster, cx));

        let body: AnyElement = match self.tab {
            1 => {
                if self.editing {
                    self.yaml_editor(cx)
                } else {
                    // A bare `flex_1` div is not a flex container: the list
                    // inside it had no height to fill and the YAML tab rendered
                    // as an empty panel.
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .child(yaml_view(
                            cx,
                            &resource.yaml(),
                            self.yaml_scroll.clone(),
                            Some(self.text_selection.clone()),
                        ))
                        .into_any_element()
                }
            }
            2 => self.events(&resource, &cluster, cx),
            _ => self.details(&resource, &cluster, cx),
        };

        let forward_panel = self.forward_panel(cx);
        let tabs = segmented(
            cx,
            &[("Details", "details"), ("YAML", "yaml"), ("Events", "events")],
            self.tab,
            std::rc::Rc::new(cx.listener(|this, index: &usize, _, cx| {
                this.tab = *index;
                cx.notify();
            })),
        );

        let _ = weak;
        div()
            .flex()
            .flex_col()
            .size_full()
            .child(header)
            .when_some(forward_panel, |el, panel| el.child(panel))
            .child(div().px(px(12.0)).py(px(8.0)).child(tabs))
            .child(body)
            .into_any_element()
    }
}

impl DetailView {
    fn toggle_metric_chart(&mut self, slot: ChartSlot, cx: &mut gpui_kit::Context<Self>) {
        let opened = if self.expanded_charts.contains(&slot) {
            self.expanded_charts.remove(&slot);
            false
        } else {
            self.expanded_charts.insert(slot.clone());
            true
        };
        if !self.expanded_charts.is_empty() {
            self.ensure_chart_ticker(cx);
        }
        if opened {
            let kind = match &slot {
                ChartSlot::Metric(kind) | ChartSlot::Container { kind, .. } => *kind,
            };
            let range = self.chart_range(&slot);
            self.request_chart_history(slot, kind, range, cx);
        }
        cx.notify();
    }

    fn set_chart_range(
        &mut self,
        slot: ChartSlot,
        range: ChartRange,
        cx: &mut gpui_kit::Context<Self>,
    ) {
        let current = self.chart_ranges.get(&slot).copied().unwrap_or(ChartRange::H1);
        if current != range {
            self.chart_ranges.insert(slot.clone(), range);
            let kind = match &slot {
                ChartSlot::Metric(kind) | ChartSlot::Container { kind, .. } => *kind,
            };
            self.request_chart_history(slot, kind, range, cx);
            cx.notify();
        }
    }

    fn chart_range(&self, slot: &ChartSlot) -> ChartRange {
        self.chart_ranges
            .get(slot)
            .copied()
            .unwrap_or(ChartRange::H1)
    }

    /// Query Prometheus for this one chart's new interval. The result is cached
    /// by chart and range; without a Prometheus client the drawer keeps using
    /// its live in-memory samples unchanged.
    fn request_chart_history(
        &mut self,
        slot: ChartSlot,
        kind: MetricKind,
        range: ChartRange,
        cx: &mut gpui_kit::Context<Self>,
    ) {
        let key = (slot.clone(), range);
        if self.prom_chart_points.contains_key(&key) || self.prom_chart_loading.contains(&key) {
            return;
        }
        let Some((resource, cluster)) = self.resource(cx) else {
            return;
        };
        let is_node = resource.kind == "Node";
        if resource.kind != "Pod" && !is_node {
            return;
        }
        let namespace = resource.namespace.clone().unwrap_or_default();
        if !is_node && namespace.is_empty() {
            return;
        }
        let Some(prometheus) = cluster.prometheus_client() else {
            return;
        };
        let pod = resource.name.clone();
        let node_store = is_node.then(|| cluster.store());
        let end = now_secs().max(0) as u64;
        let start = end.saturating_sub(range.seconds());
        let step = range.step_seconds();
        self.prom_chart_loading.insert(key.clone());
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let slot_for_query = slot.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    match &slot_for_query {
                        ChartSlot::Metric(_) if is_node => {
                            match node_store.as_deref() {
                                Some(store) => {
                                    prometheus.node_history(store, &pod, start, end, step)
                                }
                                None => Err("node history requires a cluster store".into()),
                            }
                        }
                        ChartSlot::Metric(_) => {
                            prometheus.pod_history(&namespace, &pod, start, end, step)
                        }
                        ChartSlot::Container { container, .. } => prometheus.container_history(
                            &namespace, &pod, container, start, end, step,
                        ),
                    }
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                this.prom_chart_loading.remove(&key);
                if let Ok(history) = result {
                    let points = pod_history_points(kind, &history);
                    this.prom_chart_points.insert(key.clone(), points);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Points for a total (Pod/Node) chart, preferring Prometheus history for
    /// its own slot whenever it has been fetched.
    fn chart_points(
        &self,
        slot: &ChartSlot,
        live: Vec<(u64, f32)>,
    ) -> Vec<(u64, f32)> {
        let key = (slot.clone(), self.chart_range(slot));
        self.prom_chart_points
            .get(&key)
            .cloned()
            .unwrap_or(live)
    }

    fn container_chart_card(
        &self,
        p: &cairn_ui::theme::Palette,
        container: &ContainerInfo,
        on_expand: &ExpandHandler,
        on_range: &RangeHandler,
    ) -> AnyElement {
        let key = format!("{}/{}", self.uid, container.name);
        let cpu_series = self.series(&key, 0);
        let mem_series = self.series(&key, 1);
        let cpu_slot = ChartSlot::Container {
            container: container.name.clone(),
            kind: MetricKind::Cpu,
        };
        let mem_slot = ChartSlot::Container {
            container: container.name.clone(),
            kind: MetricKind::Mem,
        };
        let cpu_points = self.chart_points(&cpu_slot, live_series_points(&cpu_series));
        let mem_points = self.chart_points(&mem_slot, live_series_points(&mem_series));
        let cpu_overlays: Vec<ChartOverlay> = [
            ("requests", p.orange, container.requests_cpu),
            ("limits", p.danger, container.limits_cpu),
        ]
        .into_iter()
        .filter(|(_, _, value)| *value > 0)
        .map(|(label, color, value)| ChartOverlay {
            label,
            color,
            value,
        })
        .collect();
        let mem_overlays: Vec<ChartOverlay> = [
            ("requests", p.orange, container.requests_mem),
            ("limits", p.danger, container.limits_mem),
        ]
        .into_iter()
        .filter(|(_, _, value)| *value > 0)
        .map(|(label, color, value)| ChartOverlay {
            label,
            color,
            value,
        })
        .collect();
        let cpu_chart = MetricChartData {
            kind: MetricKind::Cpu,
            slot: cpu_slot.clone(),
            id: format!("container-cpu-{}-{}", self.uid, container.name),
            points: &cpu_points,
            ceiling: container.limits_cpu.max(container.requests_cpu),
            overlays: &cpu_overlays,
            expanded: self.expanded_charts.contains(&cpu_slot),
            range: self.chart_range(&cpu_slot),
            on_expand: on_expand.clone(),
            on_range: on_range.clone(),
        };
        let mem_chart = MetricChartData {
            kind: MetricKind::Mem,
            slot: mem_slot.clone(),
            id: format!("container-mem-{}-{}", self.uid, container.name),
            points: &mem_points,
            ceiling: container.limits_mem.max(container.requests_mem),
            overlays: &mem_overlays,
            expanded: self.expanded_charts.contains(&mem_slot),
            range: self.chart_range(&mem_slot),
            on_expand: on_expand.clone(),
            on_range: on_range.clone(),
        };
        container_card(
            p,
            container,
            &cpu_series,
            &mem_series,
            &cpu_chart,
            &mem_chart,
        )
    }

    fn ensure_chart_ticker(&mut self, cx: &mut gpui_kit::Context<Self>) {
        if self.chart_ticker_running {
            return;
        }
        self.chart_ticker_running = true;
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(30))
                    .await;
                let alive = weak
                    .update(cx, |this, cx| {
                        this.chart_ticker_running = !this.expanded_charts.is_empty();
                        if this.chart_ticker_running {
                            cx.notify();
                        }
                        this.chart_ticker_running
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        })
        .detach();
    }

    fn set_pending_action(&mut self, action: PendingAction, cx: &mut gpui_kit::Context<Self>) {
        self.pending_action = Some(action);
        cx.notify();
    }

    fn clear_pending_action(&mut self, action: PendingAction, cx: &mut gpui_kit::Context<Self>) {
        if self.pending_action == Some(action) {
            self.pending_action = None;
            cx.notify();
        }
    }

    fn actions(
        &self,
        resource: &Resource,
        cluster: &cairn_kube::ClusterHandle,
        cx: &mut gpui_kit::Context<Self>,
    ) -> AnyElement {
        let p = palette(cx);
        let weak_delete = self.workbench.clone();
        let detail_entity = cx.entity().downgrade();
        let detail_forward = cx.entity();
        let delete_entity = detail_entity.clone();
        let rollback_entity = detail_entity.clone();
        let store_delete = cluster.store();
        let delete_client = cluster.client();
        let delete_uid = resource.uid.clone();
        let delete_path = live_path(resource);
        let delete_name = resource.name.clone();
        let confirm_pending = self.confirm_delete;
        let delete_busy = self.pending_action == Some(PendingAction::Delete);
        let rollback_busy = self.pending_action == Some(PendingAction::Rollback);
        let rollback_before = resource_fingerprint(resource);
        let edit_yaml = resource.yaml();
        let detail_edit = detail_entity.clone();

        let weak_scale = self.workbench.clone();
        let store_scale = cluster.store();
        let scale_client = cluster.client();
        let scale_uid = resource.uid.clone();
        let scale_path = live_path(resource).map(|path| scale_path(&path));
        let scalable = matches!(
            resource.kind,
            "Deployment" | "StatefulSet" | "ReplicaSet"
        );

        let weak_restart = self.workbench.clone();
        let store_restart = cluster.store();
        let restart_client = cluster.client();
        let restart_uid = resource.uid.clone();
        let restart_path = live_path(resource);
        let restartable = matches!(
            resource.kind,
            "Deployment" | "StatefulSet" | "DaemonSet"
        );

        // A Deployment's history is the ReplicaSets the controller kept. The
        // plan is decided here, from the store, so the click only carries it out:
        // the drawer never guesses what "previous" means.
        let rollback_plan = if resource.kind == "Deployment" {
            let history = cluster
                .store()
                .list("ReplicaSet", resource.namespace.as_deref());
            cairn_kube::rollout::previous_revision(resource, &history).map(|target| {
                (
                    target.revision,
                    // LIVE: PUT the restored object.
                    cairn_kube::rollout::rollback_body(resource, &target),
                    // DEMO: the same object, with the revision moved forward.
                    cairn_kube::rollout::simulated_rollback(resource, &target),
                )
            })
        } else {
            None
        };
        let weak_rollback = self.workbench.clone();
        let store_rollback = cluster.store();
        let rollback_client = cluster.client();
        let rollback_uid = resource.uid.clone();
        let rollback_path = live_path(resource);

        // Re-running work: a Job is copied, a CronJob's jobTemplate is run once.
        // Both are new objects, because a Job's pod template is immutable.
        let rerun = match resource.kind {
            "Job" | "CronJob" => {
                let namespace = resource.namespace.clone();
                let name = cairn_kube::rollout::unique_job_name(&resource.name, &|candidate| {
                    cluster
                        .store()
                        .get_by("Job", namespace.as_deref(), candidate)
                        .is_some()
                });
                let body = if resource.kind == "CronJob" {
                    cairn_kube::rollout::job_from_cronjob(resource, &name)
                } else {
                    cairn_kube::rollout::job_from_job(resource, &name)
                };
                body.map(|body| (name, body))
            }
            _ => None,
        };
        let weak_rerun = self.workbench.clone();
        let store_rerun = cluster.store();
        let rerun_client = cluster.client();
        let rerun_collection = cairn_kube::api::api_for("Job")
            .map(|api| api.path(resource.namespace.as_deref()));

        // A CronJob's only reversible switch is `spec.suspend`: it stops future
        // runs without touching the schedule or the history.
        let suspendable = resource.kind == "CronJob";
        let suspended = jbool(&resource.raw, "spec.suspend").unwrap_or(false);
        let weak_suspend = self.workbench.clone();
        let store_suspend = cluster.store();
        let suspend_client = cluster.client();
        let suspend_uid = resource.uid.clone();
        let suspend_path = live_path(resource);

        let weak_logs = self.workbench.clone();
        let pod_namespace = resource.namespace.clone().unwrap_or_default();
        let pod_name = resource.name.clone();
        let is_pod = resource.kind == "Pod";
        let is_service = resource.kind == "Service";

        div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(action_button(
                "edit-yaml",
                IconName::Pencil,
                "Edit",
                p.text_muted,
                move |_, window, cx| {
                    let yaml = edit_yaml.clone();
                    let _ = detail_edit.update(cx, |this, cx| {
                        this.begin_edit(yaml, window, cx);
                    });
                },
            ))
            .child(action_button(
                "delete",
                IconName::Trash,
                if delete_busy {
                    "Deleting…"
                } else if confirm_pending {
                    "Confirm"
                } else {
                    "Delete"
                },
                if delete_busy { p.text_faint } else { p.danger },
                move |_, window, cx| {
                    if delete_busy {
                        return;
                    }
                    // Two clicks: a destructive action that reaches a real API
                    // server should not be one mis-click away.
                    let armed = delete_entity
                        .update(cx, |this, cx| {
                            let was = this.confirm_delete;
                            this.confirm_delete = !was;
                            cx.notify();
                            was
                        })
                        .unwrap_or(false);
                    if !armed {
                        return;
                    }
                    let _ = delete_entity.update(cx, |this, cx| {
                        this.confirm_delete = false;
                        this.set_pending_action(PendingAction::Delete, cx);
                    });
                    let action_entity = delete_entity.clone();
                    let remove_store = store_delete.clone();
                    let remove_uid = delete_uid.clone();
                    if let (Some(client), Some(path)) = (delete_client.clone(), delete_path.clone()) {
                        let weak = weak_delete.clone();
                        let name = delete_name.clone();
                        let _ = weak_delete.update(cx, |_, cx| {
                            cx.spawn(async move |workbench, cx| {
                                let result = cx
                                    .background_executor()
                                    .spawn(async move { client.delete(&path) })
                                    .await;
                                let _ = workbench.update(cx, |this, cx| {
                                    match result {
                                        Ok(()) => {
                                            remove_store.remove(&remove_uid);
                                            this.toast(format!("deleted {name}"), 1, cx);
                                            watch_pending_action(
                                                action_entity.clone(),
                                                PendingAction::Delete,
                                                remove_uid.clone(),
                                                String::new(),
                                                cx,
                                            );
                                        }
                                        Err(error) => {
                                            let _ = action_entity.update(cx, |this, cx| {
                                                this.clear_pending_action(PendingAction::Delete, cx)
                                            });
                                            this.toast(format!("delete failed: {error}"), 2, cx)
                                        }
                                    }
                                });
                            })
                            .detach();
                        });
                    } else {
                        store_delete.remove(&delete_uid);
                        let _ = weak_delete.update(cx, |this, cx| {
                            this.toast("Object deleted from the simulator", 1, cx);
                            watch_pending_action(
                                delete_entity.clone(),
                                PendingAction::Delete,
                                delete_uid.clone(),
                                String::new(),
                                cx,
                            );
                        });
                    }
                    let _ = window;
                },
            ))
            .when(scalable, |el| {
                el.child(action_button(
                    "scale",
                    IconName::Plus,
                    "Scale +1",
                    p.text_muted,
                    move |_, _, cx| {
                        let target = store_scale
                            .get(&scale_uid)
                            .and_then(|resource| jint(&resource.raw, "spec.replicas"))
                            .unwrap_or(1)
                            + 1;
                        if let (Some(client), Some(path)) =
                            (scale_client.clone(), scale_path.clone())
                        {
                            let weak = weak_scale.clone();
                            let _ = weak_scale.update(cx, |_, cx| {
                                cx.spawn(async move |workbench, cx| {
                                    let patch = serde_json::json!({"spec": {"replicas": target}});
                                    let result = cx
                                        .background_executor()
                                        .spawn(async move { client.merge_patch(&path, &patch) })
                                        .await;
                                    let _ = workbench.update(cx, |this, cx| match result {
                                        Ok(_) => this.toast(format!("scaled to {target}"), 1, cx),
                                        Err(error) => {
                                            this.toast(format!("scale failed: {error}"), 2, cx)
                                        }
                                    });
                                })
                                .detach();
                            });
                        } else if let Some(resource) = store_scale.get(&scale_uid) {
                            let mut value = resource.raw.as_ref().clone();
                            value["spec"]["replicas"] = serde_json::json!(target);
                            value["status"]["replicas"] = serde_json::json!(target);
                            value["status"]["readyReplicas"] = serde_json::json!(target);
                            value["status"]["availableReplicas"] = serde_json::json!(target);
                            if let Some(next) = Resource::parse(resource.kind, value) {
                                store_scale.upsert(next);
                            }
                            let _ = weak_scale.update(cx, |_, cx| cx.notify());
                        }
                    },
                ))
            })
            .when(restartable, |el| {
                el.child(action_button(
                    "restart",
                    IconName::RefreshCw,
                    "Restart",
                    p.warning,
                    move |_, _, cx| {
                        let now = cairn_kube::object::rfc3339_now();
                        if let (Some(client), Some(path)) =
                            (restart_client.clone(), restart_path.clone())
                        {
                            let weak = weak_restart.clone();
                            let _ = weak_restart.update(cx, |_, cx| {
                                cx.spawn(async move |workbench, cx| {
                                    let mut template = serde_json::Map::new();
                                    let mut annotations = serde_json::Map::new();
                                    annotations.insert(
                                        "kubectl.kubernetes.io/restartedAt".to_string(),
                                        serde_json::json!(now),
                                    );
                                    template.insert(
                                        "metadata".to_string(),
                                        serde_json::json!({"annotations": annotations}),
                                    );
                                    let patch = serde_json::json!({
                                        "spec": {"template": template}
                                    });
                                    let result = cx
                                        .background_executor()
                                        .spawn(async move { client.merge_patch(&path, &patch) })
                                        .await;
                                    let _ = workbench.update(cx, |this, cx| match result {
                                        Ok(_) => this.toast("rollout restarted", 1, cx),
                                        Err(error) => {
                                            this.toast(format!("restart failed: {error}"), 2, cx)
                                        }
                                    });
                                })
                                .detach();
                            });
                        } else if let Some(resource) = store_restart.get(&restart_uid) {
                            let mut value = resource.raw.as_ref().clone();
                            value["spec"]["template"]["metadata"]["annotations"]
                                ["kubectl.kubernetes.io/restartedAt"] =
                                serde_json::json!(now);
                            if let Some(next) = Resource::parse(resource.kind, value) {
                                store_restart.upsert(next);
                            }
                            let _ = weak_restart.update(cx, |_, cx| cx.notify());
                        }
                    },
                ))
            })
            .when_some(rollback_plan, |el, plan| {
                let (revision, body, simulated) = plan;
                let watch_before = rollback_before.clone();
                let watch_kind = resource.kind.to_string();
                let weak = weak_rollback.clone();
                let store = store_rollback.clone();
                let client = rollback_client.clone();
                let path = rollback_path.clone();
                let uid = rollback_uid.clone();
                let watch_store = store.clone();
                let watch_uid = uid.clone();
                el.child(action_button(
                    "rollback",
                    IconName::Undo2,
                    if rollback_busy { "Rolling back…" } else { "Rollback" },
                    if rollback_busy { p.text_faint } else { p.warning },
                    move |_, _, cx| {
                        if rollback_busy {
                            return;
                        }
                        let _ = rollback_entity.update(cx, |this, cx| {
                            this.set_pending_action(PendingAction::Rollback, cx);
                        });
                        let body = body.clone();
                        let task_entity = rollback_entity.clone();
                        let task_store = watch_store.clone();
                        let task_uid = watch_uid.clone();
                        let task_before = watch_before.clone();
                        let task_kind = watch_kind.clone();
                        if let (Some(client), Some(path)) = (client.clone(), path.clone()) {
                            let _ = weak.update(cx, |_, cx| {
                                cx.spawn(async move |workbench, cx| {
                                    // PUT, not merge-patch: a rollback restores the
                                    // old template wholesale, so fields added
                                    // since that revision must disappear too.
                                    let result = cx
                                        .background_executor()
                                        .spawn(async move { client.replace(&path, &body) })
                                        .await;
                                    let _ = workbench.update(cx, |this, cx| match result {
                                        Ok(value) => {
                                            if let Some(parsed) =
                                                Resource::parse("Deployment", value)
                                            {
                                                task_store.upsert(parsed);
                                            }
                                            this.toast(
                                                format!("rolled back to revision {revision}"),
                                                1,
                                                cx,
                                            );
                                            watch_pending_action(
                                                task_entity.clone(),
                                                PendingAction::Rollback,
                                                task_uid.clone(),
                                                task_before.clone(),
                                                cx,
                                            );
                                        }
                                        Err(error) => {
                                            let _ = task_entity.update(cx, |this, cx| {
                                                this.clear_pending_action(PendingAction::Rollback, cx)
                                            });
                                            this.toast(
                                                format!("rollback failed: {error}"),
                                                2,
                                                cx,
                                            );
                                        }
                                    });
                                })
                                .detach();
                            });
                        } else if let Some(resource) = store.get(&uid) {
                            if let Some(next) =
                                Resource::parse(resource.kind, simulated.clone())
                            {
                                store.upsert(next);
                            }
                            let _ = weak.update(cx, |this, cx| {
                                this.toast(format!("rolled back to revision {revision}"), 1, cx)
                            });
                            watch_pending_action(
                                rollback_entity.clone(),
                                PendingAction::Rollback,
                                watch_uid.clone(),
                                watch_before.clone(),
                                cx,
                            );
                        }
                    },
                ))
            })
            .when_some(rerun, |el, plan| {
                let (name, body) = plan;
                let is_cronjob = resource.kind == "CronJob";
                let weak = weak_rerun.clone();
                let store = store_rerun.clone();
                let client = rerun_client.clone();
                let collection = rerun_collection.clone();
                el.child(action_button(
                    if is_cronjob { "cronjob-run" } else { "job-rerun" },
                    if is_cronjob { IconName::Zap } else { IconName::Repeat },
                    if is_cronjob { "Run now" } else { "Rerun" },
                    p.cyan,
                    move |_, _, cx| {
                        let body = body.clone();
                        let name = name.clone();
                        if let (Some(client), Some(collection)) =
                            (client.clone(), collection.clone())
                        {
                            let launched = name.clone();
                            let _ = weak.update(cx, |_, cx| {
                                cx.spawn(async move |workbench, cx| {
                                    let result = cx
                                        .background_executor()
                                        .spawn(async move { client.create(&collection, &body) })
                                        .await;
                                    let _ = workbench.update(cx, |this, cx| match result {
                                        Ok(_) => this.toast(format!("started {launched}"), 1, cx),
                                        Err(error) => {
                                            this.toast(format!("could not start: {error}"), 2, cx)
                                        }
                                    });
                                })
                                .detach();
                            });
                        } else {
                            // The simulator has no job controller, so the new Job
                            // is inserted already active: it is a record of the
                            // request, not a run anyone can watch finish.
                            let mut value = body.clone();
                            value["status"] = serde_json::json!({
                                "active": 1,
                                "startTime": cairn_kube::object::rfc3339_now(),
                            });
                            if let Some(job) = Resource::parse("Job", value) {
                                store.upsert(job);
                            }
                            let _ = weak.update(cx, |this, cx| {
                                this.toast(format!("started {name}"), 1, cx)
                            });
                        }
                    },
                ))
            })
            .when(suspendable, |el| {
                el.child(action_button(
                    "cronjob-suspend",
                    if suspended { IconName::Play } else { IconName::Pause },
                    if suspended { "Resume" } else { "Suspend" },
                    if suspended { p.success } else { p.warning },
                    move |_, _, cx| {
                        let target = !suspended;
                        if let (Some(client), Some(path)) =
                            (suspend_client.clone(), suspend_path.clone())
                        {
                            let _ = weak_suspend.update(cx, |_, cx| {
                                cx.spawn(async move |workbench, cx| {
                                    let patch = serde_json::json!({"spec": {"suspend": target}});
                                    let result = cx
                                        .background_executor()
                                        .spawn(async move { client.merge_patch(&path, &patch) })
                                        .await;
                                    let _ = workbench.update(cx, |this, cx| match result {
                                        Ok(_) => this.toast(
                                            if target {
                                                "CronJob suspended"
                                            } else {
                                                "CronJob resumed"
                                            },
                                            1,
                                            cx,
                                        ),
                                        Err(error) => {
                                            this.toast(format!("suspend failed: {error}"), 2, cx)
                                        }
                                    });
                                })
                                .detach();
                            });
                        } else if let Some(resource) = store_suspend.get(&suspend_uid) {
                            let mut value = resource.raw.as_ref().clone();
                            value["spec"]["suspend"] = serde_json::json!(target);
                            if let Some(next) = Resource::parse(resource.kind, value) {
                                store_suspend.upsert(next);
                            }
                            let _ = weak_suspend.update(cx, |_, cx| cx.notify());
                        }
                    },
                ))
            })
            .when(is_pod, |el| {
                let namespace = pod_namespace.clone();
                let pod = pod_name.clone();
                el.child(action_button(
                    "open-logs",
                    IconName::ScrollText,
                    "Logs",
                    p.cyan,
                    move |_, window, cx| {
                        let namespace = namespace.clone();
                        let pod = pod.clone();
                        let _ = weak_logs.update(cx, |this, cx| {
                            this.open(
                                TabKind::Logs {
                                    namespace,
                                    pod,
                                    container: None,
                                },
                                window,
                                cx,
                            );
                        });
                    },
                ))
            })
            .when(is_pod, |el| {
                let namespace = pod_namespace.clone();
                let pod = pod_name.clone();
                let weak = self.workbench.clone();
                el.child(action_button(
                    "open-exec",
                    IconName::SquareTerminal,
                    "Terminal",
                    p.success,
                    move |_, window, cx| {
                        let namespace = namespace.clone();
                        let pod = pod.clone();
                        let _ = weak.update(cx, |this, cx| {
                            this.open(
                                TabKind::Terminal {
                                    namespace,
                                    pod,
                                },
                                window,
                                cx,
                            );
                        });
                    },
                ))
            })
            .when(is_pod || is_service, |el| {
                let target = if is_pod {
                    format!("pod/{}", pod_name)
                } else {
                    format!("service/{}", pod_name)
                };
                let namespace = resource
                    .namespace
                    .clone()
                    .unwrap_or_else(|| "default".to_string());
                let remote_port = default_forward_port(resource);
                let detail = detail_forward.clone();
                el.child(action_button(
                    "open-forward",
                    IconName::Plug,
                    "Forward",
                    p.accent,
                    move |_, _, cx| {
                        let target = target.clone();
                        let namespace = namespace.clone();
                        detail.update(cx, |this, cx| {
                            this.open_forward_prompt(target, namespace, remote_port, cx);
                        });
                    },
                ))
            })
            .child(div().flex_1())
            .child(
                div()
                    .text_size(px(10.0))
                    .font_family(FONT_MONO)
                    .text_color(p.text_faint)
                    .child(resource.uid.chars().take(8).collect::<String>()),
            )
            .into_any_element()
    }

    fn details(
        &mut self,
        resource: &Resource,
        cluster: &cairn_kube::ClusterHandle,
        cx: &mut gpui_kit::Context<Self>,
    ) -> AnyElement {
        let p = palette(cx);
        let raw = resource.raw.as_ref();
        let mut sections: Vec<AnyElement> = Vec::new();

        sections.push(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(section_title("Metadata"))
                .child(kv("Name", resource.name.clone()))
                .when_some(resource.namespace.clone(), |el, ns| el.child(kv("Namespace", ns)))
                .child(kv("Kind", format!("{} · {}", resource.kind, resource.api)))
                .child(kv_mono("UID", short_uid(&resource.uid)))
                .child(kv("Created", format!("{} ago", resource.age())))
                .when_some(resource.image(), |el, image| el.child(kv_mono("Image", image)))
                .into_any_element(),
        );

        if !resource.labels.is_empty() {
            let labels: Vec<AnyElement> = resource
                .labels
                .iter()
                .map(|(k, v)| {
                    div()
                        .mr(px(4.0))
                        .mb(px(4.0))
                        .child(badge(format!("{k}={v}"), p.text_muted, Some(p.elevated)))
                        .into_any_element()
                })
                .collect();
            sections.push(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .mt(px(12.0))
                    .child(section_title("Labels"))
                    .child(div().flex().flex_wrap().children(labels))
                    .into_any_element(),
            );
        }

        if let Some(section) = last_applied_section(raw, cx) {
            sections.push(section);
        }

        if let Some(section) = self.ports_section(resource, cx) {
            sections.push(section);
        }

        if let Some(section) = self.forward_rows_section(resource, cx) {
            sections.push(section);
        }

        match resource.kind {
            "Pod" => sections.push(self.pod_details(raw, cx)),
            "Node" => sections.push(self.node_details(raw, cx)),
            "Deployment" | "StatefulSet" | "DaemonSet" | "ReplicaSet" => {
                sections.push(self.workload_details(raw, cx))
            }
            "Job" => sections.push(self.job_details(raw, cx)),
            "CronJob" => sections.push(self.cronjob_details(raw, cx)),
            "Service" => sections.push(self.service_details(raw, cluster, cx)),
            "Ingress" => sections.push(self.ingress_details(raw, cx)),
            "EndpointSlice" => sections.push(self.endpoint_slice_details(raw, cx)),
            "ConfigMap" => sections.push(self.config_map_details(raw, cx)),
            "Secret" => sections.push(self.secret_details(raw, cx)),
            "Role" | "ClusterRole" => sections.push(self.role_details(raw, cx)),
            "RoleBinding" | "ClusterRoleBinding" => sections.push(self.binding_details(raw, cx)),
            "ServiceAccount" => sections.push(self.service_account_details(raw, cx)),
            "PersistentVolumeClaim" => sections.push(self.claim_details(raw, cx)),
            "PersistentVolume" => sections.push(self.volume_details(raw, cx)),
            "HorizontalPodAutoscaler" => sections.push(self.hpa_details(raw, cx)),
            _ => {}
        }

        div()
            .id("detail-scroll")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .occlude()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .px(px(12.0))
            .py(px(10.0))
            .children(sections)
            .into_any_element()
    }

    /// Listening ports plus local port-forward controls for Pods, Services and
    /// EndpointSlices (through the Pod each endpoint points at). Forwarding
    /// opens the fiber-managed port-forward pane with target and ports filled
    /// and starts it immediately, so the process lifetime stays owned by that
    /// pane's component fiber.
    fn ports_section(
        &mut self,
        resource: &Resource,
        cx: &mut gpui_kit::Context<Self>,
    ) -> Option<AnyElement> {
        let options = port_forward_options(resource);
        if options.is_empty() {
            return None;
        }
        let p = palette(cx);
        let mut rows: Vec<AnyElement> = Vec::new();
        for (index, option) in options.into_iter().enumerate() {
            let can_forward = option.protocol == "TCP";
            let title = format!("{}/{}", option.port, option.protocol);
            let subtitle = if can_forward {
                option.label.clone()
            } else {
                format!("{} · TCP only", option.label)
            };
            let row_id = format!("forward-{}-{}-{}", resource.uid, option.port, index);
            let mut row = div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .py(px(4.0))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(1.0))
                        .flex_1()
                        .min_w_0()
                        .child(selectable_text(
                            "port-list",
                            title,
                            10.5,
                            p.text,
                            true,
                            gpui_kit::FontWeight::NORMAL,
                        ))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(9.0))
                                .text_color(p.text_faint)
                                .child(selectable_text(
                                    "port-target",
                                    subtitle,
                                    9.0,
                                    p.text_faint,
                                    false,
                                    gpui_kit::FontWeight::NORMAL,
                                )),
                        ),
                );
            if can_forward {
                let detail = cx.entity();
                let target = option.target.clone();
                let port = option.port;
                let namespace = resource
                    .namespace
                    .clone()
                    .unwrap_or_else(|| "default".to_string());
                row = row.child(
                    div()
                        .id(SharedString::from(format!("{row_id}-start")))
                        .occlude()
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(4.0))
                        .h(px(22.0))
                        .px(px(7.0))
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(p.border)
                        .cursor_pointer()
                        .hover(|style| style.bg(p.hover))
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            let target = target.clone();
                            let namespace = namespace.clone();
                            detail.update(cx, |this, cx| {
                                this.open_forward_prompt(target, namespace, port, cx);
                            });
                        })
                        .child(icon(IconName::PlugZap, 11.0, p.accent))
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(p.text_muted)
                                .child("Forward"),
                        ),
                );
            }
            rows.push(row.into_any_element());
        }
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .mt(px(12.0))
                .child(section_title("Ports"))
                .children(rows)
                .into_any_element(),
        )
    }

    /// The inline port-forward prompt: choose a local port, optionally open the
    /// URL once the tunnel is ready, and start it without leaving the drawer.
    fn forward_panel(&mut self, cx: &mut gpui_kit::Context<Self>) -> Option<AnyElement> {
        let (namespace, target, remote_port, local_port, open_after) = {
            let prompt = self.forward_prompt.as_ref()?;
            (
                prompt.namespace.clone(),
                prompt.target.clone(),
                prompt.remote_port,
                prompt.local_port.clone(),
                prompt.open_after,
            )
        };
        let p = palette(cx);
        let error = self.forward_error.clone();
        let mut panel = div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .mx(px(12.0))
            .mb(px(8.0))
            .p(px(10.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(p.accent)
            .bg(p.panel)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(icon(IconName::PlugZap, 12.0, p.accent))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(p.text)
                            .child("Port forward"),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_size(px(9.5))
                            .font_family(FONT_MONO)
                            .text_color(p.text_faint)
                            .child(format!("{namespace}:{target}")),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(10.0))
                            .text_color(p.text_muted)
                            .child("Local port"),
                    )
                    .child(div().w(px(90.0)).child(local_port))
                    .child(div().flex_1())
                    .child(
                        div()
                            .id("forward-open-after")
                            .occlude()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .cursor_pointer()
                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                                if let Some(prompt) = this.forward_prompt.as_mut() {
                                    prompt.open_after = !prompt.open_after;
                                    cx.notify();
                                }
                            }))
                            .child(
                                div()
                                    .w(px(13.0))
                                    .h(px(13.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(3.0))
                                    .border_1()
                                    .border_color(if open_after { p.accent } else { p.border })
                                    .when(open_after, |el| {
                                        el.child(icon(IconName::Check, 9.0, p.accent))
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .text_color(p.text_muted)
                                    .child("Open browser when ready"),
                            ),
                    ),
            )
            .child(
                div()
                    .text_size(px(10.0))
                    .text_color(p.text_muted)
                    .font_family(FONT_MONO)
                    .child(format!("127.0.0.1 → {remote_port}")),
            );
        if let Some(error) = error {
            panel = panel.child(
                div()
                    .text_size(px(10.0))
                    .text_color(p.danger)
                    .child(error),
            );
        }
        panel = panel
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .id("forward-prompt-start")
                            .occlude()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .h(px(24.0))
                            .px(px(9.0))
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(p.accent)
                            .cursor_pointer()
                            .hover(|style| style.bg(p.hover))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| this.confirm_forward(cx)),
                            )
                            .child(icon(IconName::PlugZap, 11.0, p.accent))
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(p.text)
                                    .child("Start forward"),
                            ),
                    )
                    .child(
                        div()
                            .id("forward-prompt-cancel")
                            .occlude()
                            .flex()
                            .items_center()
                            .h(px(24.0))
                            .px(px(9.0))
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(p.border)
                            .cursor_pointer()
                            .hover(|style| style.bg(p.hover))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| this.cancel_forward_prompt(cx)),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(p.text_muted)
                                    .child("Cancel"),
                            ),
                    ),
            )
            .child(
                div()
                    .text_size(px(9.0))
                    .text_color(p.text_faint)
                    .child("Runs through kubectl on a child-process fiber; traffic already sent is not rolled back."),
            );
        Some(panel.into_any_element())
    }

    /// Active forwards whose target matches this object, so the operator can
    /// open or stop them from the drawer where they were started.
    fn forward_rows_section(
        &mut self,
        resource: &Resource,
        cx: &mut gpui_kit::Context<Self>,
    ) -> Option<AnyElement> {
        let namespace = resource.namespace.clone().unwrap_or_default();
        let Some(workbench) = self.workbench.upgrade() else {
            return None;
        };
        let p = palette(cx);
        struct ActiveForward {
            id: u64,
            label: String,
            state: &'static str,
            color: gpui_kit::Rgba,
            url: Option<String>,
        }
        let rows_data: Vec<ActiveForward> = workbench
            .read(cx)
            .workspace
            .port_forwards
            .iter()
            .filter(|forward| {
                forward.namespace == namespace && forward_matches(&forward.target, &resource.name)
            })
            .map(|forward| {
                let snapshot = forward.snapshot();
                let (state, color) = if snapshot.ready {
                    ("forwarding", p.success)
                } else if snapshot.alive {
                    ("connecting", p.warning)
                } else {
                    ("retrying", p.text_muted)
                };
                ActiveForward {
                    id: forward.id,
                    label: format!(
                        "127.0.0.1:{} → {}",
                        forward.local_port, forward.remote_port
                    ),
                    state,
                    color,
                    url: snapshot.ready.then(|| forward.local_url()),
                }
            })
            .collect();
        if rows_data.is_empty() {
            return None;
        }
        let rows: Vec<AnyElement> = rows_data
            .into_iter()
            .map(|row| {
                let mut el = div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .py(px(4.0))
                    .child(dot(row.color, 6.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(1.0))
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .font_family(FONT_MONO)
                                    .text_color(p.text)
                                    .child(row.label),
                            )
                            .child(
                                div()
                                    .text_size(px(9.0))
                                    .text_color(row.color)
                                    .child(format!("{} · fiber #{}", row.state, row.id)),
                            ),
                    );
                if let Some(url) = row.url.clone() {
                    let url_for_click = url.clone();
                    let weak = self.workbench.clone();
                    el = el.child(
                        div()
                            .id(SharedString::from(format!("detail-pf-open-{}", row.id)))
                            .occlude()
                            .h(px(21.0))
                            .px(px(7.0))
                            .flex()
                            .items_center()
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(p.border)
                            .cursor_pointer()
                            .hover(|style| style.bg(p.hover))
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                if let Err(error) =
                                    crate::port_forward::open_in_browser(&url_for_click)
                                {
                                    let _ = weak.update(cx, |cairn, cx| {
                                        cairn.toast(
                                            format!("could not open browser: {error}"),
                                            2,
                                            cx,
                                        );
                                    });
                                }
                            })
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .text_color(p.text_muted)
                                    .child("Open"),
                            ),
                    );
                }
                let weak = self.workbench.clone();
                let id = row.id;
                el.child(
                    div()
                        .id(SharedString::from(format!("detail-pf-stop-{id}")))
                        .occlude()
                        .h(px(21.0))
                        .px(px(7.0))
                        .flex()
                        .items_center()
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(p.border)
                        .cursor_pointer()
                        .hover(|style| style.bg(p.hover))
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            let _ = weak.update(cx, |cairn, _| {
                                cairn.workspace.stop_port_forward(id);
                            });
                        })
                        .child(
                            div()
                                .text_size(px(10.0))
                                .text_color(p.danger)
                                .child("Stop"),
                        ),
                )
                .into_any_element()
            })
            .collect();
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .mt(px(12.0))
                .child(section_title("Active forwards"))
                .children(rows)
                .into_any_element(),
        )
    }

    fn pod_details(&mut self, raw: &serde_json::Value, cx: &mut gpui_kit::Context<Self>) -> AnyElement {
        let p = palette(cx);
        let containers = parse_containers(raw);
        let metrics_available = raw.get("metrics").is_some();

        let pod_key = format!("{}/__pod__", self.uid);
        let usage_cpu = jint(raw, "metrics.cpu_millis").unwrap_or_else(|| {
            containers.iter().map(|container| container.usage_cpu).sum()
        });
        let usage_mem = jint(raw, "metrics.memory_mib").unwrap_or_else(|| {
            containers.iter().map(|container| container.usage_mem).sum()
        });
        let request_cpu: i64 = containers.iter().map(|container| container.requests_cpu).sum();
        let request_mem: i64 = containers.iter().map(|container| container.requests_mem).sum();
        let limit_cpu: i64 = containers.iter().map(|container| container.limits_cpu).sum();
        let limit_mem: i64 = containers.iter().map(|container| container.limits_mem).sum();
        self.record_usage(pod_key.clone(), (usage_cpu, usage_mem));
        for container in &containers {
            self.record_usage(
                format!("{}/{}", self.uid, container.name),
                (container.usage_cpu, container.usage_mem),
            );
        }

        let history = self
            .workbench
            .upgrade()
            .and_then(|workbench| workbench.read(cx).cluster())
            .map(|cluster| cluster.metric_history(&self.uid))
            .unwrap_or_default();
        let cpu_slot = ChartSlot::Metric(MetricKind::Cpu);
        let mem_slot = ChartSlot::Metric(MetricKind::Mem);
        let rx_slot = ChartSlot::Metric(MetricKind::Rx);
        let tx_slot = ChartSlot::Metric(MetricKind::Tx);
        let cpu_points = self.chart_points(&cpu_slot, metric_points(&history, MetricKind::Cpu));
        let mem_points = self.chart_points(&mem_slot, metric_points(&history, MetricKind::Mem));
        let rx_points = self.chart_points(&rx_slot, metric_points(&history, MetricKind::Rx));
        let tx_points = self.chart_points(&tx_slot, metric_points(&history, MetricKind::Tx));
        let (on_expand, on_range) = chart_handlers(cx);
        let cpu_overlays: Vec<ChartOverlay> = [
            ("requests", p.orange, request_cpu),
            ("limits", p.danger, limit_cpu),
        ]
        .into_iter()
        .filter(|(_, _, value)| *value > 0)
        .map(|(label, color, value)| ChartOverlay { label, color, value })
        .collect();
        let mem_overlays: Vec<ChartOverlay> = [
            ("requests", p.orange, request_mem),
            ("limits", p.danger, limit_mem),
        ]
        .into_iter()
        .filter(|(_, _, value)| *value > 0)
        .map(|(label, color, value)| ChartOverlay { label, color, value })
        .collect();
        let no_overlays: Vec<ChartOverlay> = Vec::new();
        let cpu_chart = MetricChartData {
            kind: MetricKind::Cpu,
            slot: cpu_slot.clone(),
            id: format!("pod-cpu-chart-{}", self.uid),
            points: &cpu_points,
            ceiling: limit_cpu.max(request_cpu),
            overlays: &cpu_overlays,
            expanded: self.expanded_charts.contains(&cpu_slot),
            range: self.chart_range(&cpu_slot),
            on_expand: on_expand.clone(),
            on_range: on_range.clone(),
        };
        let mem_chart = MetricChartData {
            kind: MetricKind::Mem,
            slot: mem_slot.clone(),
            id: format!("pod-mem-chart-{}", self.uid),
            points: &mem_points,
            ceiling: limit_mem.max(request_mem),
            overlays: &mem_overlays,
            expanded: self.expanded_charts.contains(&mem_slot),
            range: self.chart_range(&mem_slot),
            on_expand: on_expand.clone(),
            on_range: on_range.clone(),
        };
        let rx_chart = MetricChartData {
            kind: MetricKind::Rx,
            slot: rx_slot.clone(),
            id: format!("pod-rx-chart-{}", self.uid),
            points: &rx_points,
            ceiling: 0,
            overlays: &no_overlays,
            expanded: self.expanded_charts.contains(&rx_slot),
            range: self.chart_range(&rx_slot),
            on_expand: on_expand.clone(),
            on_range: on_range.clone(),
        };
        let tx_chart = MetricChartData {
            kind: MetricKind::Tx,
            slot: tx_slot.clone(),
            id: format!("pod-tx-chart-{}", self.uid),
            points: &tx_points,
            ceiling: 0,
            overlays: &no_overlays,
            expanded: self.expanded_charts.contains(&tx_slot),
            range: self.chart_range(&tx_slot),
            on_expand: on_expand.clone(),
            on_range: on_range.clone(),
        };

        let mut sections: Vec<AnyElement> = Vec::new();
        sections.push(section_title("Resource usage").into_any_element());
        if !metrics_available {
            sections.push(
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .mb(px(6.0))
                    .text_size(px(9.5))
                    .text_color(p.text_faint)
                    .child(icon(IconName::Info, 11.0, p.text_faint))
                    .child("metrics-server is not installed: usage bars stay empty")
                    .into_any_element(),
            );
        }
        sections.push(pod_usage_card(
            &p,
            (usage_cpu, usage_mem),
            (request_cpu, request_mem),
            (limit_cpu, limit_mem),
            &self.series(&pod_key, 0),
            &self.series(&pod_key, 1),
            &cpu_chart,
            &mem_chart,
        ));

        let net_rx = jint(raw, "metrics.network_rx_bps");
        let net_tx = jint(raw, "metrics.network_tx_bps");
        let net_key = format!("{}/__net__", self.uid);
        if net_rx.is_some() || net_tx.is_some() {
            self.record_usage(
                net_key.clone(),
                (net_rx.unwrap_or(0), net_tx.unwrap_or(0)),
            );
        }
        sections.push(section_title("Network").into_any_element());
        sections.push(network_card(
            &p,
            net_rx,
            net_tx,
            &self.series(&net_key, 0),
            &self.series(&net_key, 1),
            &rx_chart,
            &tx_chart,
        ));

        sections.push(
            section_title(format!(
                "Containers · {}",
                containers.iter().filter(|container| !container.init).count()
            ))
            .into_any_element(),
        );
        for container in containers.iter().filter(|container| !container.init) {
            sections.push(self.container_chart_card(
                &p,
                container,
                &on_expand,
                &on_range,
            ));
        }
        if containers.iter().any(|container| container.init) {
            sections.push(section_title("Init containers").into_any_element());
            for container in containers.iter().filter(|container| container.init) {
                sections.push(self.container_chart_card(
                    &p,
                    container,
                    &on_expand,
                    &on_range,
                ));
            }
        }

        sections.push(section_title("Runtime").into_any_element());
        sections.push(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(kv("Node", jstr(raw, "spec.nodeName").unwrap_or("—").to_string()))
                .child(kv_mono("Pod IP", jstr(raw, "status.podIP").unwrap_or("—").to_string()))
                .child(kv("Host IP", jstr(raw, "status.hostIP").unwrap_or("—").to_string()))
                .child(kv("QoS class", jstr(raw, "status.qosClass").unwrap_or("—").to_string()))
                .child(kv(
                    "Service account",
                    jstr(raw, "spec.serviceAccountName").unwrap_or("default").to_string(),
                ))
                .child(kv(
                    "Restart policy",
                    jstr(raw, "spec.restartPolicy").unwrap_or("Always").to_string(),
                ))
                .child(kv(
                    "Start time",
                    jstr(raw, "status.startTime").unwrap_or("—").to_string(),
                ))
                .into_any_element(),
        );

        sections.push(section_title("Conditions").into_any_element());
        let conditions: Vec<AnyElement> = jarr(raw, "status.conditions")
            .iter()
            .map(|condition| {
                let kind = jstr(condition, "type").unwrap_or("—").to_string();
                let ok = jstr(condition, "status") == Some("True");
                let reason = jstr(condition, "reason").unwrap_or("");
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .py(px(2.0))
                    .child(dot(if ok { p.success } else { p.warning }, 6.0))
                    .child(div().text_size(px(11.0)).child(kind))
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_size(px(9.5))
                            .text_color(p.text_faint)
                            .child(reason.to_string()),
                    )
                    .into_any_element()
            })
            .collect();
        sections.push(div().flex().flex_col().children(conditions).into_any_element());

        if let Some(cluster) = self.workbench.upgrade().and_then(|wb| wb.read(cx).cluster()) {
            if let Some(resource) = cluster.store().get(&self.uid) {
                let events = self.related_events(&resource, &cluster);
                sections.push(section_title("Events").into_any_element());
                sections.push(self.compact_events(&events, &p));
            }
        }

        div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .children(sections)
            .into_any_element()
    }

    fn record_usage(&mut self, key: String, usage: (i64, i64)) {
        let now = Instant::now();
        if self.last_usage.get(&key) == Some(&usage) {
            if let Some(last) = self.last_sample_at.get(&key) {
                if now.duration_since(*last) < Duration::from_secs(3) {
                    return;
                }
            }
        }
        let history = self.usage_history.entry(key.clone()).or_default();
        history.push_back(usage);
        if history.len() > 40 {
            history.pop_front();
        }
        self.last_usage.insert(key.clone(), usage);
        self.last_sample_at.insert(key, now);
    }

    fn series(&self, key: &str, index: usize) -> Vec<f32> {
        self.usage_history
            .get(key)
            .map(|history| {
                history
                    .iter()
                    .map(|sample| {
                        if index == 0 {
                            sample.0 as f32
                        } else {
                            sample.1 as f32
                        }
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn node_details(&mut self, raw: &serde_json::Value, cx: &mut gpui_kit::Context<Self>) -> AnyElement {
        let p = palette(cx);
        let node_name = jstr(raw, "metadata.name").unwrap_or("node").to_string();
        let usage_cpu = jint(raw, "metrics.cpu_millis").unwrap_or(0);
        let usage_mem = jint(raw, "metrics.memory_mib").unwrap_or(0);
        let capacity_cpu = node_cpu(raw, "capacity");
        let capacity_mem = node_mem(raw, "capacity");
        let allocatable_cpu = node_cpu(raw, "allocatable");
        let allocatable_mem = node_mem(raw, "allocatable");
        let capacity_pods = node_pods(raw, "capacity");
        let allocatable_pods = node_pods(raw, "allocatable");
        let capacity_disk = node_disk(raw, "capacity");
        let allocatable_disk = node_disk(raw, "allocatable");

        let cluster = self.workbench.upgrade().and_then(|wb| wb.read(cx).cluster());
        let mut pods = cluster
            .as_ref()
            .map(|cluster| cluster.store().pods_by_node(&node_name))
            .unwrap_or_default();
        pods.sort_by(|a, b| a.name.cmp(&b.name));
        let pod_count = pods.len() as i64;
        let mut total_request_cpu = 0;
        let mut total_request_mem = 0;
        let mut total_limit_cpu = 0;
        let mut total_limit_mem = 0;
        for pod in &pods {
            let containers = parse_containers(&pod.raw);
            let app = containers.iter().filter(|container| !container.init);
            let init = containers.iter().filter(|container| container.init);
            let pod_request_cpu = app.clone().map(|c| c.requests_cpu).sum::<i64>()
                + init.clone().map(|c| c.requests_cpu).max().unwrap_or(0);
            let pod_request_mem = app.clone().map(|c| c.requests_mem).sum::<i64>()
                + init.clone().map(|c| c.requests_mem).max().unwrap_or(0);
            let pod_limit_cpu = app.clone().map(|c| c.limits_cpu).sum::<i64>()
                + init.clone().map(|c| c.limits_cpu).max().unwrap_or(0);
            let pod_limit_mem = app.map(|c| c.limits_mem).sum::<i64>()
                + init.map(|c| c.limits_mem).max().unwrap_or(0);
            total_request_cpu += pod_request_cpu;
            total_request_mem += pod_request_mem;
            total_limit_cpu += pod_limit_cpu;
            total_limit_mem += pod_limit_mem;
        }

        let node_key = format!("{}/__node__", self.uid);
        let pods_key = format!("{}/__node_pods__", self.uid);
        self.record_usage(node_key.clone(), (usage_cpu, usage_mem));
        self.record_usage(pods_key.clone(), (pod_count, allocatable_pods));

        let roles = raw
            .get("metadata")
            .and_then(|metadata| metadata.get("labels"))
            .and_then(serde_json::Value::as_object)
            .map(|labels| {
                labels
                    .keys()
                    .filter_map(|key| key.strip_prefix("node-role.kubernetes.io/"))
                    .filter(|role| !role.is_empty())
                    .map(str::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();

        let addresses: Vec<AnyElement> = jarr(raw, "status.addresses")
            .iter()
            .map(|address| {
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .py(px(2.0))
                    .child(
                        div()
                            .w(px(82.0))
                            .text_size(px(9.5))
                            .text_color(p.text_faint)
                            .child(jstr(address, "type").unwrap_or("Address").to_string()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(FONT_MONO)
                            .text_size(px(10.5))
                            .text_color(p.text_muted)
                            .child(jstr(address, "address").unwrap_or("—").to_string()),
                    )
                    .into_any_element()
            })
            .collect();

        let taints: Vec<AnyElement> = jarr(raw, "spec.taints")
            .iter()
            .map(|taint| {
                let key = jstr(taint, "key").unwrap_or("taint");
                let value = jstr(taint, "value").unwrap_or("");
                let effect = jstr(taint, "effect").unwrap_or("NoSchedule");
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .py(px(2.0))
                    .child(badge(
                        effect.to_string(),
                        if effect == "NoSchedule" { p.warning } else { p.danger },
                        None,
                    ))
                    .child(
                        div()
                            .font_family(FONT_MONO)
                            .text_size(px(10.0))
                            .text_color(p.text_muted)
                            .child(if value.is_empty() {
                                key.to_string()
                            } else {
                                format!("{key}={value}")
                            }),
                    )
                    .into_any_element()
            })
            .collect();

        let conditions: Vec<AnyElement> = jarr(raw, "status.conditions")
            .iter()
            .map(|condition| {
                let kind = jstr(condition, "type").unwrap_or("—").to_string();
                let value = jstr(condition, "status") == Some("True");
                let healthy = if kind.to_ascii_lowercase().contains("pressure") {
                    !value
                } else {
                    value
                };
                let reason = jstr(condition, "reason").unwrap_or("");
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .py(px(2.0))
                    .child(dot(if healthy { p.success } else { p.warning }, 6.0))
                    .child(div().text_size(px(11.0)).child(kind))
                    .child(div().flex_1())
                    .child(
                        div()
                            .max_w(px(150.0))
                            .truncate()
                            .text_size(px(9.0))
                            .text_color(p.text_faint)
                            .child(reason.to_string()),
                    )
                    .into_any_element()
            })
            .collect();

        let pod_rows: Vec<AnyElement> = pods
            .iter()
            .map(|pod| {
                let weak = self.workbench.clone();
                let uid = pod.uid.clone();
                let total = jarr(&pod.raw, "spec.containers").len();
                let ready = jarr(&pod.raw, "status.containerStatuses")
                    .iter()
                    .filter(|status| jbool(status, "ready").unwrap_or(false))
                    .count();
                let cpu = jint(&pod.raw, "metrics.cpu_millis").unwrap_or(0);
                let mem = jint(&pod.raw, "metrics.memory_mib").unwrap_or(0);
                let status = pod.status();
                div()
                    .id(gpui_kit::SharedString::from(format!("node-pod-{}", pod.uid)))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .px(px(4.0))
                    .py(px(4.0))
                    .rounded(px(4.0))
                    .cursor_pointer()
                    .hover(|s| s.bg(p.hover))
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        let _ = weak.update(cx, |wb, cx| wb.select(Some(uid.clone()), cx));
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .child(dot(p.severity(pod.severity()), 5.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(10.0))
                                    .child(pod.name.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(9.0))
                                    .text_color(p.text_faint)
                                    .child(status.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(px(8.5))
                            .text_color(p.text_faint)
                            .child(pod.namespace.clone().unwrap_or_default())
                            .child(format!("{ready}/{total} ready"))
                            .child(format_cpu(cpu))
                            .child(format_mem(mem)),
                    )
                    .into_any_element()
            })
            .collect();

        let history = self
            .workbench
            .upgrade()
            .and_then(|workbench| workbench.read(cx).cluster())
            .map(|cluster| cluster.metric_history(&self.uid))
            .unwrap_or_default();
        let cpu_slot = ChartSlot::Metric(MetricKind::Cpu);
        let mem_slot = ChartSlot::Metric(MetricKind::Mem);
        let rx_slot = ChartSlot::Metric(MetricKind::Rx);
        let tx_slot = ChartSlot::Metric(MetricKind::Tx);
        let cpu_points = self.chart_points(&cpu_slot, metric_points(&history, MetricKind::Cpu));
        let mem_points = self.chart_points(&mem_slot, metric_points(&history, MetricKind::Mem));
        let rx_points = self.chart_points(&rx_slot, metric_points(&history, MetricKind::Rx));
        let tx_points = self.chart_points(&tx_slot, metric_points(&history, MetricKind::Tx));
        let (on_expand, on_range) = chart_handlers(cx);
        let cpu_overlays: Vec<ChartOverlay> = [
            ("requests", p.orange, total_request_cpu),
            ("limits", p.danger, total_limit_cpu),
            ("capacity", p.success, capacity_cpu),
        ]
        .into_iter()
        .filter(|(_, _, value)| *value > 0)
        .map(|(label, color, value)| ChartOverlay { label, color, value })
        .collect();
        let mem_overlays: Vec<ChartOverlay> = [
            ("requests", p.orange, total_request_mem),
            ("limits", p.danger, total_limit_mem),
            ("capacity", p.success, capacity_mem),
        ]
        .into_iter()
        .filter(|(_, _, value)| *value > 0)
        .map(|(label, color, value)| ChartOverlay { label, color, value })
        .collect();
        let no_overlays: Vec<ChartOverlay> = Vec::new();
        let cpu_chart = MetricChartData {
            kind: MetricKind::Cpu,
            slot: cpu_slot.clone(),
            id: format!("node-cpu-chart-{}", self.uid),
            points: &cpu_points,
            ceiling: capacity_cpu,
            overlays: &cpu_overlays,
            expanded: self.expanded_charts.contains(&cpu_slot),
            range: self.chart_range(&cpu_slot),
            on_expand: on_expand.clone(),
            on_range: on_range.clone(),
        };
        let mem_chart = MetricChartData {
            kind: MetricKind::Mem,
            slot: mem_slot.clone(),
            id: format!("node-mem-chart-{}", self.uid),
            points: &mem_points,
            ceiling: capacity_mem,
            overlays: &mem_overlays,
            expanded: self.expanded_charts.contains(&mem_slot),
            range: self.chart_range(&mem_slot),
            on_expand: on_expand.clone(),
            on_range: on_range.clone(),
        };
        let rx_chart = MetricChartData {
            kind: MetricKind::Rx,
            slot: rx_slot.clone(),
            id: format!("node-rx-chart-{}", self.uid),
            points: &rx_points,
            ceiling: 0,
            overlays: &no_overlays,
            expanded: self.expanded_charts.contains(&rx_slot),
            range: self.chart_range(&rx_slot),
            on_expand: on_expand.clone(),
            on_range: on_range.clone(),
        };
        let tx_chart = MetricChartData {
            kind: MetricKind::Tx,
            slot: tx_slot.clone(),
            id: format!("node-tx-chart-{}", self.uid),
            points: &tx_points,
            ceiling: 0,
            overlays: &no_overlays,
            expanded: self.expanded_charts.contains(&tx_slot),
            range: self.chart_range(&tx_slot),
            on_expand: on_expand.clone(),
            on_range: on_range.clone(),
        };

        let mut sections: Vec<AnyElement> = Vec::new();
        sections.push(section_title("Resource usage").into_any_element());
        sections.push(node_usage_card(
            &p,
            (usage_cpu, usage_mem, pod_count),
            (allocatable_cpu, allocatable_mem, allocatable_pods),
            (capacity_cpu, capacity_mem, capacity_pods),
            (total_request_cpu, total_request_mem),
            (total_limit_cpu, total_limit_mem),
            &self.series(&node_key, 0),
            &self.series(&node_key, 1),
            &self.series(&pods_key, 0),
            &cpu_chart,
            &mem_chart,
        ));

        let net_rx = jint(raw, "metrics.network_rx_bps");
        let net_tx = jint(raw, "metrics.network_tx_bps");
        let net_key = format!("{}/__net__", self.uid);
        if net_rx.is_some() || net_tx.is_some() {
            self.record_usage(
                net_key.clone(),
                (net_rx.unwrap_or(0), net_tx.unwrap_or(0)),
            );
        }
        sections.push(section_title("Network").into_any_element());
        sections.push(network_card(
            &p,
            net_rx,
            net_tx,
            &self.series(&net_key, 0),
            &self.series(&net_key, 1),
            &rx_chart,
            &tx_chart,
        ));

        sections.push(section_title("System").into_any_element());
        sections.push(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(kv("Roles", if roles.is_empty() { "worker".into() } else { roles }))
                .child(kv(
                    "OS",
                    format!(
                        "{} ({})",
                        jstr(raw, "status.nodeInfo.operatingSystem").unwrap_or("linux"),
                        jstr(raw, "status.nodeInfo.architecture").unwrap_or("amd64")
                    ),
                ))
                .child(kv("OS image", jstr(raw, "status.nodeInfo.osImage").unwrap_or("—").to_string()))
                .child(kv_mono("Kernel", jstr(raw, "status.nodeInfo.kernelVersion").unwrap_or("—").to_string()))
                .child(kv_mono("Runtime", jstr(raw, "status.nodeInfo.containerRuntimeVersion").unwrap_or("—").to_string()))
                .child(kv_mono("Kubelet", jstr(raw, "status.nodeInfo.kubeletVersion").unwrap_or("—").to_string()))
                .child(kv_mono("Provider ID", jstr(raw, "spec.providerID").unwrap_or("—").to_string()))
                .when(jbool(raw, "spec.unschedulable").unwrap_or(false), |el| {
                    el.child(kv("Scheduling", "disabled"))
                })
                .into_any_element(),
        );

        if !addresses.is_empty() {
            sections.push(section_title("Addresses").into_any_element());
            sections.push(div().flex().flex_col().children(addresses).into_any_element());
        }
        if !taints.is_empty() {
            sections.push(section_title("Taints").into_any_element());
            sections.push(div().flex().flex_col().children(taints).into_any_element());
        }

        sections.push(section_title("Capacity").into_any_element());
        sections.push(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(kv("CPU", format!("{} · {} allocatable", format_cpu(capacity_cpu), format_cpu(allocatable_cpu))))
                .child(kv("Memory", format!("{} · {} allocatable", format_mem(capacity_mem), format_mem(allocatable_mem))))
                .child(kv("Pods", format!("{capacity_pods} · {allocatable_pods} allocatable")))
                .child(kv("Ephemeral storage", format!("{} · {} allocatable", format_mem(capacity_disk), format_mem(allocatable_disk))))
                .into_any_element(),
        );

        sections.push(section_title("Conditions").into_any_element());
        sections.push(div().flex().flex_col().children(conditions).into_any_element());

        sections.push(
            section_title(format!("Pods · {pod_count}"))
                .into_any_element(),
        );
        if pod_rows.is_empty() {
            sections.push(
                div()
                    .text_size(px(10.0))
                    .text_color(p.text_faint)
                    .child("No pods scheduled on this node")
                    .into_any_element(),
            );
        } else {
            sections.push(div().flex().flex_col().children(pod_rows).into_any_element());
        }

        div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .children(sections)
            .into_any_element()
    }

    fn workload_details(
        &self,
        raw: &serde_json::Value,
        _cx: &mut gpui_kit::Context<Self>,
    ) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .mt(px(12.0))
            .child(section_title("Rollout"))
            .child(kv(
                "Replicas",
                format!(
                    "{} desired · {} ready · {} updated",
                    jint(raw, "spec.replicas").unwrap_or(0),
                    jint(raw, "status.readyReplicas").unwrap_or(0),
                    jint(raw, "status.updatedReplicas").unwrap_or(0),
                ),
            ))
            .child(kv(
                "Strategy",
                jstr(raw, "spec.strategy.type")
                    .unwrap_or("RollingUpdate")
                    .to_string(),
            ))
            .child(kv_mono(
                "Image",
                jstr(raw, "spec.template.spec.containers.0.image")
                    .unwrap_or("—")
                    .to_string(),
            ))
            .into_any_element()
    }

    fn job_details(
        &self,
        raw: &serde_json::Value,
        cx: &mut gpui_kit::Context<Self>,
    ) -> AnyElement {
        let _ = palette(cx);
        let conditions: Vec<AnyElement> = jarr(raw, "status.conditions")
            .iter()
            .map(|condition| {
                mono_line(format!(
                    "{}={}{}",
                    jstr(condition, "type").unwrap_or("Condition"),
                    jstr(condition, "status").unwrap_or("Unknown"),
                    jstr(condition, "reason")
                        .map(|reason| format!(" · {reason}"))
                        .unwrap_or_default()
                ))
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .mt(px(12.0))
            .child(section_title("Job"))
            .child(kv(
                "Completions",
                format!(
                    "{} succeeded of {}",
                    jint(raw, "status.succeeded").unwrap_or(0),
                    jint(raw, "spec.completions")
                        .map(|value| value.to_string())
                        .unwrap_or_else(|| "—".to_string())
                ),
            ))
            .child(kv(
                "Pods",
                format!(
                    "{} active · {} failed",
                    jint(raw, "status.active").unwrap_or(0),
                    jint(raw, "status.failed").unwrap_or(0)
                ),
            ))
            .child(kv(
                "Parallelism",
                jint(raw, "spec.parallelism")
                    .unwrap_or(1)
                    .to_string(),
            ))
            .child(kv(
                "Backoff limit",
                jint(raw, "spec.backoffLimit").unwrap_or(6).to_string(),
            ))
            .when_some(jint(raw, "spec.activeDeadlineSeconds"), |el, seconds| {
                el.child(kv("Deadline", format!("{seconds}s")))
            })
            .when_some(jstr(raw, "status.startTime"), |el, start| {
                el.child(kv("Started", start.to_string()))
            })
            .when_some(jstr(raw, "status.completionTime"), |el, end| {
                el.child(kv("Completed", end.to_string()))
            })
            .when(!conditions.is_empty(), |el| {
                el.child(div().mt(px(8.0)).child(section_title("Conditions")))
                    .child(div().flex().flex_col().gap(px(2.0)).children(conditions))
            })
            .into_any_element()
    }

    fn cronjob_details(
        &self,
        raw: &serde_json::Value,
        cx: &mut gpui_kit::Context<Self>,
    ) -> AnyElement {
        let _ = palette(cx);
        let suspended = jbool(raw, "spec.suspend").unwrap_or(false);
        let active = jarr(raw, "status.active")
            .iter()
            .filter_map(|job| job.get("name").and_then(|name| name.as_str()))
            .collect::<Vec<_>>()
            .join(", ");
        div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .mt(px(12.0))
            .child(section_title("Schedule"))
            .child(kv_mono(
                "Cron",
                jstr(raw, "spec.schedule").unwrap_or("—").to_string(),
            ))
            .when_some(jstr(raw, "spec.timeZone"), |el, zone| {
                el.child(kv("Time zone", zone.to_string()))
            })
            .child(kv(
                "Suspended",
                if suspended { "yes — no new jobs" } else { "no" },
            ))
            .child(kv(
                "Concurrency",
                jstr(raw, "spec.concurrencyPolicy")
                    .unwrap_or("Allow")
                    .to_string(),
            ))
            .when_some(jint(raw, "spec.startingDeadlineSeconds"), |el, seconds| {
                el.child(kv("Start deadline", format!("{seconds}s")))
            })
            .child(kv(
                "History limits",
                format!(
                    "{} succeeded · {} failed",
                    jint(raw, "spec.successfulJobsHistoryLimit").unwrap_or(3),
                    jint(raw, "spec.failedJobsHistoryLimit").unwrap_or(1)
                ),
            ))
            .when_some(jstr(raw, "status.lastScheduleTime"), |el, time| {
                el.child(kv("Last scheduled", time.to_string()))
            })
            .when_some(jstr(raw, "status.lastSuccessfulTime"), |el, time| {
                el.child(kv("Last success", time.to_string()))
            })
            .child(kv(
                "Active jobs",
                if active.is_empty() { "none".to_string() } else { active },
            ))
            .into_any_element()
    }

    fn service_details(
        &self,
        raw: &serde_json::Value,
        cluster: &cairn_kube::ClusterHandle,
        cx: &mut gpui_kit::Context<Self>,
    ) -> AnyElement {
        let p = palette(cx);
        let selector = cairn_kube::object::path_get(raw, "spec.selector")
            .and_then(|value| value.as_object())
            .cloned()
            .unwrap_or_default();
        let namespace = jstr(raw, "metadata.namespace");
        // Pods matching the selector are shown as an approximation of the
        // endpoints, and labelled as such: the authoritative answer is an
        // EndpointSlice, which not every cluster exposes to every caller.
        let matching: Vec<Resource> = if selector.is_empty() {
            Vec::new()
        } else {
            cluster
                .store()
                .list("Pod", namespace)
                .into_iter()
                .filter(|pod| {
                    selector.iter().all(|(key, wanted)| {
                        wanted
                            .as_str()
                            .and_then(|wanted| {
                                pod.labels
                                    .get(key)
                                    .map(|actual| actual.as_str() == wanted)
                            })
                            .unwrap_or(false)
                    })
                })
                .collect()
        };
        let ready = matching
            .iter()
            .filter(|pod| jstr(&pod.raw, "status.phase") == Some("Running"))
            .count();
        let selector_text = selector
            .iter()
            .map(|(key, value)| {
                let text = value
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| value.to_string());
                format!("{key}={text}")
            })
            .collect::<Vec<_>>()
            .join(", ");

        div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .mt(px(12.0))
            .child(section_title("Routing"))
            .child(kv(
                "Type",
                jstr(raw, "spec.type").unwrap_or("ClusterIP").to_string(),
            ))
            .child(kv_mono(
                "Cluster IP",
                jstr(raw, "spec.clusterIP").unwrap_or("—").to_string(),
            ))
            .when_some(jstr(raw, "spec.externalName"), |el, name| {
                el.child(kv_mono("External name", name.to_string()))
            })
            .child(kv("Ports", service_ports(raw)))
            .when(!selector_text.is_empty(), |el| {
                el.child(kv(
                    "Selector",
                    if selector_text.is_empty() {
                        "—".to_string()
                    } else {
                        selector_text.clone()
                    },
                ))
                .child(kv(
                    "Pods",
                    format!("{ready}/{} matching pods ready", matching.len()),
                ))
                .when(!matching.is_empty(), |el| {
                    el.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(4.0))
                            .mt(px(3.0))
                            .children(matching.iter().take(8).map(|pod| {
                                badge(
                                    pod.name.clone(),
                                    if jstr(&pod.raw, "status.phase") == Some("Running") {
                                        p.success
                                    } else {
                                        p.text_muted
                                    },
                                    Some(p.elevated),
                                )
                            })),
                    )
                })
            })
            .when(jint(raw, "spec.sessionAffinityConfig.clientIP.timeoutSeconds").is_some(), |el| {
                el.child(kv(
                    "Session affinity",
                    format!(
                        "{} · {}s",
                        jstr(raw, "spec.sessionAffinity").unwrap_or("ClientIP"),
                        jint(raw, "spec.sessionAffinityConfig.clientIP.timeoutSeconds")
                            .unwrap_or(0)
                    ),
                ))
            })
            .into_any_element()
    }

    fn ingress_details(
        &self,
        raw: &serde_json::Value,
        cx: &mut gpui_kit::Context<Self>,
    ) -> AnyElement {
        let _ = palette(cx);
        let mut routes: Vec<AnyElement> = Vec::new();
        for rule in jarr(raw, "spec.rules") {
            let host = jstr(rule, "host").unwrap_or("*");
            let paths = jarr(rule, "http.paths");
            if paths.is_empty() {
                routes.push(mono_line(format!("{host} · no paths")));
            }
            for path in paths {
                let service = jstr(path, "backend.service.name").unwrap_or("—");
                let port = jstr(path, "backend.service.port.name")
                    .map(str::to_string)
                    .or_else(|| jint(path, "backend.service.port.number").map(|n| n.to_string()))
                    .unwrap_or_else(|| "—".to_string());
                routes.push(mono_line(format!(
                    "{host}{} ({}) → {service}:{port}",
                    jstr(path, "path").unwrap_or("/"),
                    jstr(path, "pathType").unwrap_or("Prefix"),
                )));
            }
        }
        let tls: Vec<String> = jarr(raw, "spec.tls")
            .iter()
            .map(|entry| {
                format!(
                    "{} → {}",
                    jarr(entry, "hosts")
                        .iter()
                        .filter_map(|host| host.as_str())
                        .collect::<Vec<_>>()
                        .join(", "),
                    jstr(entry, "secretName").unwrap_or("—")
                )
            })
            .collect();

        div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .mt(px(12.0))
            .child(section_title("Rules"))
            .when_some(jstr(raw, "spec.ingressClassName"), |el, class| {
                el.child(kv("Class", class.to_string()))
            })
            .when_some(jstr(raw, "spec.defaultBackend.service.name"), |el, name| {
                el.child(kv_mono("Default backend", name.to_string()))
            })
            .when(routes.is_empty(), |el| el.child(kv("Routes", "—")))
            .child(div().flex().flex_col().gap(px(3.0)).children(routes))
            .when(!tls.is_empty(), |el| {
                el.child(div().mt(px(8.0)).child(section_title("TLS")))
                    .child(div().flex().flex_col().gap(px(3.0)).children(
                        tls.into_iter().map(mono_line).collect::<Vec<_>>(),
                    ))
            })
            .into_any_element()
    }

    fn endpoint_slice_details(
        &self,
        raw: &serde_json::Value,
        cx: &mut gpui_kit::Context<Self>,
    ) -> AnyElement {
        let _ = palette(cx);
        let ports = jarr(raw, "ports")
            .iter()
            .map(|port| {
                format!(
                    "{} {}/{}",
                    jstr(port, "name").unwrap_or(""),
                    jint(port, "port").unwrap_or(0),
                    jstr(port, "protocol").unwrap_or("TCP")
                )
                .trim()
                .to_string()
            })
            .collect::<Vec<_>>()
            .join(" · ");
        let endpoints: Vec<AnyElement> = jarr(raw, "endpoints")
            .iter()
            .map(|endpoint| {
                let addresses = jarr(endpoint, "addresses")
                    .iter()
                    .filter_map(|address| address.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                let ready = cairn_kube::object::jbool(endpoint, "conditions.ready")
                    .map(|ready| if ready { "ready" } else { "not ready" })
                    .unwrap_or("ready unknown");
                mono_line(format!("{addresses} · {ready}"))
            })
            .collect();

        div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .mt(px(12.0))
            .child(section_title("Endpoints"))
            .child(kv(
                "Address type",
                jstr(raw, "addressType").unwrap_or("IPv4").to_string(),
            ))
            .when(!ports.is_empty(), |el| el.child(kv("Ports", ports)))
            .child(kv("Endpoints", format!("{}", endpoints.len())))
            .child(div().flex().flex_col().gap(px(3.0)).children(endpoints))
            .into_any_element()
    }

    fn config_map_details(
        &self,
        raw: &serde_json::Value,
        cx: &mut gpui_kit::Context<Self>,
    ) -> AnyElement {
        let _ = palette(cx);
        let data = cairn_kube::object::path_get(raw, "data")
            .and_then(|value| value.as_object())
            .cloned()
            .unwrap_or_default();
        let binary = cairn_kube::object::path_get(raw, "binaryData")
            .and_then(|value| value.as_object())
            .cloned()
            .unwrap_or_default();
        let rows: Vec<AnyElement> = data
            .iter()
            .map(|(key, value)| {
                let text = value.as_str().unwrap_or("");
                // A ConfigMap value is usually a file; a bare newline would
                // break the row, so line breaks become a visible marker.
                let flat = text.replace("\r\n", "\n").replace('\n', "⏎");
                let preview: String = flat.chars().take(48).collect();
                let suffix = if flat.chars().count() > 48 { "…" } else { "" };
                kv_mono(
                    key.clone(),
                    format!("{preview}{suffix}  · {} B", text.len()),
                )
                .into_any_element()
            })
            .chain(binary.iter().map(|(key, value)| {
                let size = value.as_str().map(|encoded| encoded.len() * 3 / 4).unwrap_or(0);
                kv_mono(key.clone(), format!("binary · {size} B")).into_any_element()
            }))
            .collect();

        div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .mt(px(12.0))
            .child(section_title(format!(
                "Data · {} keys",
                rows.len()
            )))
            .when(rows.is_empty(), |el| el.child(kv("Keys", "—")))
            .children(rows)
            .into_any_element()
    }

    fn secret_details(
        &self,
        raw: &serde_json::Value,
        cx: &mut gpui_kit::Context<Self>,
    ) -> AnyElement {
        let p = palette(cx);
        let data = cairn_kube::object::path_get(raw, "data")
            .and_then(|value| value.as_object())
            .cloned()
            .unwrap_or_default();
        let revealed = self.secret_revealed;
        let rows: Vec<AnyElement> = data
            .iter()
            .map(|(key, value)| {
                let encoded = value.as_str().unwrap_or("");
                let bytes = encoded.len() * 3 / 4;
                let shown = if revealed {
                    match cairn_kube::object::decode_secret(encoded) {
                        Some(text) => {
                            let preview: String = text.chars().take(64).collect();
                            let suffix = if text.chars().count() > 64 { "…" } else { "" };
                            format!("{preview}{suffix}  · {bytes} B")
                        }
                        None => format!("<binary> · {bytes} B"),
                    }
                } else {
                    format!("••••••••  · {bytes} B")
                };
                kv_mono(key.clone(), shown).into_any_element()
            })
            .collect();

        let toggle = div()
            .id("secret-reveal")
            .flex_shrink_0()
            .cursor_pointer()
            .text_size(px(10.0))
            .font_family(FONT_MONO)
            .text_color(if revealed { p.warning } else { p.cyan })
            .hover(|style| style.text_color(p.text))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.secret_revealed = !this.secret_revealed;
                    cx.notify();
                }),
            )
            .child(if revealed { "hide values" } else { "reveal values" });

        div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .mt(px(12.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(section_title(format!("Data · {} keys", rows.len())))
                    .child(div().flex_1())
                    .child(toggle),
            )
            .child(kv(
                "Type",
                jstr(raw, "type").unwrap_or("Opaque").to_string(),
            ))
            .when(revealed, |el| {
                el.child(
                    div()
                        .text_size(px(9.5))
                        .text_color(p.warning)
                        .child("Values are decoded locally; nothing leaves this machine."),
                )
            })
            .when(rows.is_empty(), |el| el.child(kv("Keys", "—")))
            .children(rows)
            .children(certificate_cards(&data, cx))
            .into_any_element()
    }

    fn role_details(
        &self,
        raw: &serde_json::Value,
        cx: &mut gpui_kit::Context<Self>,
    ) -> AnyElement {
        let p = palette(cx);
        let rules: Vec<AnyElement> = jarr(raw, "rules")
            .iter()
            .enumerate()
            .map(|(index, rule)| {
                let groups = jarr(rule, "apiGroups")
                    .iter()
                    .filter_map(|group| group.as_str())
                    .map(|group| if group.is_empty() { "\"\"" } else { group })
                    .collect::<Vec<_>>()
                    .join(", ");
                let resources = jarr(rule, "resources")
                    .iter()
                    .filter_map(|resource| resource.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                let verbs = jarr(rule, "verbs")
                    .iter()
                    .filter_map(|verb| verb.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                let names = jarr(rule, "resourceNames")
                    .iter()
                    .filter_map(|name| name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .p(px(7.0))
                    .mb(px(4.0))
                    .rounded(px(RADIUS))
                    .bg(p.elevated)
                    .child(mono_line(format!("rule {index} · verbs {verbs}")))
                    .child(mono_line(format!("resources {resources}")))
                    .when(!groups.is_empty(), |el| {
                        el.child(mono_line(format!("apiGroups {groups}")))
                    })
                    .when(!names.is_empty(), |el| {
                        el.child(mono_line(format!("names {names}")))
                    })
                    .into_any_element()
            })
            .collect();

        div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .mt(px(12.0))
            .child(section_title(format!("Rules · {}", rules.len())))
            .when(rules.is_empty(), |el| {
                el.child(kv("Rules", "none — this role grants nothing"))
            })
            .child(div().flex().flex_col().children(rules))
            .into_any_element()
    }

    fn binding_details(
        &self,
        raw: &serde_json::Value,
        cx: &mut gpui_kit::Context<Self>,
    ) -> AnyElement {
        let _ = palette(cx);
        let role = format!(
            "{} {}",
            jstr(raw, "roleRef.kind").unwrap_or("Role"),
            jstr(raw, "roleRef.name").unwrap_or("—")
        );
        let subjects: Vec<AnyElement> = jarr(raw, "subjects")
            .iter()
            .map(|subject| {
                let namespace = jstr(subject, "namespace")
                    .map(|namespace| format!(" @ {namespace}"))
                    .unwrap_or_default();
                mono_line(format!(
                    "{} {}{namespace}",
                    jstr(subject, "kind").unwrap_or("Subject"),
                    jstr(subject, "name").unwrap_or("—")
                ))
            })
            .collect();

        div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .mt(px(12.0))
            .child(section_title("Binding"))
            .child(kv("Role", role))
            .child(kv("Subjects", format!("{}", subjects.len())))
            .child(div().flex().flex_col().gap(px(3.0)).children(subjects))
            .into_any_element()
    }

    fn service_account_details(
        &self,
        raw: &serde_json::Value,
        cx: &mut gpui_kit::Context<Self>,
    ) -> AnyElement {
        let _ = palette(cx);
        let names = |path: &str| {
            jarr(raw, path)
                .iter()
                .filter_map(|entry| entry.get("name").and_then(|name| name.as_str()))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let secrets = names("secrets");
        let pull = names("imagePullSecrets");

        div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .mt(px(12.0))
            .child(section_title("Service account"))
            .child(kv(
                "Automount token",
                jbool(raw, "automountServiceAccountToken")
                    .map(|value| if value { "true" } else { "false" })
                    .unwrap_or("inherits from pod"),
            ))
            .child(kv(
                "Secrets",
                if secrets.is_empty() { "—".to_string() } else { secrets },
            ))
            .when(!pull.is_empty(), |el| el.child(kv("Image pull secrets", pull)))
            .into_any_element()
    }

    fn claim_details(
        &self,
        raw: &serde_json::Value,
        cx: &mut gpui_kit::Context<Self>,
    ) -> AnyElement {
        let _ = palette(cx);
        div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .mt(px(12.0))
            .child(section_title("Claim"))
            .child(kv(
                "Phase",
                jstr(raw, "status.phase").unwrap_or("Pending").to_string(),
            ))
            .child(kv(
                "Requested",
                jstr(raw, "spec.resources.requests.storage")
                    .unwrap_or("—")
                    .to_string(),
            ))
            .child(kv(
                "Capacity",
                jstr(raw, "status.capacity.storage")
                    .unwrap_or("—")
                    .to_string(),
            ))
            .child(kv_mono(
                "Volume",
                jstr(raw, "spec.volumeName").unwrap_or("unbound").to_string(),
            ))
            .child(kv(
                "Class",
                jstr(raw, "spec.storageClassName")
                    .unwrap_or("—")
                    .to_string(),
            ))
            .child(kv(
                "Access modes",
                joined_strings(raw, "spec.accessModes"),
            ))
            .child(kv(
                "Volume mode",
                jstr(raw, "spec.volumeMode").unwrap_or("Filesystem").to_string(),
            ))
            .into_any_element()
    }

    fn volume_details(
        &self,
        raw: &serde_json::Value,
        cx: &mut gpui_kit::Context<Self>,
    ) -> AnyElement {
        let _ = palette(cx);
        let claim = match (
            jstr(raw, "spec.claimRef.namespace"),
            jstr(raw, "spec.claimRef.name"),
        ) {
            (Some(namespace), Some(name)) => format!("{namespace}/{name}"),
            (None, Some(name)) => name.to_string(),
            _ => "—".to_string(),
        };
        div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .mt(px(12.0))
            .child(section_title("Volume"))
            .child(kv(
                "Phase",
                jstr(raw, "status.phase").unwrap_or("Pending").to_string(),
            ))
            .child(kv(
                "Capacity",
                jstr(raw, "spec.capacity.storage").unwrap_or("—").to_string(),
            ))
            .child(kv(
                "Reclaim policy",
                jstr(raw, "spec.persistentVolumeReclaimPolicy")
                    .unwrap_or("Retain")
                    .to_string(),
            ))
            .child(kv(
                "Class",
                jstr(raw, "spec.storageClassName")
                    .unwrap_or("—")
                    .to_string(),
            ))
            .child(kv_mono("Claim", claim))
            .child(kv(
                "Access modes",
                joined_strings(raw, "spec.accessModes"),
            ))
            .into_any_element()
    }

    fn hpa_details(
        &self,
        raw: &serde_json::Value,
        cx: &mut gpui_kit::Context<Self>,
    ) -> AnyElement {
        let _ = palette(cx);
        let targets: Vec<AnyElement> = jarr(raw, "spec.metrics")
            .iter()
            .map(|metric| {
                let kind = jstr(metric, "type").unwrap_or("Resource");
                if kind == "Resource" {
                    let name = jstr(metric, "resource.name").unwrap_or("—");
                    let wanted = jint(metric, "resource.target.averageUtilization")
                        .map(|value| format!("{value}%"))
                        .or_else(|| jint(metric, "resource.target.averageValue").map(|v| v.to_string()))
                        .unwrap_or_else(|| "—".to_string());
                    let current = jint(metric, "resource.current.averageUtilization")
                        .map(|value| format!("{value}%"))
                        .unwrap_or_else(|| "—".to_string());
                    mono_line(format!("{name}: {current} now · target {wanted}"))
                } else {
                    mono_line(format!("{kind}: {}", jstr(metric, "external.metric.name").unwrap_or("—")))
                }
            })
            .collect();

        div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .mt(px(12.0))
            .child(section_title("Autoscaling"))
            .child(kv(
                "Replicas",
                format!(
                    "{} current · {} desired · min {} / max {}",
                    jint(raw, "status.currentReplicas").unwrap_or(0),
                    jint(raw, "status.desiredReplicas").unwrap_or(0),
                    jint(raw, "spec.minReplicas").unwrap_or(1),
                    jint(raw, "spec.maxReplicas").unwrap_or(0),
                ),
            ))
            .child(kv_mono(
                "Target",
                format!(
                    "{} {}",
                    jstr(raw, "spec.scaleTargetRef.kind").unwrap_or("Deployment"),
                    jstr(raw, "spec.scaleTargetRef.name").unwrap_or("—")
                ),
            ))
            .child(kv("Metrics", format!("{}", targets.len())))
            .child(div().flex().flex_col().gap(px(3.0)).children(targets))
            .into_any_element()
    }

    fn related_events(
        &self,
        resource: &Resource,
        cluster: &cairn_kube::ClusterHandle,
    ) -> Vec<Resource> {
        let mut events: Vec<Resource> = cluster
            .store()
            .list("Event", None)
            .into_iter()
            .filter(|event| {
                if jstr(&event.raw, "involvedObject.name") != Some(resource.name.as_str()) {
                    return false;
                }
                if let Some(namespace) = jstr(&event.raw, "involvedObject.namespace") {
                    if resource.namespace.as_deref() != Some(namespace) {
                        return false;
                    }
                }
                if let Some(kind) = jstr(&event.raw, "involvedObject.kind") {
                    if kind != resource.kind {
                        return false;
                    }
                }
                true
            })
            .collect();
        events.sort_by_key(|event| {
            Reverse(
                jstr(&event.raw, "lastTimestamp")
                    .or_else(|| jstr(&event.raw, "eventTime"))
                    .or_else(|| jstr(&event.raw, "metadata.creationTimestamp"))
                    .and_then(parse_rfc3339)
                    .unwrap_or(0),
            )
        });
        events
    }

    fn events(
        &self,
        resource: &Resource,
        cluster: &cairn_kube::ClusterHandle,
        cx: &mut gpui_kit::Context<Self>,
    ) -> AnyElement {
        let p = palette(cx);
        let events = self.related_events(resource, cluster);
        if events.is_empty() {
            return div()
                .flex_1()
                .child(empty(
                    IconName::Bell,
                    "No events",
                    "Nothing has happened to this object recently",
                ))
                .into_any_element();
        }
        let rows: Vec<AnyElement> = events.iter().map(|event| event_row(event, &p)).collect();
        div()
            .id("detail-events")
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .occlude()
            .overflow_y_scroll()
            .track_scroll(&self.events_scroll)
            .child(
                Scrollbar::vertical(&self.events_scroll)
                    .mode(ScrollbarMode::Always)
                    .viewport_from_layout(),
            )
            .px(px(12.0))
            .py(px(8.0))
            .children(rows)
            .into_any_element()
    }

    fn compact_events(&self, events: &[Resource], p: &cairn_ui::theme::Palette) -> AnyElement {
        if events.is_empty() {
            return div()
                .flex()
                .items_center()
                .gap(px(5.0))
                .py(px(4.0))
                .text_size(px(9.5))
                .text_color(p.text_faint)
                .child(icon(IconName::Info, 11.0, p.text_faint))
                .child("No events for this object")
                .into_any_element();
        }
        let rows: Vec<AnyElement> = events.iter().map(|event| event_row(event, p)).collect();
        let id = SharedString::from(format!("detail-compact-events-{}", self.uid));
        div()
            .id(id)
            .relative()
            .flex()
            .flex_col()
            .max_h(px(180.0))
            .min_h_0()
            .occlude()
            .overflow_y_scroll()
            .track_scroll(&self.events_scroll)
            .child(
                Scrollbar::vertical(&self.events_scroll)
                    .mode(ScrollbarMode::Always)
                    .viewport_from_layout(),
            )
            .children(rows)
            .into_any_element()
    }
}

fn event_row(event: &Resource, p: &cairn_ui::theme::Palette) -> AnyElement {
    let kind = jstr(&event.raw, "type").unwrap_or("Normal");
    let color = if kind == "Warning" { p.warning } else { p.info };
    div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .p(px(8.0))
        .mb(px(5.0))
        .rounded(px(RADIUS))
        .bg(p.elevated)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(dot(color, 6.0))
                .child(
                    div()
                        .text_size(px(11.0))
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .child(jstr(&event.raw, "reason").unwrap_or("Event").to_string()),
                )
                .child(div().flex_1())
                .child(
                    div()
                        .text_size(px(9.5))
                        .text_color(p.text_faint)
                        .child(event.age()),
                ),
        )
        .child(
            div()
                .text_size(px(11.0))
                .text_color(p.text_muted)
                .child(jstr(&event.raw, "message").unwrap_or("").to_string()),
        )
        .into_any_element()
}

/// `kubectl apply` records exactly what it sent in this annotation. Showing it
/// is how an operator answers "what did I change?" without fetching the original
/// manifest from Git.
fn last_applied_section(raw: &serde_json::Value, cx: &App) -> Option<AnyElement> {
    let text = raw
        .get("metadata")?
        .get("annotations")?
        .get("kubectl.kubernetes.io/last-applied-configuration")?
        .as_str()?;
    if text.trim().is_empty() {
        return None;
    }
    let p = palette(cx);
    let pretty = serde_json::from_str::<serde_json::Value>(text)
        .ok()
        .and_then(|value| serde_json::to_string_pretty(&value).ok())
        .unwrap_or_else(|| text.to_string());
    let copy = pretty.clone();

    Some(
        div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .mt(px(12.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(section_title("Last applied configuration"))
                    .child(div().flex_1())
                    .child(icon_button(
                        "copy-last-applied",
                        IconName::Copy,
                        "Copy",
                        p.text_muted,
                        move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                        },
                    )),
            )
            .child(
                div()
                    .text_size(px(9.5))
                    .text_color(p.text_faint)
                    .child("metadata.annotations[kubectl.kubernetes.io/last-applied-configuration]"),
            )
            .child(
                div()
                    .w_full()
                    .max_h(px(240.0))
                    .overflow_hidden()
                    .rounded(px(RADIUS))
                    .border_1()
                    .border_color(p.border_soft)
                    .bg(p.panel)
                    .p(px(8.0))
                    .font_family(FONT_MONO)
                    .text_size(px(10.0))
                    .text_color(p.text_muted)
                    .child(SharedString::from(pretty)),
            )
            .into_any_element(),
    )
}

/// Certificate metadata is public material; the Secret's values stay masked
/// until the operator asks for them, but subject, SANs and validity do not
/// need to be hidden behind a reveal toggle.
fn certificate_cards(
    data: &serde_json::Map<String, serde_json::Value>,
    cx: &App,
) -> Vec<AnyElement> {
    let p = palette(cx);
    let now = cairn_kube::object::now_secs();
    let mut out: Vec<AnyElement> = Vec::new();
    for (key, value) in data {
        let encoded = value.as_str().unwrap_or("");
        let Some(text) = cairn_kube::object::decode_secret(encoded) else {
            continue;
        };
        let certificates = cairn_kube::certificate::parse_pem_certificates(&text);
        if certificates.is_empty() {
            continue;
        }
        let mut cards: Vec<AnyElement> = Vec::new();
        for certificate in &certificates {
            let validity = cairn_kube::certificate::validity_at(certificate, now);
            let (label, color) = match validity {
                cairn_kube::certificate::Validity::Valid => ("valid", p.success),
                cairn_kube::certificate::Validity::Expired => ("expired", p.danger),
                cairn_kube::certificate::Validity::NotYetValid => ("not yet valid", p.warning),
            };
            cards.push(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .p(px(8.0))
                    .rounded(px(RADIUS))
                    .border_1()
                    .border_color(p.border_soft)
                    .bg(p.panel)
                    .child(cert_row("Subject", &certificate.subject))
                    .child(cert_row("Issuer", &certificate.issuer))
                    .when(!certificate.san.is_empty(), |el| {
                        el.child(cert_row("SAN", &certificate.san.join(", ")))
                    })
                    .child(kv("Valid from", certificate.not_before_text.clone()))
                    .child(kv("Valid until", certificate.not_after_text.clone()))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .py_1()
                            .child(badge(label, color, None))
                            .when(certificate.is_ca, |el| {
                                el.child(badge("CA", p.warning, None))
                            }),
                    )
                    .child(kv_mono("Serial", certificate.serial.clone()))
                    .into_any_element(),
            );
        }
        out.push(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .mt(px(10.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(section_title(format!(
                            "Certificates · {key} · {}",
                            certificates.len()
                        )))
                        .child(div().flex_1())
                        .child(icon(IconName::ShieldCheck, 12.0, p.success)),
                )
                .children(cards)
                .into_any_element(),
        );
    }
    out
}

/// Certificate strings are long and must wrap: truncating a subject hides the
/// one field a person is comparing.
fn cert_row(key: &'static str, value: &str) -> AnyElement {
    div()
        .flex()
        .items_start()
        .gap_3()
        .py_1()
        .child(
            div()
                .w(px(148.0))
                .flex_shrink_0()
                .text_size(px(11.5))
                .text_color(gpui_kit::rgb(0x93a1b1))
                .child(key),
        )
        .child(
            div()
                .flex()
                .items_start()
                .gap_2()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_family(FONT_MONO)
                        .text_size(px(11.5))
                        .text_color(gpui_kit::rgb(0xdbe4ee))
                        .child(SharedString::from(value.to_string())),
                )
                .child(copy_button(
                    format!("copy-cert-{key}-{value}"),
                    value.to_string(),
                    gpui_kit::rgb(0x5b6775),
                )),
        )
        .into_any_element()
}

fn node_cpu(raw: &serde_json::Value, section: &str) -> i64 {
    jstr(raw, &format!("status.{section}.cpu"))
        .and_then(parse_cpu_millis)
        .or_else(|| jint(raw, &format!("status.{section}.cpu_millis")))
        .unwrap_or(0)
}

fn node_mem(raw: &serde_json::Value, section: &str) -> i64 {
    jstr(raw, &format!("status.{section}.memory"))
        .and_then(parse_memory_mib)
        .or_else(|| jint(raw, &format!("status.{section}.memory_mib")))
        .unwrap_or(0)
}

fn node_pods(raw: &serde_json::Value, section: &str) -> i64 {
    jstr(raw, &format!("status.{section}.pods"))
        .and_then(|pods| pods.parse().ok())
        .or_else(|| jint(raw, &format!("status.{section}.pods")))
        .unwrap_or(0)
}

fn node_disk(raw: &serde_json::Value, section: &str) -> i64 {
    jstr(raw, &format!("status.{section}.ephemeral-storage"))
        .and_then(parse_memory_mib)
        .unwrap_or(0)
}

fn format_count(value: i64) -> String {
    value.to_string()
}

fn node_usage_card(
    p: &cairn_ui::theme::Palette,
    usage: (i64, i64, i64),
    allocatable: (i64, i64, i64),
    capacity: (i64, i64, i64),
    requests: (i64, i64),
    limits: (i64, i64),
    cpu_series: &[f32],
    mem_series: &[f32],
    pod_series: &[f32],
    cpu_chart: &MetricChartData<'_>,
    mem_chart: &MetricChartData<'_>,
) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(px(5.0))
        .p(px(9.0))
        .mb(px(6.0))
        .rounded(px(RADIUS))
        .bg(p.elevated)
        .border_1()
        .border_color(p.border)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(5.0))
                .child(icon(IconName::Gauge, 11.0, p.text_faint))
                .child(
                    div()
                        .text_size(px(9.5))
                        .text_color(p.text_faint)
                        .child("Node totals"),
                )
                .child(div().flex_1())
                .child(
                    div()
                        .text_size(px(9.0))
                        .text_color(p.text_faint)
                        .child("usage · allocatable · capacity"),
                ),
        )
        .child(node_metric_line(
            p,
            "CPU",
            usage.0,
            allocatable.0,
            capacity.0,
            requests.0,
            limits.0,
            cpu_series,
            p.accent,
            format_cpu,
            Some(cpu_chart),
        ))
        .child(node_metric_line(
            p,
            "MEM",
            usage.1,
            allocatable.1,
            capacity.1,
            requests.1,
            limits.1,
            mem_series,
            p.purple,
            format_mem,
            Some(mem_chart),
        ))
        .child(node_metric_line(
            p,
            "PODS",
            usage.2,
            allocatable.2,
            capacity.2,
            0,
            0,
            pod_series,
            p.success,
            format_count,
            None,
        ))
        .into_any_element()
}

fn node_metric_line(
    p: &cairn_ui::theme::Palette,
    label: &str,
    usage: i64,
    allocatable: i64,
    capacity: i64,
    request: i64,
    limit: i64,
    series: &[f32],
    color: gpui_kit::Rgba,
    format: fn(i64) -> String,
    chart: Option<&MetricChartData<'_>>,
) -> AnyElement {
    let scale = capacity
        .max(allocatable)
        .max(usage)
        .max(request)
        .max(limit)
        .max(1) as f32;
    let fraction = (usage as f32 / scale).clamp(0.0, 1.0);
    let request_at = (request > 0).then(|| request as f32 / scale);
    let limit_at = (limit > 0).then(|| limit as f32 / scale);
    let capacity_at = (capacity > 0).then(|| capacity as f32 / scale);
    let allocatable_at = (allocatable > 0).then(|| allocatable as f32 / scale);
    let expand_button = chart.map(|chart| chart_toggle(p, chart));
    let panel = chart
        .filter(|chart| chart.expanded)
        .map(|chart| metric_chart_panel(p, chart));
    div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(5.0))
                .child(
                    div()
                        .w(px(32.0))
                        .text_size(px(8.5))
                        .text_color(p.text_faint)
                        .child(selectable_text(
                            "metric-label",
                            label,
                            8.5,
                            p.text_faint,
                            false,
                            gpui_kit::FontWeight::NORMAL,
                        )),
                )
                .child(
                    div()
                        .w(px(62.0))
                        .font_family(FONT_MONO)
                        .text_size(px(10.0))
                        .text_color(color)
                        .child(selectable_text(
                            "metric-value",
                            format(usage),
                            10.0,
                            color,
                            true,
                            gpui_kit::FontWeight::NORMAL,
                        )),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(8.5))
                        .text_color(p.text_faint)
                        .child(format!(
                            "alloc {} · cap {} · req {} · lim {}",
                            format(allocatable),
                            format(capacity),
                            if request > 0 { format(request) } else { "—".into() },
                            if limit > 0 { format(limit) } else { "—".into() },
                        )),
                )
                .child(mini_sparkline(series, color, p))
                .when_some(expand_button, |el, button| el.child(button)),
        )
        .child(
            div()
                .relative()
                .flex()
                .h(px(5.0))
                .w_full()
                .rounded(px(2.0))
                .bg(p.border)
                .child(
                    div()
                        .h(px(5.0))
                        .rounded(px(2.0))
                        .bg(color)
                        .w(relative(fraction)),
                )
                .when_some(allocatable_at, |el, at| {
                    el.child(
                        div()
                            .absolute()
                            .left(relative(at))
                            .top(px(-2.0))
                            .w(px(1.0))
                            .h(px(9.0))
                            .bg(p.success),
                    )
                })
                .when_some(request_at, |el, at| {
                    el.child(
                        div()
                            .absolute()
                            .left(relative(at))
                            .top(px(-2.0))
                            .w(px(1.0))
                            .h(px(9.0))
                            .bg(p.info),
                    )
                })
                .when_some(limit_at, |el, at| {
                    el.child(
                        div()
                            .absolute()
                            .left(relative(at))
                            .top(px(-2.0))
                            .w(px(1.0))
                            .h(px(9.0))
                            .bg(p.warning),
                    )
                })
                .when_some(capacity_at, |el, at| {
                    el.child(
                        div()
                            .absolute()
                            .left(relative(at))
                            .top(px(-2.0))
                            .w(px(1.0))
                            .h(px(9.0))
                            .bg(p.text_muted),
                    )
                }),
        )
        .when_some(panel, |el, panel| el.child(panel))
        .into_any_element()
}

fn short_age(timestamp: &str) -> String {
    let Some(seconds) = parse_rfc3339(timestamp) else {
        return timestamp.to_string();
    };
    let delta = (now_secs() - seconds).max(0);
    if delta >= 86_400 {
        format!("{}d ago", delta / 86_400)
    } else if delta >= 3_600 {
        format!("{}h ago", delta / 3_600)
    } else if delta >= 60 {
        format!("{}m ago", delta / 60)
    } else {
        format!("{delta}s ago")
    }
}

fn parse_containers(raw: &serde_json::Value) -> Vec<ContainerInfo> {
    let mut statuses: Vec<&serde_json::Value> = jarr(raw, "status.containerStatuses").iter().collect();
    statuses.extend(jarr(raw, "status.initContainerStatuses").iter());
    let mut containers = Vec::new();

    for (init, path) in [(false, "spec.containers"), (true, "spec.initContainers")] {
        for (index, spec) in jarr(raw, path).iter().enumerate() {
            let name = jstr(spec, "name").unwrap_or("container").to_string();
            let status = statuses
                .iter()
                .find(|status| jstr(status, "name") == Some(name.as_str()))
                .copied();
            let state_obj = status
                .and_then(|status| status.get("state"))
                .and_then(serde_json::Value::as_object);
            let state = state_obj
                .and_then(|state| state.keys().next())
                .cloned()
                .unwrap_or_else(|| "unknown".into());
            let state_value = state_obj.and_then(|object| object.get(&state));
            let started = state_value
                .and_then(|value| jstr(value, "startedAt"))
                .map(str::to_string);
            let state_detail = match state.as_str() {
                "waiting" => state_value
                    .and_then(|value| jstr(value, "reason"))
                    .map(str::to_string),
                "terminated" => Some(format!(
                    "{} (exit {})",
                    state_value
                        .and_then(|value| jstr(value, "reason"))
                        .unwrap_or("terminated"),
                    state_value.and_then(|value| jint(value, "exitCode")).unwrap_or(0)
                )),
                "running" => started.map(|started| format!("started {}", short_age(&started))),
                _ => None,
            };

            let last_state = status
                .and_then(|status| status.get("lastState"))
                .and_then(serde_json::Value::as_object)
                .and_then(|state| {
                    let kind = state.keys().next()?;
                    let value = state.get(kind)?;
                    let reason = jstr(value, "reason").unwrap_or(kind);
                    Some(match jint(value, "exitCode") {
                        Some(exit) => format!("{reason} (exit {exit})"),
                        None => reason.to_string(),
                    })
                });

            let ports = jarr(spec, "ports")
                .iter()
                .filter_map(|port| {
                    let number = jint(port, "containerPort")?;
                    Some(format!(
                        "{number}/{}",
                        jstr(port, "protocol").unwrap_or("TCP")
                    ))
                })
                .collect::<Vec<_>>();
            let probes = [
                ("liveness", "livenessProbe"),
                ("readiness", "readinessProbe"),
                ("startup", "startupProbe"),
            ]
            .iter()
            .filter(|(_, path)| spec.get(*path).is_some())
            .map(|(name, _)| *name)
            .collect::<Vec<_>>();
            let command = ["command", "args"]
                .iter()
                .flat_map(|path| jarr(spec, path).iter().filter_map(|part| part.as_str()))
                .collect::<Vec<_>>()
                .join(" ");
            let command = (!command.is_empty()).then_some(command);
            let metric = raw
                .get("metrics")
                .and_then(|metrics| metrics.get("containers"))
                .and_then(|containers| containers.get(&name));

            containers.push(ContainerInfo {
                name,
                init,
                default: !init && index == 0,
                image: jstr(spec, "image")
                    .or_else(|| status.and_then(|status| jstr(status, "image")))
                    .unwrap_or("—")
                    .to_string(),
                image_pull: jstr(spec, "imagePullPolicy")
                    .unwrap_or("IfNotPresent")
                    .to_string(),
                ready: status.and_then(|status| jbool(status, "ready")).unwrap_or(false),
                restarts: status.and_then(|status| jint(status, "restartCount")).unwrap_or(0),
                state,
                state_detail,
                last_state,
                ports,
                mounts: jarr(spec, "volumeMounts")
                    .iter()
                    .filter_map(|mount| {
                        let path = jstr(mount, "mountPath")?;
                        let read_only = jbool(mount, "readOnly").unwrap_or(false);
                        Some(format!("{path}{}", if read_only { " (ro)" } else { "" }))
                    })
                    .collect(),
                probes,
                command,
                requests_cpu: jstr(spec, "resources.requests.cpu")
                    .and_then(parse_cpu_millis)
                    .unwrap_or(0),
                requests_mem: jstr(spec, "resources.requests.memory")
                    .and_then(parse_memory_mib)
                    .unwrap_or(0),
                limits_cpu: jstr(spec, "resources.limits.cpu")
                    .and_then(parse_cpu_millis)
                    .unwrap_or(0),
                limits_mem: jstr(spec, "resources.limits.memory")
                    .and_then(parse_memory_mib)
                    .unwrap_or(0),
                usage_cpu: metric
                    .and_then(|metric| metric.get("cpu_millis"))
                    .and_then(serde_json::Value::as_i64)
                    .unwrap_or(0),
                usage_mem: metric
                    .and_then(|metric| metric.get("memory_mib"))
                    .and_then(serde_json::Value::as_i64)
                    .unwrap_or(0),
            });
        }
    }
    containers
}

fn pod_usage_card(
    p: &cairn_ui::theme::Palette,
    usage: (i64, i64),
    requests: (i64, i64),
    limits: (i64, i64),
    cpu_series: &[f32],
    mem_series: &[f32],
    cpu_chart: &MetricChartData<'_>,
    mem_chart: &MetricChartData<'_>,
) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(px(5.0))
        .p(px(9.0))
        .mb(px(6.0))
        .rounded(px(RADIUS))
        .bg(p.elevated)
        .border_1()
        .border_color(p.border)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(5.0))
                .child(icon(IconName::Gauge, 11.0, p.text_faint))
                .child(
                    div()
                        .text_size(px(9.5))
                        .text_color(p.text_faint)
                        .child("Pod totals"),
                )
                .child(div().flex_1())
                .child(
                    div()
                        .text_size(px(9.0))
                        .text_color(p.text_faint)
                        .child("usage · requests · limits"),
                ),
        )
        .child(metric_line(
            p,
            "CPU",
            usage.0,
            requests.0,
            limits.0,
            cpu_series,
            p.accent,
            format_cpu,
            Some(cpu_chart),
        ))
        .child(metric_line(
            p,
            "MEM",
            usage.1,
            requests.1,
            limits.1,
            mem_series,
            p.purple,
            format_mem,
            Some(mem_chart),
        ))
        .into_any_element()
}

fn container_card(
    p: &cairn_ui::theme::Palette,
    container: &ContainerInfo,
    cpu_series: &[f32],
    mem_series: &[f32],
    cpu_chart: &MetricChartData<'_>,
    mem_chart: &MetricChartData<'_>,
) -> AnyElement {
    let state_color = match container.state.as_str() {
        "running" if container.ready => p.success,
        "running" => p.warning,
        "waiting" => p.warning,
        "terminated" => p.danger,
        _ => p.text_faint,
    };
    let detail = match (&container.state_detail, container.restarts) {
        (Some(detail), _) => detail.clone(),
        (None, 0) => String::new(),
        (None, restarts) => format!("{restarts} restarts"),
    };
    let facts = {
        let mut facts = Vec::new();
        if !container.ports.is_empty() {
            facts.push(format!("ports {}", container.ports.join(" ")));
        }
        if !container.mounts.is_empty() {
            let shown = container
                .mounts
                .iter()
                .take(2)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ");
            let suffix = if container.mounts.len() > 2 { " …" } else { "" };
            facts.push(format!("mounts {shown}{suffix}"));
        }
        if !container.probes.is_empty() {
            facts.push(format!("{} probes", container.probes.join("+")));
        }
        facts.join(" · ")
    };

    div()
        .flex()
        .flex_col()
        .gap(px(3.0))
        .p(px(9.0))
        .mb(px(6.0))
        .rounded(px(RADIUS))
        .bg(p.elevated)
        .border_1()
        .border_color(p.border)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(dot(state_color, 6.0))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .child(container.name.clone()),
                )
                .when(container.default, |el| el.child(badge("default", p.accent, None)))
                .when(container.init, |el| el.child(badge("init", p.info, None)))
                .child(div().flex_1())
                .child(badge(
                    if container.ready { "ready" } else { "not ready" },
                    if container.ready { p.success } else { p.warning },
                    None,
                ))
                .when(container.restarts > 0, |el| {
                    el.child(
                        div()
                            .text_size(px(9.0))
                            .text_color(p.warning)
                            .child(format!("{} restarts", container.restarts)),
                    )
                }),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(5.0))
                .text_size(px(9.5))
                .text_color(p.text_muted)
                .child(container.state.clone())
                .when(!detail.is_empty(), |el| {
                    el.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(p.text_faint)
                            .child(detail),
                    )
                }),
        )
        .when_some(container.last_state.clone(), |el, last| {
            el.child(
                div()
                    .text_size(px(9.0))
                    .text_color(p.warning)
                    .child(format!("last: {last}")),
            )
        })
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(5.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(FONT_MONO)
                        .text_size(px(9.5))
                        .text_color(p.text_faint)
                        .child(container.image.clone()),
                )
                .when(container.image_pull != "IfNotPresent", |el| {
                    el.child(badge(container.image_pull.clone(), p.info, None))
                }),
        )
        .when(!facts.is_empty(), |el| {
            el.child(
                div()
                    .truncate()
                    .text_size(px(9.0))
                    .text_color(p.text_faint)
                    .child(facts),
            )
        })
        .when_some(container.command.clone(), |el, command| {
            el.child(
                div()
                    .truncate()
                    .font_family(FONT_MONO)
                    .text_size(px(9.0))
                    .text_color(p.text_faint)
                    .child(command),
            )
        })
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(3.0))
                .mt(px(3.0))
                .child(metric_line(
                    p,
                    "CPU",
                    container.usage_cpu,
                    container.requests_cpu,
                    container.limits_cpu,
                    cpu_series,
                    p.accent,
                    format_cpu,
                    Some(cpu_chart),
                ))
                .child(metric_line(
                    p,
                    "MEM",
                    container.usage_mem,
                    container.requests_mem,
                    container.limits_mem,
                    mem_series,
                    p.purple,
                    format_mem,
                    Some(mem_chart),
                )),
        )
        .into_any_element()
}

fn metric_line(
    p: &cairn_ui::theme::Palette,
    label: &str,
    usage: i64,
    request: i64,
    limit: i64,
    series: &[f32],
    color: gpui_kit::Rgba,
    format: fn(i64) -> String,
    chart: Option<&MetricChartData<'_>>,
) -> AnyElement {
    let capacity = if limit > 0 {
        limit
    } else if request > 0 {
        request
    } else {
        usage.max(1)
    };
    let scale = capacity.max(usage).max(request).max(limit).max(1) as f32;
    let fraction = (usage as f32 / scale).clamp(0.0, 1.0);
    let request_at = (request > 0).then(|| request as f32 / scale);
    let limit_at = (limit > 0).then(|| limit as f32 / scale);
    let expand_button = chart.map(|chart| chart_toggle(p, chart));
    let panel = chart
        .filter(|chart| chart.expanded)
        .map(|chart| metric_chart_panel(p, chart));
    let detail = if request > 0 || limit > 0 {
        format!(
            "req {} · lim {}",
            if request > 0 { format(request) } else { "—".into() },
            if limit > 0 { format(limit) } else { "—".into() }
        )
    } else {
        "no requests or limits".into()
    };

    div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(5.0))
                .child(
                    div()
                        .w(px(28.0))
                        .text_size(px(8.5))
                        .text_color(p.text_faint)
                        .child(selectable_text(
                            "metric-label",
                            label,
                            8.5,
                            p.text_faint,
                            false,
                            gpui_kit::FontWeight::NORMAL,
                        )),
                )
                .child(
                    div()
                        .w(px(62.0))
                        .font_family(FONT_MONO)
                        .text_size(px(10.0))
                        .text_color(color)
                        .child(selectable_text(
                            "metric-value",
                            format(usage),
                            10.0,
                            color,
                            true,
                            gpui_kit::FontWeight::NORMAL,
                        )),
                )
                .child(
                    div()
                        .min_w_0()
                        .max_w(px(76.0))
                        .truncate()
                        .text_size(px(8.5))
                        .text_color(p.text_faint)
                        .child(detail),
                )
                .child(div().flex_1())
                .child(mini_sparkline(series, color, p))
                .when_some(expand_button, |el, button| el.child(button)),
        )
        .child(
            div()
                .relative()
                .flex()
                .h(px(5.0))
                .w_full()
                .rounded(px(2.0))
                .bg(p.border)
                .child(
                    div()
                        .h(px(5.0))
                        .rounded(px(2.0))
                        .bg(color)
                        .w(relative(fraction)),
                )
                .when_some(request_at, |el, at| {
                    el.child(
                        div()
                            .absolute()
                            .left(relative(at))
                            .top(px(-2.0))
                            .w(px(1.0))
                            .h(px(9.0))
                            .bg(p.info),
                    )
                })
                .when_some(limit_at, |el, at| {
                    el.child(
                        div()
                            .absolute()
                            .left(relative(at))
                            .top(px(-2.0))
                            .w(px(1.0))
                            .h(px(9.0))
                            .bg(p.warning),
                    )
                }),
        )
        .when_some(panel, |el, panel| el.child(panel))
        .into_any_element()
}

fn network_card(
    p: &cairn_ui::theme::Palette,
    rx: Option<i64>,
    tx: Option<i64>,
    rx_series: &[f32],
    tx_series: &[f32],
    rx_chart: &MetricChartData<'_>,
    tx_chart: &MetricChartData<'_>,
) -> AnyElement {
    let line = |label: &'static str,
                value: Option<i64>,
                series: &[f32],
                color,
                chart: &MetricChartData<'_>| {
        let panel = chart.expanded.then(|| metric_chart_panel(p, chart));
        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .child(
                        div()
                            .w(px(28.0))
                            .text_size(px(8.5))
                            .text_color(p.text_faint)
                            .child(selectable_text(
                                "net-label",
                                label,
                                8.5,
                                p.text_faint,
                                false,
                                gpui_kit::FontWeight::NORMAL,
                            )),
                    )
                    .child(
                        div()
                            .w(px(78.0))
                            .font_family(FONT_MONO)
                            .text_size(px(10.0))
                            .text_color(if value.is_some() { color } else { p.text_faint })
                            .child(selectable_text(
                                "net-value",
                                value.map(format_rate).unwrap_or_else(|| "—".into()),
                                10.0,
                                if value.is_some() { color } else { p.text_faint },
                                true,
                                gpui_kit::FontWeight::NORMAL,
                            )),
                    )
                    .child(div().flex_1())
                    .child(mini_sparkline(series, color, p))
                    .child(chart_toggle(p, chart)),
            )
            .when_some(panel, |el, panel| el.child(panel))
            .into_any_element()
    };
    div()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .p(px(9.0))
        .mb(px(6.0))
        .rounded(px(RADIUS))
        .bg(p.elevated)
        .border_1()
        .border_color(p.border)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(5.0))
                .child(icon(IconName::Network, 11.0, p.text_faint))
                .child(
                    div()
                        .text_size(px(9.5))
                        .text_color(p.text_faint)
                        .child("Network"),
                )
                .child(div().flex_1())
                .when(rx.is_none() && tx.is_none(), |el| {
                    el.child(
                        div()
                            .text_size(px(8.5))
                            .text_color(p.text_faint)
                            .child("not exposed by this provider"),
                    )
                }),
        )
        .child(line("In", rx, rx_series, p.cyan, rx_chart))
        .child(line("Out", tx, tx_series, p.purple, tx_chart))
        .into_any_element()
}

fn chart_handlers(
    cx: &mut gpui_kit::Context<DetailView>,
) -> (ExpandHandler, RangeHandler) {
    let expand = cx.entity().downgrade();
    let on_expand: ExpandHandler = std::rc::Rc::new(move |slot, _, cx| {
        let _ = expand.update(cx, |this, cx| this.toggle_metric_chart(slot, cx));
    });
    let range = cx.entity().downgrade();
    let on_range: RangeHandler = std::rc::Rc::new(move |slot, next, cx| {
        let _ = range.update(cx, |this, cx| this.set_chart_range(slot, next, cx));
    });
    (on_expand, on_range)
}

/// Live container samples do not carry timestamps; space the stored tail at
/// the same 30 second cadence the Pod history uses so the chart has a real
/// time axis while Prometheus is absent.
fn live_series_points(series: &[f32]) -> Vec<(u64, f32)> {
    let now = now_secs().max(0) as u64;
    let len = series.len();
    series
        .iter()
        .enumerate()
        .map(|(index, value)| {
            let age = ((len - 1 - index) as u64).saturating_mul(30);
            (now.saturating_sub(age), *value)
        })
        .collect()
}

fn pod_history_points(
    kind: MetricKind,
    history: &cairn_kube::prometheus::PodHistory,
) -> Vec<(u64, f32)> {
    let series = match kind {
        MetricKind::Cpu => &history.cpu,
        MetricKind::Mem => &history.memory,
        MetricKind::Rx => &history.rx,
        MetricKind::Tx => &history.tx,
    };
    series
        .iter()
        .map(|(at, value)| (*at, *value as f32))
        .collect()
}

fn metric_points(history: &[MetricHistoryPoint], kind: MetricKind) -> Vec<(u64, f32)> {
    history
        .iter()
        .filter_map(|point| kind.value(point).map(|value| (point.at, value)))
        .collect()
}

fn dash_glyph(color: gpui_kit::Rgba) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap(px(1.5))
        .child(div().w(px(3.0)).h(px(1.5)).bg(color))
        .child(div().w(px(3.0)).h(px(1.5)).bg(color))
        .child(div().w(px(3.0)).h(px(1.5)).bg(color))
        .into_any_element()
}

fn chart_glyph(color: gpui_kit::Rgba) -> AnyElement {
    let dot = |left: f32, bottom: f32| {
        div()
            .absolute()
            .left(px(left))
            .bottom(px(bottom))
            .w(px(2.0))
            .h(px(2.0))
            .rounded(px(1.0))
            .bg(color)
    };
    div()
        .relative()
        .w(px(13.0))
        .h(px(13.0))
        .child(
            div()
                .absolute()
                .left(px(0.0))
                .bottom(px(0.0))
                .w(px(13.0))
                .h(px(1.0))
                .bg(color),
        )
        .child(
            div()
                .absolute()
                .left(px(0.0))
                .bottom(px(0.0))
                .w(px(1.0))
                .h(px(13.0))
                .bg(color),
        )
        .child(dot(2.0, 2.0))
        .child(dot(4.0, 5.0))
        .child(dot(6.0, 4.0))
        .child(dot(8.0, 8.0))
        .child(dot(10.0, 7.0))
        .child(dot(12.0, 10.0))
        .into_any_element()
}

fn chart_toggle(p: &cairn_ui::theme::Palette, chart: &MetricChartData<'_>) -> AnyElement {
    let on_expand = chart.on_expand.clone();
    let slot = chart.slot.clone();
    let kind = chart.kind;
    let color = if chart.expanded { p.accent } else { p.text_muted };
    div()
        .id(SharedString::from(format!("{}-toggle", chart.id)))
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .w(px(26.0))
        .h(px(26.0))
        .rounded(px(5.0))
        .cursor_pointer()
        .hover(|el| el.bg(p.hover))
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            on_expand(slot.clone(), window, cx)
        })
        .child(chart_glyph(color))
        .into_any_element()
}

fn metric_chart_panel(p: &cairn_ui::theme::Palette, chart: &MetricChartData<'_>) -> AnyElement {
    let now = now_secs().max(0) as u64;
    let cutoff = now.saturating_sub(chart.range.seconds());
    let points: Vec<(String, f32)> = chart
        .points
        .iter()
        .filter(|(at, _)| *at >= cutoff)
        .map(|(at, value)| (chart_time(*at), *value))
        .collect();
    let peak = points
        .iter()
        .map(|(_, value)| *value)
        .chain(chart.overlays.iter().map(|overlay| overlay.value as f32))
        .fold(0.0f32, f32::max);
    let ceiling = if chart.ceiling > 0 {
        (chart.ceiling as f32).max(peak * 1.05).max(1.0)
    } else {
        (peak * 1.15).max(1.0)
    };
    let legend: Vec<AnyElement> = chart
        .overlays
        .iter()
        .map(|overlay| {
            div()
                .flex()
                .items_center()
                .gap(px(3.0))
                .child(dash_glyph(overlay.color))
                .child(
                    div()
                        .text_size(px(8.0))
                        .text_color(p.text_faint)
                        .child(format!(
                            "{} {}",
                            overlay.label,
                            kind_format(chart.kind, overlay.value)
                        )),
                )
                .into_any_element()
        })
        .collect();
    let on_range = chart.on_range.clone();
    let chart_slot = chart.slot.clone();
    let kind = chart.kind;
    let chips: Vec<AnyElement> = ChartRange::ALL
        .iter()
        .map(|range| {
            let active = *range == chart.range;
            let on_range = on_range.clone();
            let chip_slot = chart_slot.clone();
            let range = *range;
            div()
                .id(SharedString::from(format!("{}-range-{}", chart.id, range.label())))
                .px(px(5.0))
                .py(px(2.0))
                .rounded(px(4.0))
                .cursor_pointer()
                .text_size(px(8.5))
                .text_color(if active { p.text } else { p.text_faint })
                .bg(if active { p.accent_soft } else { p.elevated })
                .hover(|el| el.bg(p.hover))
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    on_range(chip_slot.clone(), range, cx)
                })
                .child(range.label())
                .into_any_element()
        })
        .collect();
    let body = if points.is_empty() {
        div()
            .flex()
            .items_center()
            .justify_center()
            .h(px(130.0))
            .text_size(px(9.0))
            .text_color(p.text_faint)
            .child("No samples in this range yet")
            .into_any_element()
    } else {
        // Request, limit and capacity are constant thresholds. Draw them as
        // coloured dashed rules over the plot so each line keeps the colour of
        // its legend entry; the chart primitive's own reference line is fixed
        // to the muted foreground colour.
        let series = LineChart::new(points.clone())
            .id(chart.id.clone())
            .x(|point| point.0.clone())
            .y(|point| point.1)
            .stroke(kind_color(kind, p))
            .y_domain(0.0, ceiling)
            .y_axis(true)
            .y_tick_count(3)
            .y_tick_format(move |value| kind.format(value))
            .tooltip_value(move |_, value| kind.format(value).into())
            .name(kind.label())
            // Spread a fixed number of labels from first to last sample.
            // `tick_margin(4)` labels only every fourth point, so fewer than
            // four points — e.g. live fallback while a range query is in
            // flight — produced no X-axis time ticks at all.
            .x_tick_count(5)
            .appear(false);
        // The chart's plot area: 130 px tall, 18 px reserved for the x axis,
        // 10 px padding at the top, and the value-axis gutter on the left.
        let plot_left = [0.0f64, ceiling as f64 * 0.5, ceiling as f64]
            .into_iter()
            .map(|value| kind.format(value).chars().count() as f32 * 5.8 + 4.0)
            .fold(32.0f32, f32::max);
        let mut plot = div()
            .relative()
            .h(px(130.0))
            .w_full()
            .child(series);
        for overlay in chart.overlays {
            let fraction = (overlay.value as f32 / ceiling).clamp(0.0, 1.0);
            let top = 112.0 - fraction * 102.0;
            plot = plot.child(
                div()
                    .absolute()
                    .left(px(plot_left))
                    .right(px(0.0))
                    .top(px(top))
                    // A zero-height box has no border quad to paint; one pixel
                    // is the thinnest rule GPUI actually rasterises.
                    .h(px(2.0))
                    .border_t_2()
                    .border_dashed()
                    .border_color(overlay.color),
            );
        }
        plot.into_any_element()
    };
    div()
        .flex()
        .flex_col()
        .gap(px(3.0))
        .mt(px(2.0))
        .pt(px(4.0))
        .border_t_1()
        .border_color(p.border.opacity(0.6))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(3.0))
                .child(
                    div()
                        .text_size(px(8.5))
                        .text_color(p.text_faint)
                        .child(format!("{} · last {}", kind.label(), chart.range.label())),
                )
                .child(div().flex_1())
                .children(chips),
        )
        .when(!legend.is_empty(), |el| {
            el.child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(px(8.0))
                    .children(legend),
            )
        })
        .child(body)
        .into_any_element()
}

fn chart_time(at: u64) -> String {
    use chrono::TimeZone;
    chrono::Local
        .timestamp_opt(at as i64, 0)
        .single()
        .map(|time| time.format("%H:%M").to_string())
        .unwrap_or_else(|| "—".into())
}

fn kind_format(kind: MetricKind, value: i64) -> String {
    match kind {
        MetricKind::Cpu => format_cpu_usage(value),
        MetricKind::Mem => format_mem(value),
        MetricKind::Rx | MetricKind::Tx => format_rate(value),
    }
}

fn kind_color(kind: MetricKind, p: &cairn_ui::theme::Palette) -> gpui_kit::Rgba {
    match kind {
        MetricKind::Cpu => p.accent,
        MetricKind::Mem => p.purple,
        MetricKind::Rx => p.cyan,
        MetricKind::Tx => p.purple,
    }
}

fn mini_sparkline(
    series: &[f32],
    color: gpui_kit::Rgba,
    p: &cairn_ui::theme::Palette,
) -> AnyElement {
    if series.len() < 2 {
        return div()
            .w(px(72.0))
            .text_size(px(8.0))
            .text_color(p.text_faint)
            .child("…")
            .into_any_element();
    }
    let peak = series.iter().cloned().fold(1.0f32, f32::max);
    div()
        .flex()
        .flex_shrink_0()
        .items_end()
        .gap(px(1.0))
        .w(px(44.0))
        .h(px(15.0))
        .children(series.iter().take(24).map(|point| {
            let height = ((point / peak) * 15.0).clamp(1.0, 15.0);
            div()
                .flex_1()
                .h(px(height))
                .rounded_t(px(1.0))
                .bg(color.opacity(0.55))
                .into_any_element()
        }))
        .into_any_element()
}

/// The API path of one object, for the actions that write.
fn live_path(resource: &Resource) -> Option<String> {
    let api = cairn_kube::api::api_for(resource.kind)?;
    Some(format!(
        "{}/{}",
        api.path(resource.namespace.as_deref()),
        resource.name
    ))
}

/// Deployments scale through their `/scale` subresource.
fn scale_path(object_path: &str) -> String {
    format!("{object_path}/scale")
}

fn short_uid(uid: &str) -> String {
    if uid.chars().count() > 20 {
        let head: String = uid.chars().take(8).collect();
        let tail: String = uid.chars().skip(uid.chars().count() - 6).collect();
        format!("{head}…{tail}")
    } else {
        uid.to_string()
    }
}

/// One structured fact, in the monospaced form used by rules, routes and
/// endpoints. Colour is inherited so the same line works in either theme.
fn mono_line(text: impl Into<SharedString>) -> AnyElement {
    div()
        .text_size(px(10.5))
        .font_family(FONT_MONO)
        .child(text.into())
        .into_any_element()
}

fn joined_strings(raw: &serde_json::Value, path: &str) -> String {
    let values: Vec<&str> = jarr(raw, path)
        .iter()
        .filter_map(|value| value.as_str())
        .collect();
    if values.is_empty() {
        "—".to_string()
    } else {
        values.join(", ")
    }
}

/// `name: 80→8080/TCP (node 30080)` — the shape `kubectl get svc` prints, plus
/// the node port when the Service is exposed on one.
#[derive(Clone, Debug)]
struct ForwardOption {
    label: String,
    target: String,
    port: u16,
    protocol: String,
}

/// The remote port prefilled when the header Forward button is clicked.
fn default_forward_port(resource: &Resource) -> u16 {
    port_forward_options(resource)
        .into_iter()
        .find(|option| option.protocol == "TCP")
        .map(|option| option.port)
        .unwrap_or(80)
}

/// Whether a forward target (`pod/name`, `service/name`, `svc/name`, or a
/// bare name) refers to the object called `name`.
fn forward_matches(target: &str, name: &str) -> bool {
    target == name || target.rsplit('/').next() == Some(name)
}

/// Ports offered for local forwarding. Pods and Services forward directly;
/// EndpointSlices resolve each endpoint's targetRef Pod so `kubectl
/// port-forward` has a Pod to attach to.
fn port_forward_options(resource: &Resource) -> Vec<ForwardOption> {
    let raw = resource.raw.as_ref();
    let mut options: Vec<ForwardOption> = Vec::new();
    let mut push = |label: String, target: String, port: u16, protocol: String| {
        if !options
            .iter()
            .any(|item| item.target == target && item.port == port && item.protocol == protocol)
        {
            options.push(ForwardOption {
                label,
                target,
                port,
                protocol,
            });
        }
    };
    match resource.kind {
        "Pod" => {
            for port in cairn_kube::ports::pod_ports(raw) {
                push(
                    format!("pod/{}", resource.name),
                    format!("pod/{}", resource.name),
                    port.port,
                    port.protocol,
                );
            }
        }
        "Service" => {
            for port in cairn_kube::ports::service_ports(raw) {
                push(
                    format!("service/{}", resource.name),
                    format!("svc/{}", resource.name),
                    port.port,
                    port.protocol,
                );
            }
        }
        "EndpointSlice" => {
            let ports = cairn_kube::ports::endpoint_slice_ports(raw);
            for endpoint in jarr(raw, "endpoints") {
                let target_ref = endpoint.get("targetRef");
                if target_ref.and_then(|target| jstr(target, "kind")) != Some("Pod") {
                    continue;
                }
                let Some(pod) = target_ref
                    .and_then(|target| jstr(target, "name"))
                    .filter(|name| !name.is_empty())
                else {
                    continue;
                };
                let address = jarr(endpoint, "addresses")
                    .first()
                    .and_then(|value| value.as_str())
                    .unwrap_or("endpoint");
                for port in &ports {
                    push(
                        format!("endpoint {address} → pod/{pod}"),
                        format!("pod/{pod}"),
                        port.port,
                        port.protocol.clone(),
                    );
                }
            }
        }
        _ => {}
    }
    options
}

fn service_ports(raw: &serde_json::Value) -> String {
    let ports: Vec<String> = jarr(raw, "spec.ports")
        .iter()
        .map(|port| {
            let name = jstr(port, "name")
                .filter(|name| !name.is_empty())
                .map(|name| format!("{name}: "))
                .unwrap_or_default();
            let target = jstr(port, "targetPort")
                .map(str::to_string)
                .or_else(|| jint(port, "targetPort").map(|value| value.to_string()))
                .unwrap_or_else(|| jint(port, "port").unwrap_or(0).to_string());
            let node = jint(port, "nodePort")
                .map(|value| format!(" (node {value})"))
                .unwrap_or_default();
            format!(
                "{name}{}→{}/{}{node}",
                jint(port, "port").unwrap_or(0),
                target,
                jstr(port, "protocol").unwrap_or("TCP")
            )
        })
        .collect();
    if ports.is_empty() {
        "—".to_string()
    } else {
        ports.join(" · ")
    }
}

fn action_button(
    id: &'static str,
    icon_name: IconName,
    label: &'static str,
    color: gpui_kit::Rgba,
    on_click: impl Fn(&gpui_kit::MouseDownEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap(px(5.0))
        .h(px(24.0))
        .px(px(7.0))
        .rounded(px(5.0))
        .border_1()
        .border_color(gpui_kit::rgb(0x1e2733))
        .cursor_pointer()
        .hover(|s| s.bg(gpui_kit::rgb(0x1a222d)))
        .on_mouse_down(MouseButton::Left, on_click)
        .child(icon(icon_name, 11.0, color))
        .child(
            div()
                .text_size(px(10.5))
                .text_color(gpui_kit::rgb(0x93a1b1))
                .child(label),
        )
        .into_any_element()
}

pub fn kind_icon(resource: &Resource) -> IconName {
    kind_icon_for(resource.kind)
}

pub fn kind_icon_for(kind: &str) -> IconName {
    match kind {
        "Pod" => IconName::Box,
        "Deployment" => IconName::Layers,
        "StatefulSet" => IconName::Database,
        "DaemonSet" => IconName::Server,
        "ReplicaSet" => IconName::Copy,
        "Job" | "CronJob" => IconName::Play,
        "Service" => IconName::Network,
        "Ingress" => IconName::Globe,
        "ConfigMap" => IconName::FileText,
        "Secret" => IconName::KeyRound,
        "Node" => IconName::Server,
        "Namespace" => IconName::Folder,
        "Event" => IconName::Bell,
        "PersistentVolumeClaim" | "PersistentVolume" => IconName::HardDrive,
        _ => IconName::Box,
    }
}

#[cfg(test)]
mod yaml_tests {
    use super::{jstr, parse_manifest};

    #[test]
    fn editor_artifacts_do_not_break_a_manifest() {
        let text = "\u{feff}---\napiVersion: apps/v1\nkind: Deployment\nmetadata:\n\tname: demo\nspec:\n  replicas: yes\n---\nkind: Other\n";
        let document = parse_manifest(text).expect("normalized manifest parses");
        assert_eq!(jstr(&document, "metadata.name"), Some("demo"));
        assert_eq!(jstr(&document, "kind"), Some("Deployment"));
    }

    #[test]
    fn registry_image_tags_stay_strings() {
        let text = "kind: Deployment\nspec:\n  template:\n    spec:\n      containers:\n        - image: registry.example:5000/team/app:v2.1\n";
        let document = parse_manifest(text).expect("image tag parses");
        let image = document["spec"]["template"]["spec"]["containers"][0]["image"].as_str();
        assert_eq!(image, Some("registry.example:5000/team/app:v2.1"));
    }

    #[test]
    fn broken_yaml_still_reports_an_error() {
        assert!(parse_manifest("kind: Deployment\nmetadata: [unterminated\n").is_err());
    }

    #[test]
    fn a_non_object_document_is_rejected() {
        assert!(parse_manifest("- one\n- two\n").is_err());
    }
}

#[cfg(test)]
mod chart_tests {
    use super::chart_time;

    #[test]
    fn chart_labels_are_clock_times_not_negative_relative_offsets() {
        let label = chart_time(1_767_000_000);
        assert!(label.contains(':'), "expected HH:MM, got {label}");
        assert!(!label.starts_with('-'), "expected a clock time, got {label}");
    }
}
