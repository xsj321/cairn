//! Tab strips: the document model of the workbench.
use crate::theme::px;

use gpui_kit::{
    App, MouseButton, Point, Rgba, SharedString, Window, div, prelude::*,
};
use gpui_kit::assets::IconName;

use crate::theme::{FONT_UI, TABBAR_HEIGHT, palette};
use crate::widget::controls::icon;

#[derive(Clone)]
pub struct TabItem {
    pub id: SharedString,
    pub title: SharedString,
    pub detail: Option<SharedString>,
    pub icon: IconName,
    pub color: Rgba,
    pub closable: bool,
    pub pinned: bool,
}

impl TabItem {
    pub fn new(id: impl Into<SharedString>, title: impl Into<SharedString>, icon: IconName, color: Rgba) -> TabItem {
        TabItem {
            id: id.into(),
            title: title.into(),
            detail: None,
            icon,
            color,
            closable: true,
            pinned: false,
        }
    }

    pub fn detail(mut self, detail: impl Into<SharedString>) -> TabItem {
        self.detail = Some(detail.into());
        self
    }

    pub fn pinned(mut self) -> TabItem {
        self.pinned = true;
        self
    }

    pub fn pinned_maybe(mut self, yes: bool) -> TabItem {
        self.pinned = yes;
        self
    }
}

/// The workbench tab strip.
pub fn tab_strip<OnSelect, OnClose, OnContext>(
    cx: &App,
    tabs: &[TabItem],
    active: Option<&str>,
    on_select: OnSelect,
    on_close: OnClose,
    on_context: OnContext,
) -> impl IntoElement
where
    OnSelect: Fn(SharedString, &mut Window, &mut App) + Clone + 'static,
    OnClose: Fn(SharedString, &mut Window, &mut App) + Clone + 'static,
    OnContext: Fn(SharedString, Point<gpui_kit::Pixels>, &mut Window, &mut App) + Clone + 'static,
{
    let p = palette(cx);
    div()
        .flex()
        .flex_row()
        .items_end()
        .gap(px(1.0))
        .h(px(TABBAR_HEIGHT))
        .flex_shrink_0()
        .px(px(4.0))
        .bg(p.bg)
        .border_b_1()
        .border_color(p.border_soft)
        .overflow_hidden()
        .children(tabs.iter().map(|tab| {
            let is_active = active.map(|a| a == tab.id.as_ref()).unwrap_or(false);
            let on_select = on_select.clone();
            let on_close_mid = on_close.clone();
            let on_close_btn = on_close.clone();
            let on_context = on_context.clone();
            let id = tab.id.clone();
            let close_mid = tab.id.clone();
            let close_btn = tab.id.clone();
            let context_id = tab.id.clone();
            let closable = tab.closable && !tab.pinned;
            let group = SharedString::from(format!("tab-group-{}", tab.id));
            div()
                .id(SharedString::from(format!("tab-{}", tab.id)))
                .group(group.clone())
                .relative()
                .flex()
                .items_center()
                .gap(px(6.0))
                .h(px(TABBAR_HEIGHT - 2.0))
                .max_w(px(220.0))
                .px(px(9.0))
                .flex_shrink_0()
                .cursor_pointer()
                .rounded_t(px(6.0))
                .border_1()
                .border_b_0()
                .border_color(if is_active { p.border } else { gpui_kit::rgba(0x00000000) })
                .when(is_active, |el| el.bg(p.elevated).text_color(p.text))
                .when(!is_active, |el| {
                    el.bg(gpui_kit::rgba(0x00000000))
                        .text_color(p.text_muted)
                        .hover(|s| s.bg(p.panel))
                })
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    on_select(id.clone(), window, cx);
                })
                .on_mouse_down(MouseButton::Middle, move |_, window, cx| {
                    if closable {
                        cx.stop_propagation();
                        on_close_mid(close_mid.clone(), window, cx);
                    }
                })
                .on_mouse_down(MouseButton::Right, move |event, window, cx| {
                    cx.stop_propagation();
                    on_context(context_id.clone(), event.position, window, cx);
                })
                .child(icon(tab.icon, 12.0, if is_active { tab.color } else { p.text_faint }))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(11.5))
                        .font_family(FONT_UI)
                        .child(tab.title.clone()),
                )
                .when(closable, |el| {
                    el.child(
                        div()
                            .id(SharedString::from(format!("close-{}", close_btn)))
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(16.0))
                            .h(px(16.0))
                            .rounded(px(4.0))
                            .opacity(if is_active { 0.65 } else { 0.0 })
                            .group_hover(group, |s| s.opacity(1.0))
                            .hover(|s| s.bg(p.active))
                            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                                cx.stop_propagation();
                                on_close_btn(close_btn.clone(), window, cx);
                            })
                            .child(icon(IconName::X, 10.0, p.text_muted)),
                    )
                })
        }))
}

/// A segmented control for switching panes inside a detail view.
pub fn segmented(
    cx: &App,
    items: &[(&'static str, &'static str)],
    active: usize,
    on_select: std::rc::Rc<dyn Fn(&usize, &mut Window, &mut App)>,
) -> impl IntoElement
{
    let p = palette(cx);
    div()
        .flex()
        .items_center()
        .gap(px(2.0))
        .p(px(2.0))
        .rounded(px(6.0))
        .bg(p.panel)
        .border_1()
        .border_color(p.border)
        .children(items.iter().enumerate().map(|(index, (label, _id))| {
            let on_select = on_select.clone();
            let is_active = index == active;
            div()
                .id(SharedString::from(format!("seg-{}-{index}", items.len())))
                .flex()
                .items_center()
                .h(px(22.0))
                .px(px(9.0))
                .rounded(px(4.0))
                .text_size(px(11.0))
                .cursor_pointer()
                .when(is_active, |el| {
                    el.bg(p.elevated).text_color(p.text).font_weight(gpui_kit::FontWeight::MEDIUM)
                })
                .when(!is_active, |el| el.text_color(p.text_muted).hover(|s| s.text_color(p.text)))
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    on_select(&index, window, cx);
                })
                .child(*label)
        }))
}
