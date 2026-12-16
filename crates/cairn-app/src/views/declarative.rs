//! The host's interpreter for [`cairn_ext::view`] trees.
//!
//! One view, every declarative panel. Nothing here knows which component
//! produced the tree: the panel names a key, the key carries a schema, and this
//! file turns the validated nodes into the same widgets the built-in views use.
//! That is the whole claim of the protocol — a third party contributes a panel
//! without the host gaining a single line of vendor-specific code.
//!
//! Failure is always visible. A missing key, a schema from the wrong major, a
//! tree that fails validation: each has its own message naming the key and the
//! problem, because a blank panel is indistinguishable from a broken one.
use cairn_ui::theme::px;

use cairn_core::Context as CoreContext;
use cairn_ext::value::HostBinding;
use cairn_ext::view::{self, Gap, KeyValueRow, Tone, ViewNode};
use cairn_ext::{VIEW_SCHEMA, intern_key};
use cairn_ui::theme::{FONT_MONO, palette};
use cairn_ui::widget::badge;
use gpui_kit::{AnyElement, Render, Rgba, SharedString, WeakEntity, div, prelude::*};

use crate::app::Cairn;

pub struct DeclarativeView {
    workbench: WeakEntity<Cairn>,
    core: CoreContext,
    extension: String,
    panel: String,
}

impl DeclarativeView {
    pub fn new(
        workbench: WeakEntity<Cairn>,
        core: CoreContext,
        extension: String,
        panel: String,
    ) -> DeclarativeView {
        DeclarativeView {
            workbench,
            core,
            extension,
            panel,
        }
    }
}

impl Render for DeclarativeView {
    fn render(&mut self, _window: &mut gpui_kit::Window, cx: &mut gpui_kit::Context<Self>) -> AnyElement {
        let p = palette(cx);
        let Some(workbench) = self.workbench.upgrade() else {
            return div().into_any_element();
        };
        // Where the panel is defined, or a reason it is not. "Removed" and
        // "reinstalled without this panel" are different failures, and a deep
        // link can outlive either.
        let lookup = {
            let state = workbench.read(cx);
            match state
                .workspace
                .extensions
                .specs
                .iter()
                .find(|spec| spec.manifest.name == self.extension)
            {
                None => Err(format!(
                    "`{}` is not installed, so this panel cannot be resolved.",
                    self.extension
                )),
                Some(spec) => match spec
                    .manifest
                    .panels
                    .iter()
                    .find(|panel| panel.id == self.panel)
                {
                    Some(panel) => Ok((panel.title.clone(), panel.view.clone())),
                    None => Err(format!(
                        "`{}` no longer declares a panel called `{}`.",
                        self.extension, self.panel
                    )),
                },
            }
        };
        let (title, key, lookup_error) = match lookup {
            Ok((title, key)) => (title, key, None),
            Err(message) => (self.panel.clone(), String::new(), Some(message)),
        };

        // Deliberately no `flex_1` in this row: in this gpui version a
        // flexible child collapses its siblings to zero width, which silently
        // swallowed the badge. A row of intrinsic children is enough and cannot
        // regress that way.
        let header = div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .px(px(16.0))
            .py(px(12.0))
            .border_b_1()
            .border_color(p.border)
            .child(
                div()
                    .text_size(px(15.0))
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .child(title),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_family(FONT_MONO)
                            .text_color(p.text_muted)
                            .child(format!("{} · {}", self.extension, key)),
                    )
                    .child(badge("declarative", p.info, Some(p.elevated))),
            );

        let body = match lookup_error {
            Some(message) => empty_state(&message, &p),
            None => match self.render_body(&key, &p, cx) {
                Ok(element) => element,
                Err(message) => empty_state(&message, &p),
            },
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(p.panel)
            .child(header)
            .child(
                div()
                    .id("declarative-panel")
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .p(px(16.0))
                    .occlude()
                    .overflow_y_scroll()
                    .child(body),
            )
            .into_any_element()
    }
}

impl DeclarativeView {
    fn render_body(
        &self,
        key: &str,
        p: &cairn_ui::theme::Palette,
        _cx: &mut gpui_kit::Context<Self>,
    ) -> Result<AnyElement, String> {
        let binding = self
            .core
            .get::<HostBinding>(intern_key(key))
            .ok_or_else(|| {
                format!("Waiting for `{key}` — no active component provides it right now.")
            })?;
        if binding.value.schema != VIEW_SCHEMA {
            return Err(format!(
                "`{key}` carries schema `{}`, but this panel needs `{VIEW_SCHEMA}`.",
                binding.value.schema
            ));
        }
        let node = view::parse(&binding.value.payload)?;
        Ok(render_node(&node, p))
    }
}

fn empty_state(message: &str, p: &cairn_ui::theme::Palette) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(
            div()
                .text_size(px(12.0))
                .text_color(p.text_muted)
                .child("This panel has nothing to render yet."),
        )
        .child(
            div()
                .text_size(px(11.0))
                .font_family(FONT_MONO)
                .text_color(p.danger)
                .child(SharedString::from(message.to_string())),
        )
        .into_any_element()
}

fn gap_px(gap: Gap) -> f32 {
    match gap {
        Gap::None => 0.0,
        Gap::Sm => 6.0,
        Gap::Md => 12.0,
        Gap::Lg => 20.0,
    }
}

/// Theme tokens, not colours: a component asks for "warning", the host decides
/// what warning looks like in this theme and at this contrast.
fn color_of(tone: Tone, p: &cairn_ui::theme::Palette) -> Rgba {
    match tone {
        Tone::Default => p.text,
        Tone::Muted => p.text_muted,
        Tone::Faint => p.text_faint,
        Tone::Accent => p.accent,
        Tone::Success => p.success,
        Tone::Warning => p.warning,
        Tone::Danger => p.danger,
        Tone::Info => p.info,
    }
}

fn render_node(node: &ViewNode, p: &cairn_ui::theme::Palette) -> AnyElement {
    match node {
        ViewNode::Heading { text } => div()
            .text_size(px(14.0))
            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
            .text_color(p.text)
            .child(text.clone())
            .into_any_element(),
        ViewNode::Text { text, tone, mono } => {
            let mut el = div().text_size(px(12.0)).text_color(color_of(*tone, p));
            if *mono {
                el = el.font_family(FONT_MONO);
            }
            el.child(text.clone()).into_any_element()
        }
        ViewNode::Badge { text, tone } => {
            badge(text.clone(), color_of(*tone, p), Some(p.elevated)).into_any_element()
        }
        ViewNode::Divider => div()
            .h(px(1.0))
            .w_full()
            .bg(p.border_soft)
            .into_any_element(),
        ViewNode::Column { children, gap } => {
            let mut el = div().flex().flex_col().gap(px(gap_px(*gap)));
            for child in children {
                el = el.child(render_node(child, p));
            }
            el.into_any_element()
        }
        ViewNode::Row { children, gap } => {
            let mut el = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(gap_px(*gap)));
            for child in children {
                el = el.child(render_node(child, p));
            }
            el.into_any_element()
        }
        ViewNode::List { title, items } => {
            let mut el = div().flex().flex_col().gap(px(4.0));
            if !title.is_empty() {
                el = el.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(p.text_muted)
                        .child(title.clone()),
                );
            }
            for item in items {
                el = el.child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(6.0))
                        .text_size(px(12.0))
                        .text_color(p.text)
                        .child(div().text_color(p.text_faint).child("•"))
                        .child(item.clone()),
                );
            }
            el.into_any_element()
        }
        ViewNode::KeyValue { title, rows } => {
            let mut el = div().flex().flex_col().gap(px(4.0));
            if !title.is_empty() {
                el = el.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(p.text_muted)
                        .child(title.clone()),
                );
            }
            for row in rows {
                el = el.child(render_row(row, p));
            }
            el.into_any_element()
        }
        ViewNode::Group {
            title,
            children,
            tone,
        } => {
            let mut inner = div().flex().flex_col().gap(px(6.0));
            for child in children {
                inner = inner.child(render_node(child, p));
            }
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .p(px(10.0))
                .rounded(px(6.0))
                .bg(p.elevated)
                .border_1()
                .border_color(p.border_soft)
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(color_of(*tone, p))
                        .child(title.clone()),
                )
                .child(inner)
                .into_any_element()
        }
    }
}

fn render_row(row: &KeyValueRow, p: &cairn_ui::theme::Palette) -> AnyElement {
    div()
        .flex()
        .flex_row()
        .gap(px(10.0))
        .child(
            div()
                .w(px(150.0))
                .text_size(px(11.0))
                .text_color(p.text_muted)
                .child(row.label.clone()),
        )
        .child(
            div()
                .flex_1()
                .text_size(px(12.0))
                .text_color(color_of(row.tone, p))
                .child(row.value.clone()),
        )
        .into_any_element()
}
