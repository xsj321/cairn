//! The catalog: every kind the cluster serves, as a browsable grid.
use cairn_ui::theme::px;

use cairn_core::Context as CoreContext;
use cairn_ui::theme::{RADIUS, kind_color, palette};
use cairn_ui::widget::{badge, empty, icon};
use gpui_kit::{
    AnyElement, MouseButton, Render, SharedString, WeakEntity, Window, div, prelude::*, };
use gpui_kit::assets::IconName;

use crate::app::Cairn;
use crate::state::{TabKind, plural};

pub struct CatalogView {
    workbench: WeakEntity<Cairn>,
    #[allow(dead_code)]
    core: CoreContext,
    query: String,
}

impl CatalogView {
    pub fn new(
        workbench: WeakEntity<Cairn>,
        core: CoreContext,
        _cx: &mut gpui_kit::Context<Self>,
    ) -> CatalogView {
        CatalogView {
            workbench,
            core,
            query: String::new(),
        }
    }
}

impl Render for CatalogView {
    fn render(&mut self, _window: &mut Window, cx: &mut gpui_kit::Context<Self>) -> AnyElement {
        let p = palette(cx);
        let Some(wb) = self.workbench.upgrade() else {
            return div().into_any_element();
        };
        let cluster = wb.read(cx).cluster();
        let Some(cluster) = cluster else {
            return div()
                .flex_1()
                .child(empty(
                    IconName::CloudOff,
                    "Catalog unavailable",
                    "It depends on the cluster component",
                ))
                .into_any_element();
        };
        let store = cluster.store();
        let catalog = wb
            .read(cx)
            .workspace
            .ctx
            .get::<cairn_kube::Catalog>("catalog");

        let mut kinds: Vec<(&'static str, &'static str, &'static str, &'static str, usize)> =
            Vec::new();
        if let Some(catalog) = &catalog {
            for entry in catalog.all() {
                kinds.push((
                    entry.kind,
                    entry.category,
                    entry.api,
                    entry.summary,
                    store.count(entry.kind),
                ));
            }
        }
        if kinds.is_empty() {
            for info in cairn_kube::KINDS {
                kinds.push((
                    info.kind,
                    info.category.label(),
                    info.api,
                    info.summary,
                    store.count(info.kind),
                ));
            }
        }

        let mut categories: Vec<(&'static str, Vec<usize>)> = Vec::new();
        for (index, kind) in kinds.iter().enumerate() {
            match categories.iter_mut().find(|(c, _)| *c == kind.1) {
                Some((_, items)) => items.push(index),
                None => categories.push((kind.1, vec![index])),
            }
        }

        let weak = self.workbench.clone();
        let kinds = std::sync::Arc::new(kinds);

        div()
            .id("catalog-scroll")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .occlude()
            .overflow_y_scroll()
            .p(px(18.0))
            .gap(px(16.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(px(17.0))
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child("Catalog"),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(p.text_muted)
                            .child("Every resource kind this cluster serves. Open one to browse it."),
                    ),
            )
            .children(categories.into_iter().map(|(category, indexes)| {
                let color = kind_color(cx, category);
                let weak = weak.clone();
                let kinds = kinds.clone();
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(7.0))
                            .child(div().w(px(3.0)).h(px(12.0)).rounded(px(2.0)).bg(color))
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .text_color(p.text_muted)
                                    .child(category.to_uppercase()),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(8.0))
                            .children(indexes.into_iter().map(|index| {
                                let (kind, _, api, summary, count) = kinds[index];
                                let weak = weak.clone();
                                div()
                                    .id(SharedString::from(format!("cat-{kind}")))
                                    .flex()
                                    .flex_col()
                                    .gap(px(5.0))
                                    .w(px(212.0))
                                    .p(px(10.0))
                                    .rounded(px(RADIUS))
                                    .bg(p.panel)
                                    .border_1()
                                    .border_color(p.border)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(p.elevated))
                                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                                        let _ = weak.update(cx, |this, cx| {
                                            this.open(
                                                TabKind::Resources {
                                                    kind,
                                                    namespace: None,
                                                },
                                                window,
                                                cx,
                                            );
                                        });
                                    })
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(icon(
                                                crate::views::detail::kind_icon_for(kind),
                                                12.0,
                                                color,
                                            ))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .text_size(px(11.5))
                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                    .child(plural(kind)),
                                            )
                                            .when(count > 0, |el| {
                                                el.child(badge(
                                                    count.to_string(),
                                                    p.text_muted,
                                                    Some(p.elevated),
                                                ))
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.0))
                                            .text_color(p.text_faint)
                                            .child(summary),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(9.0))
                                            .font_family(cairn_ui::theme::FONT_MONO)
                                            .text_color(p.text_faint)
                                            .child(api),
                                    )
                            })),
                    )
            }))
            .into_any_element()
    }
}
