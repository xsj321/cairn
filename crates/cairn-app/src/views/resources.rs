//! The resource list: the pane you spend the day in.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use cairn_core::Context as CoreContext;
use cairn_kube::object::{Resource, columns_for};
use cairn_kube::{ClusterHandle, Store};
use cairn_ui::theme::{FONT_MONO, ROW_HEIGHT, palette};
use cairn_ui::widget::table::{Cell, Row, TableColumn, data_table};
use cairn_ui::widget::{TextBox, badge, empty, icon, icon_button};
use gpui_kit::{
    AnyElement, App, Entity, MouseButton, Render, SharedString, UniformListScrollHandle,
    WeakEntity, Window, div, prelude::*, px,
};
use gpui_kit::assets::IconName;

use crate::app::Cairn;
use crate::prefs;
use crate::state::plural;

pub struct ResourceListView {
    workbench: WeakEntity<Cairn>,
    #[allow(dead_code)]
    core: CoreContext,
    kind: &'static str,
    filter: Entity<TextBox>,
    selected: Option<String>,
    /// Sorted column, by title: the visible subset changes without invalidating
    /// the sort, and hiding the sorted column simply drops it.
    sort: Option<(String, bool)>,
    scroll: UniformListScrollHandle,
    cache_version: u64,
    cache_namespace: Vec<String>,
    cache_query: String,
    items: Arc<Vec<Resource>>,
    rows: Arc<Vec<Row>>,
    columns: Arc<Vec<TableColumn>>,
    /// Titles the operator hid for this kind. Mirrors the persisted preference
    /// and is reloaded only when the pane is constructed.
    hidden: BTreeSet<String>,
    /// Operator-resized shares of the list width, keyed by column title. Empty
    /// means built-in default proportions which fill the available width.
    fractions: BTreeMap<String, f32>,
    /// Widths drawn on the last frame, used when the first drag materialises
    /// the default proportions without moving any other column.
    last_rendered: Vec<(String, f32)>,
    columns_open: bool,
}

impl ResourceListView {
    pub fn new(
        workbench: WeakEntity<Cairn>,
        core: CoreContext,
        kind: &'static str,
        cx: &mut gpui_kit::Context<Self>,
    ) -> ResourceListView {
        let filter = cx.new(|cx| TextBox::new("Filter by name, namespace, label", cx));
        let hidden = prefs::hidden_columns(kind);
        let fractions = prefs::column_fractions(kind);
        let weak = cx.entity().downgrade();
        filter.update(cx, |text_box, _| {
            text_box.set_on_change(Box::new(move |_, _, cx| {
                let _ = weak.update(cx, |_, cx| cx.notify());
            }));
        });
        let columns = Arc::new(table_columns(kind, &hidden));
        let view = ResourceListView {
            workbench,
            core,
            kind,
            filter,
            selected: None,
            sort: None,
            scroll: UniformListScrollHandle::new(),
            cache_version: u64::MAX,
            cache_namespace: Vec::new(),
            cache_query: String::new(),
            items: Arc::new(Vec::new()),
            rows: Arc::new(Vec::new()),
            columns,
            hidden,
            fractions,
            last_rendered: Vec::new(),
            // Debug hook: draw the column menu open, so screenshots and the
            // demo script can show it without synthesising a click.
            columns_open: std::env::var("CAIRN_COLUMNS").is_ok_and(|value| value == "1"),
        };
        // A table that only re-renders when its parent happens to repaint can
        // show the snapshot it saw first for minutes. Polling the version is
        // cheap and makes the three-second sync visible everywhere.
        let ticker = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(1000))
                    .await;
                let alive = ticker.update(cx, |this, cx| {
                    if let Some(cluster) = this.cluster(cx) {
                        if cluster.store().version() != this.cache_version {
                            cx.notify();
                        }
                    }
                    true
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
        view
    }

    pub fn filter(&self) -> &Entity<TextBox> {
        &self.filter
    }

    /// Show or hide one column. The identity column stays: a table of nothing
    /// but hidden columns cannot be recovered from inside the pane.
    fn set_column_hidden(&mut self, title: &'static str, hidden: bool, cx: &mut gpui_kit::Context<Self>) {
        prefs::set_column_hidden(self.kind, title, hidden);
        if hidden {
            self.hidden.insert(title.to_string());
        } else {
            self.hidden.remove(title);
        }
        if hidden && self.sort.as_ref().map(|(sorted, _)| sorted == title).unwrap_or(false) {
            self.sort = None;
        }
        self.columns = Arc::new(table_columns(self.kind, &self.hidden));
        // Cells are rebuilt against the new column set on the next frame.
        self.cache_version = u64::MAX;
        cx.notify();
    }

    /// Live resizing updates the in-memory columns; the terminal mouse-up
    /// commits the width to preferences, so a drag writes the file once.
    fn set_column_width(
        &mut self,
        index: usize,
        width: f32,
        commit: bool,
        available: f32,
        cx: &mut gpui_kit::Context<Self>,
    ) {
        let Some(title) = self.columns.get(index).map(|c| c.title.to_string()) else {
            return;
        };
        let available = available.max(1.0);
        // First drag in a kind: freeze every rendered column as its own share
        // of the available width. From here on changing one share moves only
        // that column; a later window resize scales every share together.
        let needs_freeze = self
            .last_rendered
            .iter()
            .any(|(name, _)| !self.fractions.contains_key(name));
        if needs_freeze {
            for (name, rendered) in &self.last_rendered {
                self.fractions
                    .entry(name.clone())
                    .or_insert_with(|| (rendered / available).clamp(0.02, 0.9));
            }
        }
        let fraction = (width.max(48.0) / available).clamp(0.02, 0.9);
        self.fractions.insert(title.clone(), fraction);
        if let Some(rendered) = self
            .last_rendered
            .iter_mut()
            .find(|(name, _)| name == &title)
        {
            rendered.1 = width.max(48.0);
        }
        if commit {
            prefs::set_column_fractions(self.kind, &self.fractions);
        }
        cx.notify();
    }

    fn columns_panel(&self, cx: &mut gpui_kit::Context<Self>) -> AnyElement {
        let p = palette(cx);
        let weak = cx.entity().downgrade();
        let weak_reset = cx.entity().downgrade();
        let rows: Vec<AnyElement> = columns_for(self.kind)
            .iter()
            .enumerate()
            .map(|(index, column)| {
                let title = column.title;
                let visible = index == 0 || !self.hidden.contains(title);
                let pinned = index == 0;
                let narrow = weak.clone();
                div()
                    .id(SharedString::from(format!("col-{index}")))
                    .flex()
                    .items_center()
                    .gap(px(7.0))
                    .h(px(26.0))
                    .px(px(6.0))
                    .rounded(px(4.0))
                    .when(!pinned, |el| {
                        el.cursor_pointer()
                            .hover(|style| style.bg(p.hover))
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                let _ = narrow.update(cx, |this, cx| {
                                    this.set_column_hidden(title, visible, cx)
                                });
                            })
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(13.0))
                            .h(px(13.0))
                            .rounded(px(3.0))
                            .border_1()
                            .border_color(if visible { p.accent } else { p.border })
                            .when(visible, |el| el.bg(p.accent))
                            .text_size(px(9.0))
                            .text_color(gpui_kit::rgb(0x0b0e13))
                            .child(if visible { "✓" } else { "" }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .truncate()
                            .text_size(px(11.5))
                            .text_color(if visible { p.text } else { p.text_faint })
                            .child(title),
                    )
                    .when(pinned, |el| {
                        el.child(
                            div()
                                .text_size(px(9.0))
                                .text_color(p.text_faint)
                                .child("pinned"),
                        )
                    })
                    .into_any_element()
            })
            .collect();
        let hidden_count = columns_for(self.kind)
            .iter()
            .filter(|column| self.hidden.contains(column.title))
            .count();

        div()
            .id("columns-panel")
            .absolute()
            // Below the toolbar and the table header: a dropdown that covers the
            // header makes the columns it is describing impossible to compare.
            .top(px(70.0))
            .right(px(10.0))
            .w(px(198.0))
            .p(px(5.0))
            .rounded(px(8.0))
            .bg(p.elevated)
            .border_1()
            .border_color(p.border)
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.columns_open = false;
                cx.notify();
            }))
            .child(
                div()
                    .px(px(6.0))
                    .py(px(4.0))
                    .text_size(px(9.5))
                    .font_family(FONT_MONO)
                    .text_color(p.text_faint)
                    .child("COLUMNS"),
            )
            .children(rows)
            .when(hidden_count > 0, |el| {
                el.child(
                    div()
                        .id("columns-reset")
                        .flex()
                        .items_center()
                        .h(px(26.0))
                        .px(px(6.0))
                        .mt(px(2.0))
                        .rounded(px(4.0))
                        .border_t_1()
                        .border_color(p.border_soft)
                        .cursor_pointer()
                        .hover(|style| style.bg(p.hover))
                        .text_size(px(10.5))
                        .text_color(p.text_muted)
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            let _ = weak_reset.update(cx, |this, cx| {
                                prefs::reset_columns(this.kind);
                                this.hidden.clear();
                                this.fractions.clear();
                                this.columns =
                                    Arc::new(table_columns(this.kind, &this.hidden));
                                this.cache_version = u64::MAX;
                                cx.notify();
                            });
                        })
                        .child("Reset to default"),
                )
            })
            .into_any_element()
    }

    fn cluster(&self, cx: &App) -> Option<ClusterHandle> {
        self.workbench.upgrade().and_then(|wb| wb.read(cx).cluster())
    }

    fn namespaces(&self, cx: &App) -> Vec<String> {
        self.workbench
            .upgrade()
            .map(|wb| wb.read(cx).workspace.namespace_filter())
            .unwrap_or_default()
    }

    fn rebuild(&mut self, store: &Store, namespaces: Vec<String>, query: String) {
        let version = store.version();
        let selected: std::collections::BTreeSet<&str> =
            namespaces.iter().map(String::as_str).collect();
        let mut items = store.list(self.kind, None);
        if !selected.is_empty() {
            // Cluster-scoped objects have no namespace and stay visible: a
            // namespace filter must not turn the Nodes table into an empty one.
            items.retain(|item| {
                item.namespace
                    .as_deref()
                    .map(|ns| selected.contains(ns))
                    .unwrap_or(true)
            });
        }
        if !query.trim().is_empty() {
            let q = query.to_lowercase();
            items.retain(|item| {
                item.name.to_lowercase().contains(&q)
                    || item
                        .namespace
                        .as_ref()
                        .map(|ns| ns.to_lowercase().contains(&q))
                        .unwrap_or(false)
                    || item
                        .labels
                        .iter()
                        .any(|(k, v)| {
                            k.to_lowercase().contains(&q) || v.to_lowercase().contains(&q)
                        })
            });
        }

        let all = columns_for(self.kind);
        let visible: Vec<&cairn_kube::object::Column> = all
            .iter()
            .enumerate()
            .filter(|(index, column)| *index == 0 || !self.hidden.contains(column.title))
            .map(|(_, column)| column)
            .collect();
        if let Some((title, ascending)) = &self.sort {
            let ascending = *ascending;
            if let Some(column) = visible.iter().find(|column| column.title == title) {
                items.sort_by(|a, b| {
                    let ord = match column.sort_key {
                        Some(key) => key(&a.raw).cmp(&key(&b.raw)),
                        None => (column.get)(&a.raw)
                            .to_lowercase()
                            .cmp(&(column.get)(&b.raw).to_lowercase()),
                    };
                    if ascending { ord } else { ord.reverse() }
                });
            }
        }

        self.rows = Arc::new(
            items
                .iter()
                .map(|item| {
                    let cells = visible
                        .iter()
                        .map(|column| {
                            let text = (column.get)(&item.raw);
                            match column.title {
                                "Status" => Cell::colored(text, macro_status_color(item.severity(), self.kind)),
                                "Age" => Cell::new(text),
                                _ => Cell::new(text),
                            }
                        })
                        .collect();
                    Row::new(item.uid.clone(), cells)
                })
                .collect(),
        );
        self.items = Arc::new(items);
        self.cache_version = version;
        self.cache_namespace = namespaces;
        self.cache_query = query;
    }
}

/// The table's header, built from the visible subset of the kind's columns.
fn table_columns(kind: &str, hidden: &BTreeSet<String>) -> Vec<TableColumn> {
    columns_for(kind)
        .iter()
        .enumerate()
        .filter(|(index, column)| *index == 0 || !hidden.contains(column.title))
        .map(|(_index, column)| {
            let mut tc = TableColumn::new(column.title, column.width);
            if column.sort_key.is_some() {
                tc = tc.numeric();
            }
            // `width` is the built-in proportion weight; the render path scales
            // it to the space the table actually has.
            tc
        })
        .collect()
}

/// The smallest readable width for a column before secondary columns are
/// dropped on a narrow list or while the drawer is open. Name, Status, CPU,
/// Memory and Age stay longest; network/ports/node go first.
fn min_column_width(title: &str) -> f32 {
    match title {
        "Name" | "Release" => 100.0,
        "Namespace" => 72.0,
        "Status" => 68.0,
        "Age" => 46.0,
        "Ready" => 42.0,
        "CPU" | "Memory" => 50.0,
        "Restarts" | "Revision" | "Version" | "Keys" => 46.0,
        "Net In" | "Net Out" | "Ports" | "Node" | "Class" => 52.0,
        "Message" => 140.0,
        "Image" | "Object" | "Schedule" | "Last schedule" => 92.0,
        _ => 50.0,
    }
}

/// The columns an operator reads first when the drawer takes half the list.
/// Everything else is added back only when the remaining width can show it at
/// close to its natural proportion.
fn is_essential_column(title: &str) -> bool {
    matches!(
        title,
        "Name"
            | "Release"
            | "Namespace"
            | "Ready"
            | "Status"
            | "CPU"
            | "Memory"
            | "Age"
            | "Type"
            | "Object"
            | "Message"
    )
}

/// Pick the columns for the available width. Core columns are kept first;
/// secondary columns return in their original order only while the space left
/// can show them without squeezing Status or Name into a few letters.
fn visible_column_indices(columns: &[TableColumn], available: f32) -> Vec<usize> {
    let mut essential: Vec<usize> = (0..columns.len())
        .filter(|&index| {
            index == 0
                || is_essential_column(columns[index].title.as_ref())
                || columns[index].title.as_ref() == "Age"
        })
        .collect();
    let total = |visible: &[usize]| -> f32 {
        visible
            .iter()
            .map(|&index| min_column_width(&columns[index].title))
            .sum()
    };
    while essential.len() > 1 && total(&essential) > available {
        let drop = essential.iter().rposition(|&index| {
            index != 0 && columns[index].title.as_ref() != "Age"
        });
        let Some(position) = drop else { break };
        essential.remove(position);
    }
    let mut chosen = essential;
    // Budget optional columns at their natural width, not at the bare minimum:
    // an extra column is worth showing only if it does not squeeze Status or
    // Name back into unreadable truncation.
    let mut used: f32 = chosen.iter().map(|&index| columns[index].width).sum();
    for index in 0..columns.len() {
        if chosen.contains(&index) || index == 0 {
            continue;
        }
        if used + columns[index].width <= available {
            chosen.push(index);
            used += columns[index].width;
        }
    }
    chosen.sort_unstable();
    chosen
}

/// Turn the selected columns into shares that add up to the available width.
/// Default proportions always fill. Once the operator has custom shares those
/// are respected, including a deliberate total other than one after a drag.
fn resolved_shares(
    columns: &[TableColumn],
    visible: &[usize],
    custom: &BTreeMap<String, f32>,
) -> Vec<f32> {
    let defaults: Vec<f32> = visible
        .iter()
        .map(|&index| columns[index].width.max(1.0))
        .collect();
    if custom.is_empty() {
        let total: f32 = defaults.iter().sum();
        return defaults.iter().map(|width| width / total).collect();
    }
    let known: Vec<Option<f32>> = visible
        .iter()
        .map(|&index| custom.get(columns[index].title.as_ref()).copied())
        .collect();
    if known.iter().all(Option::is_some) {
        return known.into_iter().flatten().collect();
    }
    // A column without a stored share keeps its built-in share. It must not
    // receive `1 - sum(others)`: that residual makes every untouched column
    // move whenever one dragged column changes.
    let default_total: f32 = defaults.iter().sum();
    known
        .into_iter()
        .enumerate()
        .map(|(position, share)| {
            share.unwrap_or_else(|| {
                if default_total > 0.0 {
                    defaults[position] / default_total
                } else {
                    0.0
                }
            })
        })
        .collect()
}

fn macro_status_color(severity: u8, _kind: &str) -> gpui_kit::Rgba {
    // Filled in by the view with the live palette; this keeps the cell builder
    // free of a theme borrow.
    match severity {
        0 => gpui_kit::rgb(0x3fb950),
        1 => gpui_kit::rgb(0xd6a329),
        _ => gpui_kit::rgb(0xf85149),
    }
}

impl Render for ResourceListView {
    fn render(&mut self, window: &mut Window, cx: &mut gpui_kit::Context<Self>) -> AnyElement {
        let p = palette(cx);
        let Some(cluster) = self.cluster(cx) else {
            // A list with no cluster behind it is not an empty cluster. Reuse
            // the overview's wording so the two screens cannot disagree.
            let (title, hint) = self
                .workbench
                .upgrade()
                .map(|wb| wb.read(cx).workspace.disconnected_message())
                .unwrap_or_else(|| ("No cluster connected".into(), String::new()));
            return div()
                .flex()
                .flex_col()
                .flex_1()
                .p(px(24.0))
                .child(empty(IconName::CloudOff, title, hint))
                .into_any_element();
        };
        if !cluster.status().connected && cluster.store().version() == 0 {
            // No rows have ever arrived: either the first pass is still running
            // or it failed. An empty table would read as a cluster with nothing
            // in it, so show the reason instead.
            let (title, hint) = self
                .workbench
                .upgrade()
                .map(|wb| wb.read(cx).workspace.disconnected_message())
                .unwrap_or_else(|| ("Connecting".into(), String::new()));
            return div()
                .flex()
                .flex_col()
                .flex_1()
                .p(px(24.0))
                .child(empty(IconName::CloudOff, title, hint))
                .into_any_element();
        }
        let store = cluster.store();
        let namespace = self.namespaces(cx);
        let query = self.filter.read(cx).text().to_string();
        if store.version() != self.cache_version
            || namespace != self.cache_namespace
            || query != self.cache_query
        {
            self.rebuild(&store, namespace.clone(), query);
        }

        // Fit the columns to the space the window actually gives us: a narrow
        // window shows fewer columns rather than clipping them off the edge.
        // `viewport_size()` is already in logical pixels, so there must be no
        // second /scale_factor here — that used to drop columns on high-DPI
        // displays and to keep them dropped after the window was maximized.
        let viewport = window.viewport_size();
        let viewport_width = f32::from(viewport.width);
        let (drawer, ai) = self
            .workbench
            .upgrade()
            .map(|workbench| {
                let workbench = workbench.read(cx);
                (
                    if workbench.has_drawer() {
                        workbench.drawer_width_for(viewport_width)
                    } else {
                        0.0
                    },
                    workbench.ai_width_for(viewport_width),
                )
            })
            .unwrap_or((0.0, 0.0));
        let available: f32 = (viewport_width
            - (cairn_ui::theme::RAIL_WIDTH + cairn_ui::theme::SIDEBAR_WIDTH)
            - drawer
            - ai
            - 8.0)
            .max(280.0);
        let visible = visible_column_indices(&self.columns, available);
        let shares = resolved_shares(&self.columns, &visible, &self.fractions);
        let mut rendered_columns = Vec::with_capacity(visible.len());
        let mut last_rendered = Vec::with_capacity(visible.len());
        for (position, &index) in visible.iter().enumerate() {
            let mut column = self.columns[index].clone();
            column.width = shares[position] * available;
            last_rendered.push((column.title.to_string(), column.width));
            rendered_columns.push(column);
        }
        self.last_rendered = last_rendered;
        let visible_columns = visible.len();

        let list_select = cx.entity().downgrade();
        let list_sort = cx.entity().downgrade();
        let list_refresh = cx.entity().downgrade();
        let list_columns = cx.entity().downgrade();
        let list_resize = cx.entity().downgrade();
        let items = self.items.clone();
        let workbench = self.workbench.clone();
        let kind = self.kind;
        let columns = std::sync::Arc::new(rendered_columns);
        let rows = std::sync::Arc::new(
            self.rows
                .iter()
                .map(|row| Row {
                    id: row.id.clone(),
                    cells: visible
                        .iter()
                        .filter_map(|&index| row.cells.get(index).cloned())
                        .collect(),
                })
                .collect::<Vec<_>>(),
        );
        let selected = self.selected.clone();
        let sort = self.sort.as_ref().and_then(|(title, ascending)| {
            columns
                .iter()
                .position(|column| column.title.as_ref() == title.as_str())
                .map(|index| (index, *ascending))
        });
        let sort_titles: Vec<String> = columns
            .iter()
            .map(|column| column.title.to_string())
            .collect();
        let count = self.items.len();

        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .h(px(42.0))
                    .px(px(12.0))
                    .flex_shrink_0()
                    .border_b_1()
                    .border_color(p.border_soft)
                    .child(
                        div()
                            .flex_shrink(0.0)
                            .truncate()
                            .text_size(px(13.5))
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child(plural(kind)),
                    )
                    .child(badge(count.to_string(), p.text_muted, Some(p.elevated)))
                    .when(!namespace.is_empty(), |el| {
                        let label = match namespace.len() {
                            1 => namespace[0].clone(),
                            count => format!("{count} namespaces"),
                        };
                        el.child(badge(label, p.cyan, None))
                    })
                    .child(div().flex_1())
                    .child(div().w(px(250.0)).flex_shrink(0.0).child(self.filter.clone()))
                    .child(icon_button(
                        "columns",
                        IconName::Columns3,
                        "Columns",
                        if self.columns_open { p.text } else { p.text_faint },
                        move |_, _, cx| {
                            let _ = list_columns.update(cx, |this, cx| {
                                this.columns_open = !this.columns_open;
                                cx.notify();
                            });
                        },
                    ))
                    .child(icon_button(
                        "refresh-list",
                        IconName::RefreshCw,
                        "Refresh",
                        p.text_faint,
                        move |_, _, cx| {
                            let _ = list_refresh.update(cx, |_, cx| cx.notify());
                        },
                    )),
            )
            .when(count == 0, |el| {
                el.child(empty(
                    IconName::Box,
                    format!("No {} in this view", plural(kind).to_lowercase()),
                    "Change the namespace, clear the filter, or create one",
                ))
            })
            .when(count > 0, |el| {
                el.child(data_table(
                    cx,
                    "resource-table",
                    columns,
                    rows,
                    selected.map(SharedString::from),
                    sort,
                    self.scroll.clone(),
                    move |index: usize, window, cx| {
                        let uid = items.get(index).map(|item| item.uid.clone());
                        let uid_for_detail = uid.clone();
                        let _ = list_select.update(cx, |this, cx| {
                            this.selected = uid;
                            cx.notify();
                        });
                        if let Some(uid) = uid_for_detail {
                            let _ = workbench
                                .update(cx, |wb, cx| wb.select(Some(uid), cx));
                        }
                    },
                    move |index: usize, _window, cx| {
                        let title = sort_titles
                            .get(index)
                            .cloned()
                            .unwrap_or_else(|| "Name".to_string());
                        let _ = list_sort.update(cx, |this, cx| {
                            this.sort = match this.sort.take() {
                                Some((current, ascending)) if current == title => {
                                    Some((title, !ascending))
                                }
                                _ => Some((title, true)),
                            };
                            cx.notify();
                        });
                    },
                    Some(std::sync::Arc::new(
                        move |index: usize, width: f32, commit: bool, _window, cx| {
                            let _ = list_resize.update(cx, |this, cx| {
                                this.set_column_width(index, width, commit, available, cx);
                            });
                        },
                    )),
                ))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .h(px(ROW_HEIGHT))
                    .px(px(12.0))
                    .border_t_1()
                    .border_color(p.border_soft)
                    .gap(px(12.0))
                    .text_size(px(10.0))
                    .text_color(p.text_faint)
                    .font_family(FONT_MONO)
                    .child(format!("{count} objects"))
                    .child("·")
                    .child(format!("api {}", kind_api(kind)))
                    .child(div().flex_1())
                    .child(format!(
                        "{visible_columns}/{} columns",
                        self.columns.len()
                    ))
                    .when(!self.hidden.is_empty(), |el| {
                        el.child("·")
                            .child(format!("{} hidden", self.hidden.len()))
                    })
                    .child("·")
                    .child(match namespace.len() {
                        0 => "all".to_string(),
                        1 => namespace[0].clone(),
                        count => format!("{count} namespaces"),
                    }),
            )
            .when(self.columns_open, |el| el.child(self.columns_panel(cx)))
            .into_any_element()
    }
}

fn kind_api(kind: &str) -> &'static str {
    cairn_kube::kind_info(kind).map(|k| k.api).unwrap_or("v1")
}

#[cfg(test)]
mod tests {
    use super::{
        resolved_shares, table_columns, visible_column_indices,
    };
    use std::collections::{BTreeMap, BTreeSet};

    fn pods() -> Vec<cairn_ui::widget::table::TableColumn> {
        table_columns("Pod", &BTreeSet::new())
    }

    #[test]
    fn default_columns_fill_the_available_width() {
        let columns = pods();
        assert_eq!(columns[0].title, "Name");
        assert_eq!(columns[0].width, 150.0);
        assert!(columns.iter().all(|column| !column.flex));

        let visible = visible_column_indices(&columns, 1148.0);
        assert_eq!(visible.len(), columns.len());
        let shares = resolved_shares(&columns, &visible, &BTreeMap::new());
        let total: f32 = shares.iter().map(|share| share * 1148.0).sum();
        assert!((total - 1148.0).abs() < 0.01);
    }

    #[test]
    fn a_narrow_drawer_keeps_the_age_column_and_drops_secondary_ones() {
        let columns = pods();
        let visible = visible_column_indices(&columns, 578.0);
        let titles: Vec<&str> = visible
            .iter()
            .map(|&index| columns[index].title.as_ref())
            .collect();
        assert!(titles.contains(&"Name"));
        assert!(titles.contains(&"Status"));
        assert!(titles.contains(&"CPU"));
        assert!(titles.contains(&"Memory"));
        assert!(titles.contains(&"Age"));
        assert!(!titles.contains(&"Node"));
        assert!(!titles.contains(&"Ports"));

        let shares = resolved_shares(&columns, &visible, &BTreeMap::new());
        let total: f32 = shares.iter().map(|share| share * 578.0).sum();
        assert!((total - 578.0).abs() < 0.01);
    }

    #[test]
    fn custom_shares_are_not_renormalised_by_another_columns_drag() {
        let columns = pods();
        let visible: Vec<usize> = (0..columns.len()).collect();
        let mut custom = BTreeMap::new();
        for &index in &visible {
            custom.insert(columns[index].title.to_string(), 0.05);
        }
        custom.insert("Name".into(), 0.30);
        let before = resolved_shares(&columns, &visible, &custom);
        custom.insert("CPU".into(), 0.20);
        let after = resolved_shares(&columns, &visible, &custom);
        let name = columns.iter().position(|column| column.title == "Name").unwrap();
        let cpu = columns.iter().position(|column| column.title == "CPU").unwrap();
        assert_eq!(before[name], after[name]);
        assert_eq!(after[cpu], 0.20);
    }

    #[test]
    fn a_partial_custom_map_does_not_recompute_untouched_columns() {
        let columns = pods();
        let visible: Vec<usize> = (0..columns.len()).collect();
        let mut custom = BTreeMap::new();
        custom.insert("Name".into(), 0.35);
        let before = resolved_shares(&columns, &visible, &custom);
        custom.insert("Name".into(), 0.50);
        let after = resolved_shares(&columns, &visible, &custom);
        for (index, column) in columns.iter().enumerate() {
            if column.title != "Name" {
                assert_eq!(before[index], after[index], "{} moved", column.title);
            }
        }
    }
}
