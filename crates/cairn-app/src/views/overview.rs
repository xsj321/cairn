//! The cluster overview: the first screen, and the one that has to answer
//! "is anything wrong?" in under a second.
use cairn_ui::theme::px;

use cairn_core::Context as CoreContext;
use cairn_kube::object::{
    Resource, Summary, format_cpu, format_mem, jint, jstr, node_cpu_capacity_millis,
    node_memory_capacity_mib,
};
use cairn_ui::theme::{FONT_MONO, RADIUS, palette};
use cairn_ui::widget::{badge, dot, empty, icon};
use gpui_kit::{
    AnyElement, App, MouseButton, Render, WeakEntity, Window, div, prelude::*, };
use gpui_kit::assets::IconName;

use crate::app::Cairn;
use crate::state::TabKind;

pub struct OverviewView {
    workbench: WeakEntity<Cairn>,
    #[allow(dead_code)]
    core: CoreContext,
}

impl OverviewView {
    pub fn new(
        workbench: WeakEntity<Cairn>,
        core: CoreContext,
        _cx: &mut gpui_kit::Context<Self>,
    ) -> OverviewView {
        OverviewView { workbench, core }
    }
}

impl Render for OverviewView {
    fn render(&mut self, _window: &mut Window, cx: &mut gpui_kit::Context<Self>) -> AnyElement {
        let p = palette(cx);
        let Some(wb) = self.workbench.upgrade() else {
            return div().into_any_element();
        };
        let (cluster, namespace) = {
            let state = wb.read(cx);
            (state.cluster(), state.workspace.namespace.clone())
        };
        let Some(cluster) = cluster else {
            // Nothing is loaded, so nothing can be shown. Say which of the two
            // reasons it is — never configured, or configured but unreachable —
            // because "empty cluster" is the one reading that would be a lie.
            let (title, hint) = wb.read(cx).workspace.disconnected_message();
            return div()
                .flex()
                .flex_1()
                .child(empty(IconName::CloudOff, title, hint))
                .into_any_element();
        };
        if !cluster.status().connected && cluster.store().version() == 0 {
            // Either the first pass is in flight, or it came back empty-handed.
            // Zeroed counters with "all ready" underneath them describe a
            // healthy empty cluster, which is the one thing this is not. A
            // cluster that *had* data keeps showing it: a stale snapshot beats
            // a blank screen, and the status bar carries the error.
            let (title, hint) = wb.read(cx).workspace.disconnected_message();
            return div()
                .flex()
                .flex_1()
                .child(empty(IconName::CloudOff, title, hint))
                .into_any_element();
        }
        let store = cluster.store();
        let summary: Summary = store.summary();
        let history = cluster.metrics_history();
        let provider = cluster.metrics_provider();
        let metrics_note = if provider.available {
            String::new()
        } else {
            match &provider.provider {
                Some(info) => format!("{} · no data", info.name),
                None => "no metrics provider".to_string(),
            }
        };
        let info = cluster.info().clone();
        let nodes = store.list("Node", None);
        let events = store.list("Event", None);
        let deployments = store.list("Deployment", namespace.as_deref());
        let pods = store.list("Pod", namespace.as_deref());

        let weak = self.workbench.clone();
        let open: std::rc::Rc<dyn Fn(TabKind, &mut Window, &mut App)> =
            std::rc::Rc::new(move |kind: TabKind, window: &mut Window, cx: &mut App| {
                let _ = weak.update(cx, |this, cx| this.open(kind, window, cx));
            });

        let mut cards: Vec<AnyElement> = Vec::new();
        cards.push(stat_card(
            cx,
            IconName::Server,
            "Nodes",
            format!("{} / {}", summary.nodes_ready, summary.nodes_total),
            if summary.nodes_ready == summary.nodes_total {
                "all ready".to_string()
            } else {
                format!("{} not ready", summary.nodes_total - summary.nodes_ready)
            },
            if summary.nodes_ready == summary.nodes_total {
                p.success
            } else {
                p.warning
            },
        ));
        cards.push(stat_card(
            cx,
            IconName::Box,
            "Pods",
            format!("{} / {}", summary.pods_running, summary.pods_total),
            format!("{} failing", summary.pods_failing),
            if summary.pods_failing > 0 { p.danger } else { p.success },
        ));
        cards.push(stat_card(
            cx,
            IconName::Layers,
            "Deployments",
            summary.deployments.to_string(),
            format!("{} unavailable", summary.deployments_unavailable),
            if summary.deployments_unavailable > 0 { p.warning } else { p.success },
        ));
        cards.push(usage_card(
            cx,
            IconName::Gauge,
            "CPU",
            format_cpu(summary.cpu_used),
            format!("of {} allocatable", format_cpu(summary.cpu_capacity)),
            p.accent,
            &history.points.iter().map(|point| point.cpu).collect::<Vec<_>>(),
            history.available,
            &metrics_note,
        ));
        cards.push(usage_card(
            cx,
            IconName::MemoryStick,
            "Memory",
            compact_mem(summary.mem_used),
            format!("of {}", format_mem(summary.mem_capacity)),
            p.purple,
            &history.points.iter().map(|point| point.mem).collect::<Vec<_>>(),
            history.available,
            &metrics_note,
        ));

        let node_rows: Vec<AnyElement> = nodes
            .iter()
            .map(|node| {
                let cpu = jint(&node.raw, "metrics.cpu_millis").unwrap_or(0);
                let cap = node_cpu_capacity_millis(&node.raw).max(1);
                let mem = jint(&node.raw, "metrics.memory_mib").unwrap_or(0);
                let mem_cap = node_memory_capacity_mib(&node.raw).max(1);
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .h(px(34.0))
                    .px(px(10.0))
                    .border_b_1()
                    .border_color(p.border_soft)
                    .child(dot(p.success, 6.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .whitespace_nowrap()
                            .text_size(px(11.5))
                            .child(node.name.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(10.0))
                            .text_color(p.text_faint)
                            .font_family(FONT_MONO)
                            .w(px(120.0))
                            .child(
                                jstr(&node.raw, "status.nodeInfo.kubeletVersion")
                                    .unwrap_or("—")
                                    .to_string(),
                            ),
                    )
                    .child(usage_bar(cx, cpu as f32 / cap as f32, p.accent, format_cpu(cpu)))
                    .child(usage_bar(cx, mem as f32 / mem_cap as f32, p.purple, format_mem(mem)))
                    .into_any_element()
            })
            .collect();

        let event_rows: Vec<AnyElement> = events
            .iter()
            .take(8)
            .map(|event| {
                let warning = jstr(&event.raw, "type") == Some("Warning");
                div()
                    .flex()
                    .items_start()
                    .gap(px(8.0))
                    .py(px(6.0))
                    .child(dot(if warning { p.warning } else { p.info }, 6.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(1.0))
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .child(jstr(&event.raw, "reason").unwrap_or("Event").to_string()),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(p.text_muted)
                                    .child(jstr(&event.raw, "message").unwrap_or("").to_string()),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(9.5))
                            .text_color(p.text_faint)
                            .child(event.age()),
                    )
                    .into_any_element()
            })
            .collect();

        let namespace_label = namespace.clone().unwrap_or_else(|| "All namespaces".into());
        let pods_total = pods.len();
        let deploying = deployments.len();

        div()
            .id("overview-scroll")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .occlude()
            .overflow_y_scroll()
            .p(px(16.0))
            .gap(px(14.0))
            .child(
                div()
                    .flex()
                    .items_end()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .child(
                                div()
                                    .text_size(px(17.0))
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .child(info.name.clone()),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .text_size(px(10.5))
                                    .text_color(p.text_faint)
                                    .font_family(FONT_MONO)
                                    .child(info.version.clone())
                                    .child("·")
                                    .child(info.server.clone())
                                    .child("·")
                                    .child(namespace_label.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(badge(
                                format!("{pods_total} pods · {deploying} deployments"),
                                p.text_muted,
                                Some(p.elevated),
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(10.0))
                    .children(cards),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap(px(12.0))
                    .items_start()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w(px(320.0))
                            .rounded(px(RADIUS))
                            .bg(p.panel)
                            .border_1()
                            .border_color(p.border)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .px(px(10.0))
                                    .h(px(32.0))
                                    .border_b_1()
                                    .border_color(p.border_soft)
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .child("Nodes"),
                                    )
                                    .child(
                                        div()
                                            .id("open-nodes")
                                            .text_size(px(10.0))
                                            .text_color(p.accent)
                                            .cursor_pointer()
                                            .on_mouse_down(MouseButton::Left, {
                                                let open = open.clone();
                                                move |_, window, cx| {
                                                    open(
                                                        TabKind::Resources {
                                                            kind: "Node",
                                                            namespace: None,
                                                        },
                                                        window,
                                                        cx,
                                                    )
                                                }
                                            })
                                            .child("open →"),
                                    ),
                            )
                            .children(node_rows),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .w(px(340.0))
                            .flex_shrink_0()
                            .rounded(px(RADIUS))
                            .bg(p.panel)
                            .border_1()
                            .border_color(p.border)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .px(px(10.0))
                                    .h(px(32.0))
                                    .border_b_1()
                                    .border_color(p.border_soft)
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                                            .child("Recent events"),
                                    )
                                    .child(
                                        div()
                                            .id("open-events")
                                            .text_size(px(10.0))
                                            .text_color(p.accent)
                                            .cursor_pointer()
                                            .on_mouse_down(MouseButton::Left, {
                                                let open = open.clone();
                                                move |_, window, cx| open(TabKind::Events, window, cx)
                                            })
                                            .child("all →"),
                                    ),
                            )
                            .child(div().flex().flex_col().px(px(10.0)).children(event_rows)),
                    ),
            )
            .into_any_element()
    }
}

/// A memory figure short enough for a stat card: `122 GiB`, not `121.7 GiB`.
fn compact_mem(mib: i64) -> String {
    if mib >= 1024 {
        format!("{:.0} GiB", mib as f64 / 1024.0)
    } else {
        format!("{mib} MiB")
    }
}

fn sparkline(
    cx: &App,
    series: &[f32],
    color: gpui_kit::Rgba,
    available: bool,
    unavailable: &str,
) -> AnyElement {
    let p = palette(cx);
    if !available {
        let note = if unavailable.is_empty() {
            "no metrics"
        } else {
            unavailable
        };
        return div()
            .flex()
            .items_center()
            .h(px(20.0))
            .text_size(px(9.5))
            .text_color(p.text_faint)
            .child(note.to_string())
            .into_any_element();
    }
    if series.len() < 2 {
        return div()
            .flex()
            .items_center()
            .h(px(20.0))
            .text_size(px(9.5))
            .text_color(p.text_faint)
            .child("collecting…")
            .into_any_element();
    }
    // Scale to the window's own peak: a cluster idling at 3% is still a curve,
    // and a spike is still visible.
    let peak = series.iter().cloned().fold(1.0f32, f32::max);
    div()
        .flex()
        .items_end()
        .gap(px(1.0))
        .h(px(20.0))
        .w_full()
        .children(series.iter().map(|point| {
            let height = ((point / peak) * 20.0).clamp(1.0, 20.0);
            div()
                .flex_1()
                .h(px(height))
                .rounded_t(px(1.0))
                .bg(color.opacity(0.6))
                .into_any_element()
        }))
        .into_any_element()
}

fn stat_card(
    cx: &App,
    icon_name: IconName,
    label: &'static str,
    value: String,
    detail: String,
    color: gpui_kit::Rgba,
) -> AnyElement {
    let p = palette(cx);
    div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .flex_1()
        .min_w_0()
        .p(px(12.0))
        .rounded(px(RADIUS))
        .bg(p.panel)
        .border_1()
        .border_color(p.border)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(icon(icon_name, 12.0, p.text_faint))
                .child(
                    div()
                        .text_size(px(10.0))
                        .text_color(p.text_faint)
                        .child(label),
                ),
        )
        .child(
            div()
                .text_size(px(18.0))
                .truncate()
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(color)
                .child(value),
        )
        .child(div().text_size(px(10.0)).text_color(p.text_muted).child(detail))
        .into_any_element()
}

/// A usage card: the number, then the shape of the last minute under it.
fn usage_card(
    cx: &App,
    icon_name: IconName,
    label: &'static str,
    value: String,
    detail: String,
    color: gpui_kit::Rgba,
    series: &[f32],
    available: bool,
    unavailable: &str,
) -> AnyElement {
    let p = palette(cx);
    div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .flex_1()
        .min_w_0()
        .p(px(10.0))
        .rounded(px(RADIUS))
        .bg(p.panel)
        .border_1()
        .border_color(p.border)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(5.0))
                .child(icon(icon_name, 12.0, p.text_faint))
                .child(
                    div()
                        .truncate()
                        .text_size(px(10.0))
                        .text_color(p.text_faint)
                        .child(label),
                ),
        )
        .child(
            div()
                .text_size(px(18.0))
                .truncate()
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(color)
                .child(value),
        )
        .child(
            div()
                .truncate()
                .text_size(px(10.0))
                .text_color(p.text_muted)
                .child(detail),
        )
        .child(sparkline(cx, series, color, available, unavailable))
        .into_any_element()
}

fn usage_bar(cx: &App, fraction: f32, color: gpui_kit::Rgba, label: String) -> AnyElement {
    let p = palette(cx);
    let fraction = fraction.clamp(0.0, 1.0);
    div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .w(px(120.0))
        .child(
            div().text_size(px(9.0)).text_color(p.text_faint).child(label),
        )
        .child(
            div()
                .flex()
                .h(px(4.0))
                .w_full()
                .rounded(px(2.0))
                .bg(p.border)
                .child(
                    div()
                        .h(px(4.0))
                        .rounded(px(2.0))
                        .bg(color)
                        .flex_grow(fraction.max(0.001)),
                ),
        )
        .into_any_element()
}

pub fn _unused(_: &Resource) {}
