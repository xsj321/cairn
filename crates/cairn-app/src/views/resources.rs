//! The resource list: the pane you spend the day in.
use cairn_ui::theme::px;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use cairn_core::Context as CoreContext;
use cairn_kube::object::{Resource, columns_for, pod_restart_count};
use cairn_kube::{ClusterHandle, Store};
use cairn_ui::theme::{FONT_MONO, Palette, ROW_HEIGHT, palette};
use cairn_ui::widget::table::{Cell, Row, TableColumn, data_table};
use cairn_ui::widget::{TextBox, badge, empty, icon_button};
use gpui_kit::{
    AnyElement, App, ClipboardItem, Entity, Modifiers, MouseButton, Pixels, Point, Render,
    SharedString, UniformListScrollHandle, WeakEntity, Window, div, prelude::*,
};
use gpui_kit::assets::IconName;

use crate::app::Cairn;
use crate::prefs;
use crate::state::plural;

type BatchTargets = Vec<(String, String)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BatchAction {
    Delete,
    Restart,
}

impl BatchAction {
    fn verb(self) -> &'static str {
        match self {
            BatchAction::Delete => "delete",
            BatchAction::Restart => "restart",
        }
    }
}

/// A confirmation is valid only for the same action and the exact object set
/// it was armed against. Changing the selection re-arms instead of letting a
/// stale "confirm" hit rows the operator did not see when they clicked.
fn batch_confirmation_matches(
    confirmed: Option<&(BatchAction, BatchTargets)>,
    action: BatchAction,
    current: &[(String, String)],
) -> bool {
    confirmed.is_some_and(|(armed, targets)| *armed == action && targets.as_slice() == current)
}

fn batch_outcome(verb_past: &str, succeeded: usize, failed: &[String]) -> (String, u8) {
    if failed.is_empty() {
        (
            format!(
                "{verb_past} {succeeded} object{}",
                if succeeded == 1 { "" } else { "s" }
            ),
            1,
        )
    } else {
        let detail = failed
            .iter()
            .take(2)
            .cloned()
            .collect::<Vec<_>>()
            .join("; ");
        (
            format!(
                "{verb_past} {succeeded}, {} failed: {detail}{}",
                failed.len(),
                if failed.len() > 2 { "…" } else { "" }
            ),
            2,
        )
    }
}

fn set_restart_annotation(value: &mut serde_json::Value, stamp: &str) -> bool {
    let Some(template) = value
        .get_mut("spec")
        .and_then(|spec| spec.get_mut("template"))
        .and_then(serde_json::Value::as_object_mut)
    else {
        return false;
    };
    let metadata = template
        .entry("metadata")
        .or_insert_with(|| serde_json::json!({}));
    let Some(metadata) = metadata.as_object_mut() else {
        return false;
    };
    let annotations = metadata
        .entry("annotations")
        .or_insert_with(|| serde_json::json!({}));
    let Some(annotations) = annotations.as_object_mut() else {
        return false;
    };
    annotations.insert("kubectl.kubernetes.io/restartedAt".into(), serde_json::json!(stamp));
    true
}

pub struct ResourceListView {
    workbench: WeakEntity<Cairn>,
    #[allow(dead_code)]
    core: CoreContext,
    kind: &'static str,
    filter: Entity<TextBox>,
    /// Every row selected in this view: click selects one, ctrl/cmd toggles,
    /// shift extends from the anchor, and right-click opens the context menu.
    multi_selected: BTreeSet<String>,
    selection_anchor: Option<usize>,
    /// Window-space position and row UID for the open context menu.
    context_menu: Option<(Point<Pixels>, String)>,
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
    /// Operator-resized widths, keyed by column title.
    widths: BTreeMap<String, f32>,
    columns_open: bool,
    /// Pod network columns are only offered when at least one row has a
    /// measured network rate; otherwise they would be a column of dashes.
    show_net: bool,
    /// Batch action waiting for its second confirmation, tied to the exact
    /// selection snapshot that was armed.
    batch_confirm: Option<(BatchAction, BatchTargets)>,
    batch_busy: bool,
    /// Last batch outcome for the bar while failed rows remain selected.
    batch_notice: Option<(String, u8)>,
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
        let widths = prefs::column_widths(kind);
        let weak = cx.entity().downgrade();
        filter.update(cx, |text_box, _| {
            text_box.set_on_change(Box::new(move |_, _, cx| {
                let _ = weak.update(cx, |_, cx| cx.notify());
            }));
        });
        let show_net = kind != "Pod";
        let columns = Arc::new(table_columns(kind, &hidden, &widths, show_net));
        let view = ResourceListView {
            workbench,
            core,
            kind,
            filter,
            multi_selected: BTreeSet::new(),
            selection_anchor: None,
            context_menu: None,
            sort: None,
            scroll: UniformListScrollHandle::new(),
            cache_version: u64::MAX,
            cache_namespace: Vec::new(),
            cache_query: String::new(),
            items: Arc::new(Vec::new()),
            rows: Arc::new(Vec::new()),
            columns,
            hidden,
            widths,
            // Debug hook: draw the column menu open, so screenshots and the
            // demo script can show it without synthesising a click.
            columns_open: std::env::var("CAIRN_COLUMNS").is_ok_and(|value| value == "1"),
            show_net,
            batch_confirm: None,
            batch_busy: false,
            batch_notice: None,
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
        self.columns = Arc::new(table_columns(
            self.kind,
            &self.hidden,
            &self.widths,
            self.show_net,
        ));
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
        cx: &mut gpui_kit::Context<Self>,
    ) {
        let Some(title) = self.columns.get(index).map(|c| c.title.to_string()) else {
            return;
        };
        if title.is_empty() {
            return;
        }
        let width = width.clamp(48.0, 560.0);
        if commit {
            prefs::set_column_width(self.kind, &title, width);
        }
        self.widths.insert(title, width);
        self.columns = Arc::new(table_columns(
            self.kind,
            &self.hidden,
            &self.widths,
            self.show_net,
        ));
        cx.notify();
    }

    fn toggle_row(&mut self, index: usize, modifiers: gpui_kit::Modifiers, cx: &mut gpui_kit::Context<Self>) {
        let Some(uid) = self.items.get(index).map(|item| item.uid.clone()) else {
            return;
        };
        if modifiers.shift {
            if let Some(anchor) = self.selection_anchor {
                let (low, high) = if anchor <= index {
                    (anchor, index)
                } else {
                    (index, anchor)
                };
                self.multi_selected = self
                    .items
                    .iter()
                    .take(high + 1)
                    .skip(low)
                    .map(|item| item.uid.clone())
                    .collect();
            } else {
                self.multi_selected = BTreeSet::from([uid]);
                self.selection_anchor = Some(index);
            }
        } else if modifiers.control || modifiers.platform {
            if !self.multi_selected.remove(&uid) {
                self.multi_selected.insert(uid);
            }
            self.selection_anchor = Some(index);
        } else {
            self.multi_selected = BTreeSet::from([uid]);
            self.selection_anchor = Some(index);
        }
        self.context_menu = None;
        self.cache_version = u64::MAX;
        cx.notify();
    }

    /// Toggle a row's checkbox. Unlike a plain row click, a checkbox click
    /// always adds or removes that row from the selection without needing a
    /// modifier key; Shift extends a range from the last toggled row.
    fn toggle_check(
        &mut self,
        index: usize,
        modifiers: Modifiers,
        cx: &mut gpui_kit::Context<Self>,
    ) {
        let Some(uid) = self.items.get(index).map(|item| item.uid.clone()) else {
            return;
        };
        if modifiers.shift {
            if let Some(anchor) = self.selection_anchor {
                let (low, high) = if anchor <= index {
                    (anchor, index)
                } else {
                    (index, anchor)
                };
                for item in self.items.iter().take(high + 1).skip(low) {
                    self.multi_selected.insert(item.uid.clone());
                }
            } else {
                self.multi_selected.insert(uid);
                self.selection_anchor = Some(index);
            }
        } else if !self.multi_selected.remove(&uid) {
            self.multi_selected.insert(uid);
            self.selection_anchor = Some(index);
        } else {
            self.selection_anchor = Some(index);
        }
        self.context_menu = None;
        self.cache_version = u64::MAX;
        cx.notify();
    }

    fn open_row(&mut self, index: usize, cx: &mut gpui_kit::Context<Self>) {
        let Some(uid) = self.items.get(index).map(|item| item.uid.clone()) else {
            return;
        };
        self.context_menu = None;
        let workbench = self.workbench.clone();
        let _ = workbench.update(cx, |wb, cx| wb.select(Some(uid), cx));
        cx.notify();
    }

    fn open_context_menu(
        &mut self,
        index: usize,
        position: Point<Pixels>,
        cx: &mut gpui_kit::Context<Self>,
    ) {
        let Some(uid) = self.items.get(index).map(|item| item.uid.clone()) else {
            return;
        };
        if !self.multi_selected.contains(&uid) {
            self.multi_selected = BTreeSet::from([uid.clone()]);
            self.selection_anchor = Some(index);
            self.cache_version = u64::MAX;
        }
        self.context_menu = Some((position, uid));
        cx.notify();
    }

    fn clear_selection(&mut self, cx: &mut gpui_kit::Context<Self>) {
        self.multi_selected.clear();
        self.selection_anchor = None;
        self.context_menu = None;
        self.batch_confirm = None;
        self.batch_notice = None;
        self.cache_version = u64::MAX;
        cx.notify();
    }

    fn copy_selection(&mut self, uids: bool, cx: &mut gpui_kit::Context<Self>) {
        let selected: Vec<&Resource> = self
            .items
            .iter()
            .filter(|item| self.multi_selected.contains(&item.uid))
            .collect();
        let text = if uids {
            selected
                .iter()
                .map(|item| item.uid.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            selected
                .iter()
                .map(|item| item.name.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        };
        if !text.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
        cx.notify();
    }

    fn selected_paths(&self) -> Vec<(String, String)> {
        self.items
            .iter()
            .filter(|item| self.multi_selected.contains(&item.uid))
            .filter_map(|item| {
                let api = cairn_kube::api::api_for(item.kind)?;
                Some((
                    item.uid.clone(),
                    format!("{}/{}", api.path(item.namespace.as_deref()), item.name),
                ))
            })
            .collect()
    }

    fn arm_batch(&mut self, action: BatchAction, cx: &mut gpui_kit::Context<Self>) {
        let targets = self.selected_paths();
        if targets.is_empty() {
            return;
        }
        let count = targets.len();
        self.context_menu = None;
        self.batch_confirm = Some((action, targets));
        self.batch_notice = Some((
            format!(
                "Confirm {} of {count} selected object{}: click again to execute; this cannot be undone.",
                action.verb(),
                if count == 1 { "" } else { "s" }
            ),
            2,
        ));
        cx.notify();
    }

    fn confirm_batch(&mut self, action: BatchAction, cx: &mut gpui_kit::Context<Self>) {
        if self.batch_busy {
            return;
        }
        let current = self.selected_paths();
        if current.is_empty() {
            self.batch_confirm = None;
            self.batch_notice = None;
            cx.notify();
            return;
        }
        if !batch_confirmation_matches(self.batch_confirm.as_ref(), action, &current) {
            let count = current.len();
            self.batch_confirm = Some((action, current));
            self.batch_notice = Some((
                format!(
                    "Confirm {} of {count} selected object{}: click again to execute; this cannot be undone.",
                    action.verb(),
                    if count == 1 { "" } else { "s" }
                ),
                2,
            ));
            cx.notify();
            return;
        }
        let Some((_, targets)) = self.batch_confirm.take() else {
            return;
        };
        match action {
            BatchAction::Delete => self.batch_delete(targets, cx),
            BatchAction::Restart => self.batch_restart(targets, cx),
        }
    }

    fn batch_delete(&mut self, targets: BatchTargets, cx: &mut gpui_kit::Context<Self>) {
        let Some(cluster) = self.cluster(cx) else {
            self.batch_notice = Some(("No cluster connected".into(), 2));
            cx.notify();
            return;
        };
        let store = cluster.store();
        let client = cluster.client();
        let weak = cx.entity().downgrade();
        if let Some(client) = client {
            self.batch_busy = true;
            self.batch_confirm = None;
            self.batch_notice = None;
            cx.notify();
            cx.spawn(async move |_, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        let mut removed = Vec::new();
                        let mut failed = Vec::new();
                        for (uid, path) in targets {
                            match client.delete(&path) {
                                Ok(()) => removed.push(uid),
                                Err(error) => failed.push(format!("{path}: {error}")),
                            }
                        }
                        (removed, failed)
                    })
                    .await;
                let (removed, failed) = result;
                let succeeded = removed.len();
                let notice = batch_outcome("Deleted", succeeded, &failed);
                let _ = weak.update(cx, |this, cx| {
                    for uid in removed {
                        store.remove(&uid);
                        this.multi_selected.remove(&uid);
                    }
                    this.batch_busy = false;
                    this.batch_notice = Some(notice.clone());
                    this.cache_version = u64::MAX;
                    let _ = this.workbench.update(cx, |workbench, cx| {
                        workbench.toast(notice.0.clone(), notice.1, cx);
                    });
                    cx.notify();
                });
            })
            .detach();
        } else {
            let count = targets.len();
            for (uid, _) in targets {
                store.remove(&uid);
                self.multi_selected.remove(&uid);
            }
            self.batch_confirm = None;
            self.cache_version = u64::MAX;
            let notice = format!(
                "Deleted {count} object{} from the simulator",
                if count == 1 { "" } else { "s" }
            );
            self.batch_notice = Some((notice.clone(), 1));
            let _ = self
                .workbench
                .update(cx, |workbench, cx| workbench.toast(notice, 1, cx));
            cx.notify();
        }
    }

    fn batch_restart(&mut self, targets: BatchTargets, cx: &mut gpui_kit::Context<Self>) {
        let Some(cluster) = self.cluster(cx) else {
            self.batch_notice = Some(("No cluster connected".into(), 2));
            cx.notify();
            return;
        };
        let store = cluster.store();
        let client = cluster.client();
        let weak = cx.entity().downgrade();
        if let Some(client) = client {
            self.batch_busy = true;
            self.batch_confirm = None;
            self.batch_notice = None;
            cx.notify();
            cx.spawn(async move |_, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        let stamp = cairn_kube::object::rfc3339_now();
                        let mut succeeded = 0usize;
                        let mut failed = Vec::new();
                        for (_, path) in targets {
                            let patch = serde_json::json!({
                                "spec": {"template": {"metadata": {"annotations": {
                                    "kubectl.kubernetes.io/restartedAt": stamp
                                }}}}
                            });
                            match client.merge_patch(&path, &patch) {
                                Ok(_) => succeeded += 1,
                                Err(error) => failed.push(format!("{path}: {error}")),
                            }
                        }
                        (succeeded, failed)
                    })
                    .await;
                let (succeeded, failed) = result;
                let notice = batch_outcome("Restarted", succeeded, &failed);
                let _ = weak.update(cx, |this, cx| {
                    this.batch_busy = false;
                    this.batch_notice = Some(notice.clone());
                    this.cache_version = u64::MAX;
                    let _ = this.workbench.update(cx, |workbench, cx| {
                        workbench.toast(notice.0.clone(), notice.1, cx);
                    });
                    cx.notify();
                });
            })
            .detach();
        } else {
            let stamp = cairn_kube::object::rfc3339_now();
            let mut succeeded = 0usize;
            let mut failed = Vec::new();
            for (uid, path) in targets {
                let Some(resource) = store.get(&uid) else {
                    failed.push(format!("{path}: no longer in the store"));
                    continue;
                };
                let mut value = resource.raw.as_ref().clone();
                if !set_restart_annotation(&mut value, &stamp) {
                    failed.push(format!("{path}: has no pod template to restart"));
                    continue;
                }
                match cairn_kube::object::Resource::parse(resource.kind, value) {
                    Some(next) => {
                        store.upsert(next);
                        succeeded += 1;
                    }
                    None => failed.push(format!("{path}: could not rebuild the object")),
                }
            }
            self.batch_confirm = None;
            self.cache_version = u64::MAX;
            let notice = batch_outcome("Restarted", succeeded, &failed);
            self.batch_notice = Some(notice.clone());
            let _ = self
                .workbench
                .update(cx, |workbench, cx| workbench.toast(notice.0, notice.1, cx));
            cx.notify();
        }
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
                let is_net = self.kind == "Pod" && title.starts_with("Net ");
                let unavailable = is_net && !self.show_net;
                let visible = index == 0 || (!self.hidden.contains(title) && !unavailable);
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
                    .when(!pinned && !unavailable, |el| {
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
                    .when(unavailable, |el| {
                        el.child(
                            div()
                                .text_size(px(9.0))
                                .text_color(p.text_faint)
                                .child("no metrics"),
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
            .occlude()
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
                                this.widths.clear();
                                this.columns = Arc::new(table_columns(
                                    this.kind,
                                    &this.hidden,
                                    &this.widths,
                                    this.show_net,
                                ));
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

    fn rebuild(
        &mut self,
        store: &Store,
        namespaces: Vec<String>,
        query: String,
        p: &Palette,
    ) {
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

        let show_net = self.kind != "Pod"
            || items.iter().any(|item| {
                item.raw.pointer("/metrics/network_rx_bps").is_some()
                    || item.raw.pointer("/metrics/network_tx_bps").is_some()
            });
        if show_net != self.show_net {
            self.show_net = show_net;
            self.columns = Arc::new(table_columns(
                self.kind,
                &self.hidden,
                &self.widths,
                self.show_net,
            ));
        }

        let all = columns_for(self.kind);
        let visible: Vec<&cairn_kube::object::Column> = all
            .iter()
            .enumerate()
            .filter(|(index, column)| {
                *index == 0
                    || (!self.hidden.contains(column.title)
                        && (self.show_net || !column.title.starts_with("Net ")))
            })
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
        } else if self.kind == "Pod" {
            // The default order is risk-first: unhealthy pods come before
            // healthy ones, then the most-restarted, then by name.
            items.sort_by(|a, b| {
                b.severity()
                    .cmp(&a.severity())
                    .then_with(|| {
                        pod_restart_count(&b.raw).cmp(&pod_restart_count(&a.raw))
                    })
                    .then_with(|| a.name.cmp(&b.name))
            });
        }

        let selected = &self.multi_selected;
        let rows: Vec<Row> = items
            .iter()
            .map(|item| {
                let checked = selected.contains(&item.uid);
                let mut cells: Vec<Cell> = vec![Cell::colored(
                    if checked { "✓" } else { "☐" },
                    if checked { p.accent } else { p.text_faint },
                )];
                cells.extend(visible
                    .iter()
                    .map(|column| {
                        let text = (column.get)(&item.raw);
                        match column.title {
                            "Status" => {
                                let icon = status_icon(&text, item.severity(), self.kind);
                                Cell::colored(text, p.severity(item.severity())).with_icon(icon)
                            }
                            "Restarts" if self.kind == "Pod" => {
                                let count = text.parse::<i64>().unwrap_or(0);
                                if count > 0 {
                                    let color = if count >= 5 { p.danger } else { p.warning };
                                    Cell::colored(text, color).with_icon(IconName::TriangleAlert)
                                } else {
                                    Cell::new(text)
                                }
                            }
                            "CPU" if self.kind == "Pod" => Cell::new(text).mono(),
                            "Memory" if self.kind == "Pod" => Cell::new(text).mono(),
                            _ => Cell::new(text),
                        }
                    }));
                Row::new(item.uid.clone(), cells).selected(checked)
            })
            .collect();
        self.rows = Arc::new(rows);
        self.items = Arc::new(items);
        self.cache_version = version;
        self.cache_namespace = namespaces;
        self.cache_query = query;
    }

    fn batch_bar(&self, cx: &mut gpui_kit::Context<Self>) -> AnyElement {
        let p = palette(cx);
        let count = self.multi_selected.len();
        let current = self.selected_paths();
        let delete_armed =
            batch_confirmation_matches(self.batch_confirm.as_ref(), BatchAction::Delete, &current);
        let restart_armed =
            batch_confirmation_matches(self.batch_confirm.as_ref(), BatchAction::Restart, &current);
        let busy = self.batch_busy;
        let delete_label = if busy {
            "Working…".to_string()
        } else if delete_armed {
            format!("Confirm delete {count}")
        } else {
            "Delete".to_string()
        };
        let restart_label = if busy {
            "Working…".to_string()
        } else if restart_armed {
            format!("Confirm restart {count}")
        } else {
            "Restart".to_string()
        };
        let weak_clear = cx.entity().downgrade();
        let weak_names = cx.entity().downgrade();
        let weak_uids = cx.entity().downgrade();
        let weak_delete = cx.entity().downgrade();
        let weak_restart = cx.entity().downgrade();
        div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .h(px(32.0))
            .px(px(12.0))
            .flex_shrink_0()
            .bg(p.accent_soft)
            .border_b_1()
            .border_color(p.accent.opacity(0.35))
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(px(11.0))
                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                    .text_color(p.text)
                    .child(format!("{count} selected")),
            )
            .when_some(self.batch_notice.clone(), |el, (text, level)| {
                el.child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .text_size(px(10.0))
                        .text_color(if level >= 2 { p.danger } else { p.success })
                        .child(text),
                )
            })
            .when(self.batch_notice.is_none(), |el| el.child(div().flex_1()))
            .child(
                div()
                    .id("batch-delete")
                    .flex_shrink_0()
                    .px(px(8.0))
                    .h(px(22.0))
                    .flex()
                    .items_center()
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(p.danger.opacity(if delete_armed { 0.9 } else { 0.5 }))
                    .when(delete_armed, |el| el.bg(p.danger.opacity(0.16)))
                    .cursor_pointer()
                    .hover(|style| style.bg(p.hover))
                    .text_size(px(10.5))
                    .text_color(p.danger)
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        let _ = weak_delete
                            .update(cx, |this, cx| this.confirm_batch(BatchAction::Delete, cx));
                    })
                    .child(delete_label),
            )
            .when(self.kind == "Deployment", |el| {
                el.child(
                    div()
                        .id("batch-restart")
                        .flex_shrink_0()
                        .px(px(8.0))
                        .h(px(22.0))
                        .flex()
                        .items_center()
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(if restart_armed { p.danger.opacity(0.9) } else { p.border })
                        .when(restart_armed, |el| el.bg(p.danger.opacity(0.16)))
                        .cursor_pointer()
                        .hover(|style| style.bg(p.hover))
                        .text_size(px(10.5))
                        .text_color(if restart_armed { p.danger } else { p.text_muted })
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            let _ = weak_restart
                                .update(cx, |this, cx| this.confirm_batch(BatchAction::Restart, cx));
                        })
                        .child(restart_label),
                )
            })
            .child(
                div()
                    .id("batch-copy-names")
                    .flex_shrink_0()
                    .px(px(8.0))
                    .h(px(22.0))
                    .flex()
                    .items_center()
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(p.border)
                    .cursor_pointer()
                    .hover(|style| style.bg(p.hover))
                    .text_size(px(10.5))
                    .text_color(p.text_muted)
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        let _ = weak_names.update(cx, |this, cx| this.copy_selection(false, cx));
                    })
                    .child("Copy names"),
            )
            .child(
                div()
                    .id("batch-copy-uids")
                    .flex_shrink_0()
                    .px(px(8.0))
                    .h(px(22.0))
                    .flex()
                    .items_center()
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(p.border)
                    .cursor_pointer()
                    .hover(|style| style.bg(p.hover))
                    .text_size(px(10.5))
                    .text_color(p.text_muted)
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        let _ = weak_uids.update(cx, |this, cx| this.copy_selection(true, cx));
                    })
                    .child("Copy UIDs"),
            )
            .child(
                div()
                    .id("batch-clear")
                    .flex_shrink_0()
                    .px(px(8.0))
                    .h(px(22.0))
                    .flex()
                    .items_center()
                    .rounded(px(4.0))
                    .cursor_pointer()
                    .hover(|style| style.bg(p.hover))
                    .text_size(px(10.5))
                    .text_color(p.text_muted)
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        let _ = weak_clear.update(cx, |this, cx| this.clear_selection(cx));
                    })
                    .child("Clear"),
            )
            .into_any_element()
    }

    fn context_menu(&self, cx: &mut gpui_kit::Context<Self>) -> Option<AnyElement> {
        let (position, uid) = self.context_menu.clone()?;
        let p = palette(cx);
        if !self.multi_selected.contains(&uid) {
            return None;
        }
        let count = self.multi_selected.len();
        let weak_copy = cx.entity().downgrade();
        let weak_uids = cx.entity().downgrade();
        let weak_clear = cx.entity().downgrade();
        let weak_close = cx.entity().downgrade();
        let weak_delete = cx.entity().downgrade();
        let weak_restart = cx.entity().downgrade();
        let item = self.items.iter().find(|item| item.uid == uid);
        let detail_enabled = item.is_some();
        let detail_weak = cx.entity().downgrade();
        let detail_index = self.items.iter().position(|item| item.uid == uid);
        let mut menu = div()
            .id("resource-context-menu")
            .occlude()
            .w(px(196.0))
            .p(px(4.0))
            .rounded(px(8.0))
            .bg(p.elevated)
            .border_1()
            .border_color(p.border)
            .shadow_lg()
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.context_menu = None;
                cx.notify();
            }));
        if detail_enabled {
            menu = menu.child(
                div()
                    .id("context-open-detail")
                    .flex()
                    .items_center()
                    .gap(px(7.0))
                    .h(px(28.0))
                    .px(px(8.0))
                    .rounded(px(5.0))
                    .cursor_pointer()
                    .hover(|style| style.bg(p.hover))
                    .text_size(px(11.5))
                    .text_color(p.text)
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        let _ = detail_weak.update(cx, |this, cx| {
                            if let Some(index) = detail_index {
                                this.open_row(index, cx);
                            }
                        });
                    })
                    .child("Open details"),
            );
        }
        if count > 1 {
            menu = menu.child(
                div()
                    .px(px(8.0))
                    .py(px(4.0))
                    .text_size(px(10.0))
                    .text_color(p.text_faint)
                    .child(format!("{count} rows selected")),
            );
        }
        let menu = menu
            .child(
                div()
                    .id("context-delete")
                    .flex()
                    .items_center()
                    .h(px(28.0))
                    .px(px(8.0))
                    .rounded(px(5.0))
                    .cursor_pointer()
                    .hover(|style| style.bg(p.hover))
                    .text_size(px(11.5))
                    .text_color(p.danger)
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        let _ = weak_delete.update(cx, |this, cx| {
                            this.arm_batch(BatchAction::Delete, cx);
                        });
                    })
                    .child("Delete selected"),
            )
            .when(self.kind == "Deployment", |el| {
                el.child(
                    div()
                        .id("context-restart")
                        .flex()
                        .items_center()
                        .h(px(28.0))
                        .px(px(8.0))
                        .rounded(px(5.0))
                        .cursor_pointer()
                        .hover(|style| style.bg(p.hover))
                        .text_size(px(11.5))
                        .text_color(p.text)
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            let _ = weak_restart.update(cx, |this, cx| {
                                this.arm_batch(BatchAction::Restart, cx);
                            });
                        })
                        .child("Restart selected"),
                )
            })
            .child(
                div()
                    .id("context-copy-names")
                    .flex()
                    .items_center()
                    .h(px(28.0))
                    .px(px(8.0))
                    .rounded(px(5.0))
                    .cursor_pointer()
                    .hover(|style| style.bg(p.hover))
                    .text_size(px(11.5))
                    .text_color(p.text)
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        let _ = weak_copy.update(cx, |this, cx| this.copy_selection(false, cx));
                    })
                    .child("Copy names"),
            )
            .child(
                div()
                    .id("context-copy-uids")
                    .flex()
                    .items_center()
                    .h(px(28.0))
                    .px(px(8.0))
                    .rounded(px(5.0))
                    .cursor_pointer()
                    .hover(|style| style.bg(p.hover))
                    .text_size(px(11.5))
                    .text_color(p.text)
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        let _ = weak_uids.update(cx, |this, cx| this.copy_selection(true, cx));
                    })
                    .child("Copy UIDs"),
            )
            .child(
                div()
                    .id("context-clear")
                    .flex()
                    .items_center()
                    .h(px(28.0))
                    .px(px(8.0))
                    .rounded(px(5.0))
                    .cursor_pointer()
                    .hover(|style| style.bg(p.hover))
                    .text_size(px(11.5))
                    .text_color(p.text_muted)
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        let _ = weak_clear.update(cx, |this, cx| this.clear_selection(cx));
                    })
                    .child("Clear selection"),
            )
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                let _ = weak_close.update(cx, |this, _| this.context_menu = None);
            });
        Some(
            gpui_kit::anchored()
                .position(position)
                .snap_to_window()
                .child(menu)
                .into_any_element(),
        )
    }
}

fn status_icon(text: &str, severity: u8, kind: &str) -> IconName {
    if kind == "Pod" {
        let lower = text.to_lowercase();
        if lower.contains("running")
            || lower.contains("ready")
            || lower == "succeeded"
            || lower == "completed"
        {
            return IconName::CirclePlay;
        }
        if lower.contains("pending")
            || lower.contains("creating")
            || lower.contains("initializing")
            || lower.contains("terminating")
        {
            return IconName::TriangleAlert;
        }
        if lower.contains("fail")
            || lower.contains("error")
            || lower.contains("crash")
            || lower.contains("backoff")
            || lower.contains("unknown")
            || lower.contains("notready")
        {
            return IconName::CircleStop;
        }
    }
    match severity {
        0 => IconName::CirclePlay,
        1 => IconName::TriangleAlert,
        _ => IconName::CircleStop,
    }
}

/// The table's header, built from the visible subset of the kind's columns.
fn table_columns(
    kind: &str,
    hidden: &BTreeSet<String>,
    widths: &BTreeMap<String, f32>,
    show_net: bool,
) -> Vec<TableColumn> {
    let mut result = vec![TableColumn::new("", 30.0).fixed()];
    result.extend(
        columns_for(kind)
            .iter()
            .enumerate()
            .filter(|(index, column)| {
                *index == 0
                    || (!hidden.contains(column.title)
                        && (show_net || !column.title.starts_with("Net ")))
            })
            .map(|(index, column)| {
                let saved = widths.get(column.title).copied();
                let width = saved.unwrap_or(column.width).clamp(48.0, 560.0);
                let mut tc = TableColumn::new(column.title, width.max(56.0));
                if column.sort_key.is_some() {
                    tc = tc.numeric();
                }
                // Default columns size themselves from their content. A column the
                // operator has explicitly resized keeps that width.
                if saved.is_some() {
                    tc = tc.fixed();
                }
                let _ = index;
                tc
            }),
    );
    result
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
            self.rebuild(&store, namespace.clone(), query, &p);
        }

        // Fit the columns to the space the window actually gives us: a narrow
        // window shows fewer columns rather than clipping them off the edge.
        // `viewport_size()` is already in logical pixels, so there must be no
        // second /scale_factor here — that used to drop columns on high-DPI
        // displays and to keep them dropped after the window was maximized.
        let viewport = window.viewport_size();
        let ai_reserved = self
            .workbench
            .upgrade()
            .map(|wb| wb.read(cx).ai_dock_reserved_width(f32::from(viewport.width)))
            .unwrap_or(0.0);
        let available: f32 = f32::from(viewport.width)
            - (crate::app::rail_width() + cairn_ui::theme::SIDEBAR_WIDTH)
            - ai_reserved
            - 8.0;
        let fitted_all = cairn_ui::widget::table::fitted_columns(&self.columns, &self.rows);
        let mut used = 0.0;
        let mut visible_columns = 0usize;
        for (index, column) in fitted_all.iter().enumerate() {
            let width = if column.flex { 150.0 } else { column.width };
            if index > 0 && used + width > available {
                break;
            }
            used += width;
            visible_columns += 1;
        }
        let visible_columns = visible_columns.max(2).min(self.columns.len());

        let list_toggle = cx.entity().downgrade();
        let list_context = cx.entity().downgrade();
        let list_open_cell = cx.entity().downgrade();
        let list_sort = cx.entity().downgrade();
        let list_refresh = cx.entity().downgrade();
        let list_columns = cx.entity().downgrade();
        let list_resize = cx.entity().downgrade();
        let kind = self.kind;
        let columns = std::sync::Arc::new(
            fitted_all
                .iter()
                .take(visible_columns)
                .cloned()
                .collect::<Vec<_>>(),
        );
        let rows = std::sync::Arc::new(
            self.rows
                .iter()
                .map(|row| Row {
                    id: row.id.clone(),
                    cells: row.cells.iter().take(visible_columns).cloned().collect(),
                    selected: row.selected,
                })
                .collect::<Vec<_>>(),
        );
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
        let selected_count = self.multi_selected.len();
        let batch_bar = (selected_count > 0).then(|| self.batch_bar(cx));
        let context_menu = self.context_menu(cx);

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
            .when_some(batch_bar, |el, bar| el.child(bar))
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
                    None,
                    sort,
                    self.scroll.clone(),
                    move |index: usize, _button, _click_count, modifiers, _window, cx| {
                        let _ = list_toggle.update(cx, |this, cx| {
                            if modifiers.control || modifiers.platform || modifiers.shift {
                                this.toggle_row(index, modifiers, cx);
                            } else {
                                this.open_row(index, cx);
                            }
                        });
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
                                this.set_column_width(index, width, commit, cx);
                            });
                        },
                    )),
                    Some(std::sync::Arc::new(
                        move |index: usize, modifiers, _window, cx| {
                            let _ = list_open_cell.update(cx, |this, cx| {
                                this.toggle_check(index, modifiers, cx);
                            });
                        },
                    )),
                    Some(std::sync::Arc::new(
                        move |index: usize, position, _window, cx| {
                            let _ = list_context.update(cx, |this, cx| {
                                this.open_context_menu(index, position, cx);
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
                    .when(selected_count > 0, |el| {
                        el.child("·").child(format!("{selected_count} selected"))
                    })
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
            .when_some(context_menu, |el, menu| el.child(menu))
            .into_any_element()
    }
}

fn kind_api(kind: &str) -> &'static str {
    cairn_kube::kind_info(kind).map(|k| k.api).unwrap_or("v1")
}

#[cfg(test)]
mod tests {
    use super::{
        BatchAction, batch_confirmation_matches, batch_outcome, set_restart_annotation,
    };
    use serde_json::json;

    #[test]
    fn a_batch_confirmation_is_bound_to_action_and_exact_selection() {
        let targets = vec![
            ("uid-a".to_string(), "/api/v1/pods/a".to_string()),
            ("uid-b".to_string(), "/api/v1/pods/b".to_string()),
        ];
        let armed = Some((BatchAction::Delete, targets.clone()));
        assert!(batch_confirmation_matches(
            armed.as_ref(),
            BatchAction::Delete,
            &targets
        ));
        assert!(!batch_confirmation_matches(
            armed.as_ref(),
            BatchAction::Restart,
            &targets
        ));
        let fewer = vec![targets[0].clone()];
        assert!(!batch_confirmation_matches(
            armed.as_ref(),
            BatchAction::Delete,
            &fewer
        ));
        assert!(!batch_confirmation_matches(
            None,
            BatchAction::Delete,
            &targets
        ));
    }

    #[test]
    fn batch_outcomes_report_failures_instead_of_swallowing_them() {
        let (message, level) = batch_outcome("Deleted", 2, &[]);
        assert_eq!((message.as_str(), level), ("Deleted 2 objects", 1));
        let (message, level) =
            batch_outcome("Deleted", 1, &["/api/v1/pods/a: forbidden".into()]);
        assert_eq!(level, 2);
        assert!(message.contains("1 failed"));
        assert!(message.contains("forbidden"));
    }

    #[test]
    fn restart_annotation_is_added_even_when_annotations_were_missing() {
        let mut deployment = json!({"spec": {"template": {"metadata": {}}}});
        assert!(set_restart_annotation(&mut deployment, "2026-12-17T00:00:00Z"));
        assert_eq!(
            deployment["spec"]["template"]["metadata"]["annotations"]
                ["kubectl.kubernetes.io/restartedAt"],
            "2026-12-17T00:00:00Z"
        );
        let mut pod = json!({"spec": {"containers": []}});
        assert!(!set_restart_annotation(&mut pod, "2026-12-17T00:00:00Z"));
    }
}
