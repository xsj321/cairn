//! Small presentation pieces shared by every screen.
use crate::theme::px;

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use gpui_kit::{App, ClipboardItem, IntoElement, MouseDownEvent, MouseButton, Rgba, SharedString, Window, div, prelude::*, svg};
use gpui_kit::assets::IconName;

use crate::theme::{FONT_MONO, FONT_UI, RADIUS};

/// A Lucide icon at a fixed size and colour.
pub fn icon(name: IconName, size: f32, color: Rgba) -> impl IntoElement {
    svg()
        .path(name.path())
        .flex_shrink_0()
        .w(px(size))
        .h(px(size))
        .text_color(color)
}

/// A square, borderless button holding one icon.
pub fn icon_button(
    id: impl Into<SharedString>,
    name: IconName,
    tooltip: &'static str,
    color: Rgba,
    on_click: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let p_color = color;
    div()
        .id(id.into())
        .flex()
        .items_center()
        .justify_center()
        .w(px(26.0))
        .h(px(26.0))
        .rounded(px(5.0))
        .cursor_pointer()
        .hover(|s| s.bg(gpui_kit::rgb(0x1a222d)))
        .on_mouse_down(MouseButton::Left, on_click)
        .child(icon(name, 14.0, p_color))
        .when(false, |el| el.child(tooltip))
}

/// A filled pill, used for statuses and namespaces.
pub fn badge(text: impl Into<SharedString>, color: Rgba, bg: Option<Rgba>) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .h(px(18.0))
        .px(px(6.0))
        .rounded(px(4.0))
        .bg(bg.unwrap_or_else(|| color.opacity(0.13)))
        .text_size(px(10.5))
        .font_family(FONT_UI)
        .font_weight(gpui_kit::FontWeight::MEDIUM)
        .text_color(color)
        .child(text.into())
}

/// A status dot: the smallest unit of cluster health.
pub fn dot(color: Rgba, size: f32) -> impl IntoElement {
    div()
        .flex_shrink_0()
        .w(px(size))
        .h(px(size))
        .rounded(px(size / 2.0))
        .bg(color)
}

/// A text button. `primary` gets the accent fill; otherwise it is a quiet ghost.
pub fn button(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    primary: bool,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let id: SharedString = id.into();
    // The colours are captured at construction; the theme is read by the caller
    // through `paint_button`, which has access to `App`.
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .gap_1()
        .h(px(28.0))
        .px(px(10.0))
        .rounded(px(RADIUS))
        .cursor_pointer()
        .when(primary, |el| el.bg(gpui_kit::rgb(0x2563eb)))
        .when(!primary, |el| {
            el.bg(gpui_kit::rgb(0x141b24))
                .border_1()
                .border_color(gpui_kit::rgb(0x1e2733))
        })
        .hover(|s| s.opacity(0.88))
        .on_click(on_click)
        .text_size(px(12.0))
        .font_weight(gpui_kit::FontWeight::MEDIUM)
        .text_color(gpui_kit::rgb(0xe6edf3))
        .child(label.into())
}

/// An interaction id must be stable across frames: GPUI hit-tests against the
/// id registered on the last paint, so a counter that changes every render
/// makes the button visible but never clickable.
fn stable_id(prefix: &str, key: &str, value: &str) -> SharedString {
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    value.hash(&mut hasher);
    SharedString::from(format!("{prefix}-{key}-{:016x}", hasher.finish()))
}

/// A value row can be copied without selecting text: an operator pastes an
/// image digest or a UID into a terminal far more often than they read it.
fn copy_affordance(id: SharedString, value: SharedString, color: Rgba) -> impl IntoElement {
    div()
        .id(id)
        .flex_shrink_0()
        .flex()
        .items_center()
        .cursor_pointer()
        .opacity(0.45)
        .hover(|style| style.opacity(1.0))
        .child(icon(IconName::Copy, 11.0, color))
        .on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(value.to_string()));
        })
}

/// A standalone copy affordance, for values rendered outside a `kv` row.
pub fn copy_button(
    id: impl Into<SharedString>,
    value: impl Into<SharedString>,
    color: Rgba,
) -> impl IntoElement {
    copy_affordance(id.into(), value.into(), color)
}

/// A key/value pair rendered as a two-column row in detail panes.
pub fn kv(key: impl Into<SharedString>, value: impl Into<SharedString>) -> impl IntoElement {
    let key: SharedString = key.into();
    let value: SharedString = value.into();
    let id = stable_id("copy-kv", &key, &value);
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
                .items_center()
                .gap_2()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.0))
                        .text_color(gpui_kit::rgb(0xe6edf3))
                        .child(value.clone()),
                )
                .child(copy_affordance(id, value, gpui_kit::rgb(0x5b6775))),
        )
}

/// A code-ish value in a key/value row.
pub fn kv_mono(key: impl Into<SharedString>, value: impl Into<SharedString>) -> impl IntoElement {
    let key: SharedString = key.into();
    let value: SharedString = value.into();
    let id = stable_id("copy-kvmono", &key, &value);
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
                .items_center()
                .gap_2()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(FONT_MONO)
                        .text_size(px(11.5))
                        .text_color(gpui_kit::rgb(0xdbe4ee))
                        .child(value.clone()),
                )
                .child(copy_affordance(id, value, gpui_kit::rgb(0x5b6775))),
        )
}

/// A section title with a hairline rule.
pub fn section_title(title: impl Into<SharedString>) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap_2()
        .pb_1()
        .mb_1()
        .border_b_1()
        .border_color(gpui_kit::rgb(0x1e2733))
        .text_size(px(10.5))
        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
        .text_color(gpui_kit::rgb(0x8b98a9))
        .child(title.into())
}

pub fn divider() -> impl IntoElement {
    div().h(px(1.0)).w_full().bg(gpui_kit::rgb(0x1e2733))
}

pub fn vdivider() -> impl IntoElement {
    div().w(px(1.0)).h_full().bg(gpui_kit::rgb(0x1e2733))
}

/// The empty state: an icon, a line of explanation, and an optional hint.
pub fn empty(icon_name: IconName, title: impl Into<SharedString>, hint: impl Into<SharedString>) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_2()
        .size_full()
        .py_12()
        .child(icon(icon_name, 26.0, gpui_kit::rgb(0x39485a)))
        .child(
            div()
                .text_size(px(13.0))
                .text_color(gpui_kit::rgb(0x93a1b1))
                .child(title.into()),
        )
        .child(
            div()
                // Without a width the hint is laid out on one line and gets
                // clipped by the window edge; bound it so it wraps instead.
                .max_w(px(430.0))
                .text_size(px(11.5))
                .text_color(gpui_kit::rgb(0x5d6b7c))
                .child(hint.into()),
        )
}

