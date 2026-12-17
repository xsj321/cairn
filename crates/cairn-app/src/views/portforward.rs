//! Local port forwards — the session-wide list page.
//!
//! The forwards themselves are component fibers owned by the `Workspace` (see
//! `crate::port_forward`); starting one lives in the detail sidebar, where the
//! object being forwarded is visible. This pane only lists the forwards of the
//! current session, with their state and the Open/Stop controls.
//!
//! DEMO has no pod to forward to, so the page refuses to start one instead of
//! inventing a simulation (§6.1). A forward that already reached the cluster
//! is an emission: stopping it cannot undo the bytes that were proxied.
use cairn_ui::theme::px;

use std::time::Duration;

use cairn_core::Context as CoreContext;
use cairn_core::State;
use cairn_ui::theme::{FONT_MONO, RADIUS, palette};
use cairn_ui::widget::icon;
use gpui_kit::assets::IconName;
use gpui_kit::{
    AnyElement, App, MouseButton, Render, SharedString, WeakEntity, Window, div, prelude::*,
};

use crate::app::Cairn;
use crate::port_forward;
use crate::views::PaneSeed;

pub struct PortForwardView {
    workbench: WeakEntity<Cairn>,
    error: Option<String>,
    _ticker: Option<gpui_kit::Task<()>>,
}

impl PortForwardView {
    pub fn new(
        workbench: WeakEntity<Cairn>,
        _core: CoreContext,
        _seed: PaneSeed,
        cx: &mut gpui_kit::Context<Self>,
    ) -> PortForwardView {
        let mut view = PortForwardView {
            workbench,
            error: None,
            _ticker: None,
        };
        let weak = cx.entity().downgrade();
        let poll = cx.spawn(async move |_, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(500))
                .await;
            let alive = weak
                .update(cx, |this, cx| {
                    // Status lines are written by the component's reader
                    // threads; a refresh while any forward is listed is enough
                    // to show them.
                    if this.has_forwards(cx) {
                        cx.notify();
                    }
                })
                .is_ok();
            if !alive {
                break;
            }
        });
        view._ticker = Some(poll);
        view
    }

    fn has_forwards(&self, cx: &App) -> bool {
        self.workbench
            .upgrade()
            .map(|cairn| !cairn.read(cx).workspace.port_forwards.is_empty())
            .unwrap_or(false)
    }

    fn stop(&mut self, id: u64, cx: &mut gpui_kit::Context<Self>) {
        if let Some(workbench) = self.workbench.upgrade() {
            workbench.update(cx, |cairn, cx| {
                if cairn.workspace.stop_port_forward(id) {
                    cx.notify();
                }
            });
        }
        cx.notify();
    }

    fn open_url(&mut self, url: String, cx: &mut gpui_kit::Context<Self>) {
        self.error = port_forward::open_in_browser(&url)
            .err()
            .map(|error| format!("could not open {url} in the default browser: {error}"));
        cx.notify();
    }
}

impl Render for PortForwardView {
    fn render(&mut self, _window: &mut Window, cx: &mut gpui_kit::Context<Self>) -> AnyElement {
        let p = palette(cx);
        let live = self
            .workbench
            .upgrade()
            .and_then(|cairn| cairn.read(cx).cluster())
            .and_then(|cluster| cluster.client())
            .is_some();
        let badge_color = if live { p.success } else { p.warning };

        struct Row {
            id: u64,
            address: String,
            state: &'static str,
            color: gpui_kit::Rgba,
            lines: Vec<String>,
            url: Option<String>,
        }
        let rows_data: Vec<Row> = self
            .workbench
            .upgrade()
            .map(|cairn| {
                cairn
                    .read(cx)
                    .workspace
                    .port_forwards
                    .iter()
                    .map(|forward| {
                        let snapshot = forward.snapshot();
                        let state = match forward.state() {
                            State::Inactive | State::Unloading => "retired",
                            State::Failed(_) => "failed",
                            State::Pending | State::Loading => "starting",
                            State::Active if snapshot.ready => "forwarding",
                            State::Active if snapshot.alive => "connecting",
                            State::Active => "retrying",
                        };
                        let color = if snapshot.ready {
                            p.success
                        } else if snapshot.alive {
                            p.warning
                        } else {
                            p.text_muted
                        };
                        Row {
                            id: forward.id,
                            address: format!(
                                "127.0.0.1:{} → {}/{}:{}",
                                forward.local_port,
                                forward.namespace,
                                forward.target,
                                forward.remote_port
                            ),
                            state,
                            color,
                            lines: snapshot.lines,
                            url: if snapshot.ready {
                                Some(forward.local_url())
                            } else {
                                None
                            },
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();

        let rows: Vec<AnyElement> = rows_data
            .into_iter()
            .map(|row| {
                let id = row.id;
                let mut el = div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .mx(px(12.0))
                    .mb(px(6.0))
                    .p(px(10.0))
                    .rounded(px(RADIUS))
                    .border_1()
                    .border_color(p.border)
                    .bg(p.panel)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(icon(IconName::PlugZap, 12.0, row.color))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_family(FONT_MONO)
                                    .text_color(p.text)
                                    .child(row.address),
                            )
                            .child(
                                div()
                                    .text_size(px(9.5))
                                    .text_color(row.color)
                                    .child(format!("{} · fiber #{}", row.state, id)),
                            )
                            .child(div().flex_1()),
                    );
                if let Some(url) = row.url {
                    el = el.child(
                        div()
                            .id(SharedString::from(format!("pf-open-{id}")))
                            .px(px(9.0))
                            .py(px(3.0))
                            .mr(px(6.0))
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(p.accent)
                            .text_size(px(10.0))
                            .text_color(p.accent)
                            .cursor_pointer()
                            .hover(|s| s.bg(p.accent.opacity(0.12)))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| this.open_url(url.clone(), cx)),
                            )
                            .child("Open"),
                    );
                }
                el = el.child(
                    div()
                        .id(SharedString::from(format!("pf-stop-{id}")))
                        .px(px(9.0))
                        .py(px(3.0))
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(p.danger)
                        .text_size(px(10.0))
                        .text_color(p.danger)
                        .cursor_pointer()
                        .hover(|s| s.bg(p.danger.opacity(0.12)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| this.stop(id, cx)),
                        )
                        .child("Stop"),
                );
                for line in row.lines.iter() {
                    el = el.child(
                        div()
                            .text_size(px(9.5))
                            .font_family(FONT_MONO)
                            .text_color(p.text_faint)
                            .child(line.clone()),
                    );
                }
                el.into_any_element()
            })
            .collect();

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .bg(p.bg)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .h(px(42.0))
                    .px(px(12.0))
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(p.border_soft)
                    .child(icon(IconName::Plug, 14.0, p.cyan))
                    .child(
                        div()
                            .text_size(px(13.5))
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child("Port forwards"),
                    )
                    .child(
                        div()
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .bg(badge_color.opacity(0.14))
                            .text_size(px(10.0))
                            .text_color(badge_color)
                            .child(if live { "LIVE · kubectl" } else { "DEMO · disabled" }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .mx(px(12.0))
                    .my(px(10.0))
                    .p(px(10.0))
                    .rounded(px(RADIUS))
                    .border_1()
                    .border_color(p.border)
                    .bg(p.panel)
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(p.text_muted)
                            .child("Start a forward from a Pod, Service or EndpointSlice: open its detail sidebar and use Forward in the header or next to a port."),
                    )
                    .child(
                        div()
                            .text_size(px(9.5))
                            .text_color(p.text_faint)
                            .child("Each forward runs `kubectl port-forward` on 127.0.0.1 as a component fiber. A dropped tunnel reconnects with backoff; five failed attempts stop it. The browser opens automatically once the listener is ready."),
                    )
                    .child(
                        div()
                            .text_size(px(9.5))
                            .text_color(p.warning)
                            .child("Stopping a forward ends the local proxy; bytes already proxied to the cluster are an emission and cannot be rolled back."),
                    ),
            )
            .when_some(self.error.clone(), |el, error| {
                el.child(
                    div()
                        .mx(px(12.0))
                        .mb(px(8.0))
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(RADIUS))
                        .bg(p.danger.opacity(0.12))
                        .text_size(px(10.5))
                        .text_color(p.danger)
                        .child(error),
                )
            })
            .when(!self.has_forwards(cx), |el| {
                el.child(
                    div()
                        .px(px(12.0))
                        .py(px(6.0))
                        .text_size(px(10.5))
                        .text_color(p.text_faint)
                        .child(if live {
                            "No active forwards. Each one is a component fiber; stopping it or changing the cluster retires it."
                        } else {
                            "DEMO has no real pods: connect to a LIVE cluster to forward ports."
                        }),
                )
            })
            .children(rows)
            .into_any_element()
    }
}
