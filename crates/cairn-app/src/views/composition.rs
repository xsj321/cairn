//! The composition inspector: the paper, visible.
//!
//! Every fiber of the running application — the cluster, the catalog, each open
//! pane — with its declared coeffects, the providers it resolved them to, its
//! lifecycle state and the bindings it installed. Turning the cluster component
//! off here deactivates every pane at once, without a restart.
use cairn_ui::theme::px;

use cairn_core::{Context as CoreContext, Event, State};
use cairn_ui::theme::{FONT_MONO, palette};
use cairn_ui::widget::{badge, dot, icon, section_title};
use gpui_kit::{
    AnyElement, App, MouseButton, Render, WeakEntity, Window, div, prelude::*, };
use gpui_kit::assets::IconName;

use crate::app::Cairn;

pub struct CompositionView {
    workbench: WeakEntity<Cairn>,
    #[allow(dead_code)]
    core: CoreContext,
}

impl CompositionView {
    pub fn new(
        workbench: WeakEntity<Cairn>,
        core: CoreContext,
        _cx: &mut gpui_kit::Context<Self>,
    ) -> CompositionView {
        CompositionView { workbench, core }
    }
}

impl Render for CompositionView {
    fn render(&mut self, _window: &mut Window, cx: &mut gpui_kit::Context<Self>) -> AnyElement {
        let p = palette(cx);
        let Some(wb) = self.workbench.upgrade() else {
            return div().into_any_element();
        };
        let (runtime, cluster_enabled) = {
            let state = wb.read(cx);
            (
                state.workspace.runtime.clone(),
                !state.workspace.cluster_disabled,
            )
        };
        let fibers = runtime.inspect();
        let bindings = runtime.all_bindings();
        let events = runtime.events();

        let weak_toggle = self.workbench.clone();

        let header = div()
            .flex()
            .items_center()
            .gap(px(10.0))
            .px(px(16.0))
            .py(px(12.0))
            .border_b_1()
            .border_color(p.border)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .flex_1()
                    .child(
                        div()
                            .text_size(px(15.0))
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child("Composition"),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(p.text_muted)
                            .child(
                                "Live fibers, their coeffect specifications and the bindings they installed.",
                            ),
                    ),
            )
            .child(badge(
                format!("{} fibers · {} bindings", fibers.len(), bindings.len()),
                p.text_muted,
                Some(p.elevated),
            ))

            .child(toggle_button(
                cluster_enabled,
                move |_, _, cx| {
                    let _ = weak_toggle.update(cx, |this, cx| {
                        let enabled = !this.workspace.cluster_disabled;
                        this.workspace.set_cluster_enabled(!enabled);
                        this.toast(
                            if enabled {
                                "Cluster component disabled — every pane deactivated"
                            } else {
                                "Cluster component enabled — panes reactivated"
                            },
                            1,
                            cx,
                        );
                    });
                },
            ));

        let fiber_rows: Vec<AnyElement> = fibers
            .iter()
            .map(|fiber| {
                let (color, label) = match &fiber.state {
                    State::Active => (p.success, "active"),
                    State::Pending => (p.text_faint, "pending"),
                    State::Loading => (p.accent, "loading"),
                    State::Unloading => (p.warning, "unloading"),
                    State::Inactive => (p.text_faint, "inactive"),
                    State::Failed(_) => (p.danger, "failed"),
                };
                div()
                    .flex()
                    .items_center()
                    .gap(px(9.0))
                    .h(px(30.0))
                    .px(px(12.0))
                    .border_b_1()
                    .border_color(p.border_soft)
                    .child(dot(color, 6.0))
                    .child(
                        div()
                            .w(px(40.0))
                            .text_size(px(10.0))
                            .font_family(FONT_MONO)
                            .text_color(p.text_faint)
                            .child(format!("#{}", fiber.id.0)),
                    )
                    .child(
                        div()
                            .w(px(190.0))
                            .flex_shrink_0()
                            .overflow_hidden()
                            .text_size(px(11.0))
                            .child(fiber.label.clone()),
                    )
                    .child(
                        div()
                            .w(px(74.0))
                            .flex_shrink_0()
                            .text_size(px(10.0))
                            .text_color(color)
                            .child(label),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(4.0))
                            .w(px(168.0))
                            .flex_shrink_0()
                            .children(fiber.inject.iter().map(|key| {
                                div()
                                    .child(badge(*key, p.info, None))
                                    .into_any_element()
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(4.0))
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .children(fiber.provided.iter().map(|key| {
                                div()
                                    .child(badge(*key, p.success, None))
                                    .into_any_element()
                            })),
                    )

                    .into_any_element()
            })
            .collect();

        let binding_rows: Vec<AnyElement> = bindings
            .iter()
            .take(14)
            .map(|binding| {
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .h(px(24.0))
                    .px(px(12.0))
                    .child(
                        div()
                            .w(px(160.0))
                            .text_size(px(10.5))
                            .font_family(FONT_MONO)
                            .text_color(p.text)
                            .child(binding.key),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(9.5))
                            .font_family(FONT_MONO)
                            .text_color(p.text_faint)
                            .child(match binding.realm {
                                cairn_core::Realm::Shared(_) => "shared".to_string(),
                                cairn_core::Realm::Symbol(n) => format!("realm#{n}"),
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(9.5))
                            .font_family(FONT_MONO)
                            .text_color(p.text_muted)
                            .child(match binding.provider {
                                Some(id) => format!("#{}", id.0),
                                None => "app".into(),
                            }),
                    )
                    .into_any_element()
            })
            .collect();

        let event_rows: Vec<AnyElement> = events
            .iter()
            .rev()
            .take(18)
            .map(|event| {
                let (text, color) = describe(event, cx);
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .py(px(2.0))
                    .child(dot(color, 4.0))
                    .child(
                        div()
                            .text_size(px(10.0))
                            .font_family(FONT_MONO)
                            .text_color(p.text_muted)
                            .child(text),
                    )
                    .into_any_element()
            })
            .collect();

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(header)
            .child(
                div()
                    .id("composition-scroll")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .occlude()
                    .overflow_y_scroll()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .px(px(12.0))
                                    .pt(px(10.0))
                                    .child(section_title("Fibers")),
                            )
                            .children(fiber_rows),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .px(px(12.0))
                                    .pt(px(14.0))
                                    .child(section_title("Bindings")),
                            )
                            .children(binding_rows),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .px(px(12.0))
                                    .pt(px(14.0))
                                    .child(section_title("Runtime log")),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .px(px(12.0))
                                    .pb(px(16.0))
                                    .children(event_rows),
                            ),
                    ),
            )
            .into_any_element()
    }
}

fn toggle_button(
    enabled: bool,
    on_click: impl Fn(&gpui_kit::MouseDownEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id("cluster-toggle")
        .flex()
        .items_center()
        .gap(px(6.0))
        .h(px(26.0))
        .px(px(9.0))
        .rounded(px(5.0))
        .bg(if enabled { gpui_kit::rgb(0x16273f) } else { gpui_kit::rgb(0x2a1a1a) })
        .border_1()
        .border_color(if enabled { gpui_kit::rgb(0x2b4a76) } else { gpui_kit::rgb(0x5a2b2b) })
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, on_click)
        .child(icon(
            if enabled {
                IconName::CirclePause
            } else {
                IconName::CirclePlay
            },
            12.0,
            if enabled {
                gpui_kit::rgb(0x58a6ff)
            } else {
                gpui_kit::rgb(0xf85149)
            },
        ))
        .child(
            div()
                .text_size(px(10.5))
                .text_color(gpui_kit::rgb(0xdbe4ee))
                .child(if enabled { "Disable" } else { "Enable" }),
        )
        .into_any_element()
}

fn describe(event: &Event, cx: &App) -> (String, gpui_kit::Rgba) {
    let p = palette(cx);
    match event {
        Event::FiberCreated {
            id,
            label,
            component,
        } => (
            format!("#{} instantiate {label} ({component})", id.0),
            p.info,
        ),
        Event::FiberState { id, state, .. } => (
            format!("#{} → {state}", id.0),
            match state.as_str() {
                "active" => p.success,
                "failed" => p.danger,
                "unloading" => p.warning,
                _ => p.text_faint,
            },
        ),
        Event::BindingInstalled { key, provider, .. } => (
            format!(
                "provide {key} by {}",
                provider.map(|id| format!("#{}", id.0)).unwrap_or("app".into())
            ),
            p.success,
        ),
        Event::BindingRemoved { key, .. } => (format!("withdraw {key}"), p.text_faint),
        Event::Failure { id, error, .. } => (format!("#{} failed: {error}", id.0), p.danger),
        Event::Notice(text) => (text.clone(), p.warning),
    }
}
