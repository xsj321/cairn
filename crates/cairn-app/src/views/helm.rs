//! Helm releases.
//!
//! The list is read from the cluster, not from Helm's local storage: every row is
//! a Secret of type `helm.sh/release.v1`, decoded in `cairn_kube::helm`. That
//! means a release installed by CI, by another laptop, or by `helm` thirty
//! seconds ago shows up here without a refresh button.
//!
//! Writes go through the local `helm` CLI against the LIVE cluster, because a
//! rollback is not a single HTTP PATCH: Helm has to re-apply the old manifest,
//! create a new revision Secret and mark the previous one superseded. Faking
//! that by editing a Secret would leave the workloads untouched. DEMO has no
//! real cluster, so writes are disabled there instead of being simulated (§6.1).

use std::process::Command;
use std::sync::Arc;

use cairn_core::Context as CoreContext;
use cairn_kube::helm::{self, Release};
use cairn_ui::theme::{FONT_MONO, RADIUS, ROW_HEIGHT, palette};
use cairn_ui::widget::table::{Cell, Row, TableColumn, data_table};
use cairn_ui::widget::{TextBox, badge, empty, icon, kv_mono};
use gpui_kit::{
    AnyElement, App, Entity, MouseButton, Render, SharedString, UniformListScrollHandle,
    WeakEntity, Window, div, prelude::*, px,
};
use gpui_kit::assets::IconName;

use crate::app::Cairn;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HelmOp {
    Install,
    Upgrade,
    Rollback,
    Uninstall,
}

impl HelmOp {
    fn label(self) -> &'static str {
        match self {
            HelmOp::Install => "install",
            HelmOp::Upgrade => "upgrade",
            HelmOp::Rollback => "rollback",
            HelmOp::Uninstall => "uninstall",
        }
    }
}

pub struct HelmView {
    workbench: WeakEntity<Cairn>,
    #[allow(dead_code)]
    core: CoreContext,
    selected: Option<String>,
    scroll: UniformListScrollHandle,
    cache_version: u64,
    cache_namespace: Option<String>,
    releases: Arc<Vec<Release>>,
    /// All revisions, not just the newest one: rollback needs a target.
    history: Vec<Release>,
    rows: Arc<Vec<Row>>,
    name: Entity<TextBox>,
    chart: Entity<TextBox>,
    values: Entity<TextBox>,
    revision: Entity<TextBox>,
    error: Option<String>,
    message: Option<String>,
    busy: bool,
    confirm_uninstall: bool,
    op_seq: u64,
}

impl HelmView {
    pub fn new(
        workbench: WeakEntity<Cairn>,
        core: CoreContext,
        cx: &mut gpui_kit::Context<Self>,
    ) -> HelmView {
        HelmView {
            workbench,
            core,
            selected: None,
            scroll: UniformListScrollHandle::new(),
            cache_version: u64::MAX,
            cache_namespace: None,
            releases: Arc::new(Vec::new()),
            history: Vec::new(),
            rows: Arc::new(Vec::new()),
            name: cx.new(|cx| TextBox::new("release name (install)", cx)),
            chart: cx.new(|cx| TextBox::new("chart: ./chart or repo/name", cx)),
            values: cx.new(|cx| TextBox::new("values.yaml (optional)", cx)),
            revision: cx.new(|cx| TextBox::new("revision (rollback)", cx)),
            error: None,
            message: None,
            busy: false,
            confirm_uninstall: false,
            op_seq: 0,
        }
    }

    fn rebuild(&mut self, secrets: &[cairn_kube::Resource], namespace: Option<String>) {
        let mut releases = helm::releases(secrets);
        let mut history = helm::history(secrets);
        if let Some(namespace) = &namespace {
            releases.retain(|release| &release.namespace == namespace);
            history.retain(|release| &release.namespace == namespace);
        }
        let p = |level: u8| palette_severity(level);
        self.rows = Arc::new(
            releases
                .iter()
                .map(|release| {
                    Row::new(
                        SharedString::from(format!("{}:{}", release.namespace, release.name)),
                        vec![
                            Cell::new(release.name.clone()),
                            Cell::colored(release.short_status().to_string(), p(release.severity())),
                            Cell::new(release.chart.clone()),
                            Cell::new(release.chart_version.clone()).mono(),
                            Cell::new(release.namespace.clone()),
                            Cell::new(format!("v{}", release.revision)).mono(),
                            Cell::new(release.updated.clone()),
                        ],
                    )
                })
                .collect(),
        );
        self.releases = Arc::new(releases);
        self.history = history;
    }

    fn cluster(&self, cx: &App) -> Option<cairn_kube::ClusterHandle> {
        self.workbench.upgrade()?.read(cx).cluster()
    }

    fn selected_release(&self) -> Option<&Release> {
        let key = self.selected.as_ref()?;
        self.releases
            .iter()
            .find(|release| format!("{}:{}", release.namespace, release.name) == *key)
    }

    fn run(&mut self, op: HelmOp, cx: &mut gpui_kit::Context<Self>) {
        if self.busy {
            return;
        }
        let Some(cluster) = self.cluster(cx) else {
            self.error = Some("No cluster connection is active.".into());
            cx.notify();
            return;
        };
        if cluster.client().is_none() {
            self.error = Some(
                "Helm writes need a LIVE cluster and the `helm` CLI. The DEMO cluster is read-only."
                    .into(),
            );
            cx.notify();
            return;
        }
        let selected = self.selected_release().cloned();
        if op != HelmOp::Install && selected.is_none() {
            self.error = Some("Select a release first.".into());
            cx.notify();
            return;
        }
        if op == HelmOp::Uninstall && !self.confirm_uninstall {
            self.confirm_uninstall = true;
            self.message = Some(
                "Uninstall removes the release's resources and history. Click Uninstall again to confirm - this cannot be undone from Cairn.".into(),
            );
            cx.notify();
            return;
        }
        self.confirm_uninstall = false;

        let typed_name = self.name.read(cx).text().trim().to_string();
        let name = if op == HelmOp::Install {
            typed_name
        } else {
            selected.as_ref().unwrap().name.clone()
        };
        let namespace = selected
            .as_ref()
            .map(|release| release.namespace.clone())
            .or_else(|| {
                self.workbench
                    .upgrade()
                    .and_then(|wb| wb.read(cx).workspace.namespace.clone())
            })
            .unwrap_or_else(|| "default".into());
        let chart = self.chart.read(cx).text().trim().to_string();
        let values = self.values.read(cx).text().trim().to_string();
        let revision = self.revision.read(cx).text().trim().to_string();
        let context = cluster.info().name.clone();
        let args = match helm_command(
            op,
            &name,
            &namespace,
            &context,
            &chart,
            &values,
            &revision,
        ) {
            Ok(args) => args,
            Err(error) => {
                self.error = Some(error);
                cx.notify();
                return;
            }
        };

        let seq = self.op_seq + 1;
        self.op_seq = seq;
        self.busy = true;
        self.error = None;
        self.message = None;
        cx.notify();

        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { run_helm(&args) })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if this.op_seq != seq {
                    return;
                }
                this.busy = false;
                match result {
                    Ok(text) => {
                        this.message = Some(format!("helm {} succeeded: {text}", op.label()));
                        this.error = None;
                    }
                    Err(error) => {
                        this.error = Some(format!("helm {} failed: {error}", op.label()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn ops_panel(&mut self, live: bool, cx: &mut gpui_kit::Context<Self>) -> AnyElement {
        let p = palette(cx);
        let enabled = live && !self.busy;
        let weak = cx.entity().downgrade();
        let button = |op: HelmOp,
                      id: &'static str,
                      label: &'static str,
                      color: gpui_kit::Rgba,
                      enabled: bool| {
            let weak = weak.clone();
            div()
                .id(id)
                .px(px(9.0))
                .py(px(4.0))
                .rounded(px(4.0))
                .border_1()
                .border_color(if enabled { color } else { p.border })
                .bg(if enabled { color.opacity(0.12) } else { p.elevated })
                .cursor_pointer()
                .hover(|s| s.bg(color.opacity(0.2)))
                .text_size(px(10.5))
                .text_color(if enabled { color } else { p.text_faint })
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    let _ = weak.update(cx, |this, cx| this.run(op, cx));
                })
                .child(label)
                .into_any_element()
        };
        let name = self.name.clone();
        let chart = self.chart.clone();
        let values = self.values.clone();
        let revision = self.revision.clone();
        let uninstall_label = if self.confirm_uninstall {
            "Confirm uninstall"
        } else {
            "Uninstall"
        };

        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .mx(px(12.0))
            .mb(px(10.0))
            .p(px(10.0))
            .rounded(px(RADIUS))
            .bg(p.panel)
            .border_1()
            .border_color(p.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(icon(IconName::Terminal, 12.0, p.purple))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .child("Helm operations"),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_size(px(9.5))
                            .text_color(if live { p.success } else { p.warning })
                            .child(if live {
                                "LIVE - local helm CLI"
                            } else {
                                "DEMO - read-only"
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(px(8.0))
                    .child(div().w(px(160.0)).child(name))
                    .child(div().w(px(200.0)).child(chart))
                    .child(div().w(px(160.0)).child(values))
                    .child(div().w(px(120.0)).child(revision)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(px(6.0))
                    .child(button(HelmOp::Install, "helm-install", "Install", p.success, enabled))
                    .child(button(HelmOp::Upgrade, "helm-upgrade", "Upgrade", p.accent, enabled))
                    .child(button(
                        HelmOp::Rollback,
                        "helm-rollback",
                        "Rollback",
                        p.cyan,
                        enabled,
                    ))
                    .child(button(
                        HelmOp::Uninstall,
                        "helm-uninstall",
                        uninstall_label,
                        p.danger,
                        enabled,
                    ))
                    .when(self.busy, |el| {
                        el.child(
                            div()
                                .text_size(px(10.0))
                                .text_color(p.text_muted)
                                .child("running helm..."),
                        )
                    }),
            )
            .child(
                div()
                    .text_size(px(9.5))
                    .text_color(p.text_faint)
                    .child("Install/Upgrade need a chart; Rollback needs a revision; Uninstall needs two clicks."),
            )
            .child(
                div()
                    .text_size(px(9.5))
                    .text_color(p.warning)
                    .child("These are emissions (paper 6.1): helm writes to the real cluster, and Cairn cannot roll them back. DEMO never runs helm."),
            )
            .when_some(self.error.clone(), |el, error| {
                el.child(
                    div()
                        .px(px(8.0))
                        .py(px(5.0))
                        .rounded(px(4.0))
                        .bg(p.danger.opacity(0.12))
                        .text_size(px(10.0))
                        .text_color(p.danger)
                        .child(error),
                )
            })
            .when_some(self.message.clone(), |el, message| {
                el.child(
                    div()
                        .px(px(8.0))
                        .py(px(5.0))
                        .rounded(px(4.0))
                        .bg(p.success.opacity(0.12))
                        .text_size(px(10.0))
                        .font_family(FONT_MONO)
                        .text_color(p.success)
                        .child(message),
                )
            })
            .into_any_element()
    }

    fn revisions_panel(&self, release: &Release, cx: &App) -> AnyElement {
        let p = palette(cx);
        let revisions: Vec<&Release> = self
            .history
            .iter()
            .filter(|item| item.name == release.name && item.namespace == release.namespace)
            .take(8)
            .collect();
        div()
            .flex()
            .flex_col()
            .gap(px(3.0))
            .mx(px(12.0))
            .mb(px(8.0))
            .p(px(10.0))
            .rounded(px(RADIUS))
            .bg(p.panel)
            .border_1()
            .border_color(p.border)
            .child(
                div()
                    .text_size(px(10.5))
                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                    .child(format!("Revisions - {}", revisions.len())),
            )
            .children(revisions.iter().map(|item| {
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .text_size(px(10.0))
                    .font_family(FONT_MONO)
                    .text_color(p.text_muted)
                    .child(
                        div()
                            .w(px(40.0))
                            .text_color(p.accent)
                            .child(format!("v{}", item.revision)),
                    )
                    .child(
                        div()
                            .w(px(110.0))
                            .text_color(palette_severity(item.severity()))
                            .child(item.status.clone()),
                    )
                    .child(div().flex_1().child(item.updated.clone()))
                    .into_any_element()
            }))
            .into_any_element()
    }
}

fn palette_severity(level: u8) -> gpui_kit::Rgba {
    match level {
        0 => gpui_kit::rgb(0x3fb950),
        1 => gpui_kit::rgb(0xd6a329),
        _ => gpui_kit::rgb(0xf85149),
    }
}

/// Build the exact `helm` argv. Kept pure so the flags are testable without a
/// Helm binary or a cluster; the CLI is the only thing that performs the write.
fn helm_command(
    op: HelmOp,
    release: &str,
    namespace: &str,
    context: &str,
    chart: &str,
    values: &str,
    revision: &str,
) -> Result<Vec<String>, String> {
    let release = release.trim();
    if release.is_empty() {
        return Err("A release name is required.".into());
    }
    let mut args: Vec<String> = Vec::new();
    match op {
        HelmOp::Install | HelmOp::Upgrade => {
            let chart = chart.trim();
            if chart.is_empty() {
                return Err("Install/Upgrade need a chart path or `repo/name`.".into());
            }
            args.push(
                match op {
                    HelmOp::Install => "install",
                    _ => "upgrade",
                }
                .into(),
            );
            args.push(release.into());
            args.push(chart.into());
        }
        HelmOp::Rollback => {
            let revision: i64 = revision
                .trim()
                .parse()
                .map_err(|_| "Rollback needs a numeric revision (see Revisions above).".to_string())?;
            if revision < 1 {
                return Err("Revision must be at least 1.".into());
            }
            args.push("rollback".into());
            args.push(release.into());
            args.push(revision.to_string());
        }
        HelmOp::Uninstall => {
            args.push("uninstall".into());
            args.push(release.into());
        }
    }
    args.extend([
        "-n".into(),
        namespace.trim().into(),
        "--kube-context".into(),
        context.trim().into(),
    ]);
    if matches!(op, HelmOp::Install | HelmOp::Upgrade) {
        let values = values.trim();
        if !values.is_empty() {
            args.push("--values".into());
            args.push(values.into());
        }
    }
    Ok(args)
}

/// Run the CLI and return its combined output. A missing binary is an honest
/// error - no fallback to editing Secrets by hand, no simulated success.
fn run_helm(args: &[String]) -> Result<String, String> {
    let mut command = Command::new("helm");
    command.args(args);
    // helm.exe is a console program; a GUI parent must suppress the console it
    // would otherwise allocate.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let output = command.output().map_err(|error| {
        format!("cannot run helm: {error} (is the Helm CLI installed and on PATH?)")
    })?;
    let mut text = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    if !stderr.trim().is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&stderr);
    }
    let text = text.trim().to_string();
    if !output.status.success() {
        let code = output
            .status
            .code()
            .map(|code| code.to_string())
            .unwrap_or_else(|| "no status".into());
        return Err(format!("helm exited with {code}: {text}"));
    }
    Ok(if text.is_empty() {
        "completed with no output".into()
    } else {
        text
    })
}

impl Render for HelmView {
    fn render(&mut self, window: &mut Window, cx: &mut gpui_kit::Context<Self>) -> AnyElement {
        let p = palette(cx);
        let Some(wb) = self.workbench.upgrade() else {
            return div().into_any_element();
        };
        let (cluster, namespace) = {
            let state = wb.read(cx);
            (state.cluster(), state.workspace.namespace.clone())
        };
        let Some(cluster) = cluster else {
            return div()
                .flex()
                .flex_col()
                .flex_1()
                .p(px(24.0))
                .child(empty(
                    IconName::CloudOff,
                    "No cluster connection",
                    "Helm releases live in the cluster's Secrets",
                ))
                .into_any_element();
        };

        let store = cluster.store();
        if store.version() != self.cache_version || namespace != self.cache_namespace {
            let secrets = store.list("Secret", None);
            self.rebuild(&secrets, namespace.clone());
            self.cache_version = store.version();
            self.cache_namespace = namespace.clone();
        }

        // Same rule as the resource tables: as many columns as the window can
        // hold, in priority order, never clipped mid-column. viewport_size()
        // is logical already; dividing by the display scale would undercount
        // the available width on high-DPI screens.
        let viewport = window.viewport_size();
        let viewport_width = f32::from(viewport.width);
        let workbench = wb.read(cx);
        let drawer = if workbench.has_drawer() {
            workbench.drawer_width_for(viewport_width)
        } else {
            0.0
        };
        let ai = workbench.ai_width_for(viewport_width);
        drop(workbench);
        let available = viewport_width
            - (cairn_ui::theme::RAIL_WIDTH + cairn_ui::theme::SIDEBAR_WIDTH)
            - drawer
            - ai
            - 8.0;
        let all_columns = vec![
            TableColumn::new("Release", 150.0),
            TableColumn::new("Status", 90.0),
            TableColumn::new("Chart", 120.0),
            TableColumn::new("Version", 70.0).numeric(),
            TableColumn::new("Namespace", 92.0),
            TableColumn::new("Revision", 64.0).numeric(),
            TableColumn::new("Updated", 100.0),
        ];
        let mut used = 0.0;
        let mut visible = 0usize;
        for (index, column) in all_columns.iter().enumerate() {
            let width = if column.flex { 150.0 } else { column.width };
            if index > 0 && used + width > available {
                break;
            }
            used += width;
            visible += 1;
        }
        let visible = visible.max(2).min(all_columns.len());
        let columns = Arc::new(all_columns.into_iter().take(visible).collect::<Vec<_>>());
        let rows = Arc::new(
            self.rows
                .iter()
                .map(|row| Row {
                    id: row.id.clone(),
                    cells: row.cells.iter().take(visible).cloned().collect(),
                })
                .collect::<Vec<_>>(),
        );
        let selected = self.selected.clone();
        let list = cx.entity().downgrade();
        let count = self.releases.len();
        let deployed = self.releases.iter().filter(|r| r.is_healthy()).count();
        let failed = self.releases.iter().filter(|r| r.status == "failed").count();
        let live = cluster.client().is_some();

        let detail = self.selected_release().cloned().map(|release| {
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .mx(px(12.0))
                .mb(px(8.0))
                .p(px(10.0))
                .rounded(px(RADIUS))
                .bg(p.panel)
                .border_1()
                .border_color(p.border)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(icon(IconName::Package, 13.0, p.purple))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .child(format!("{} - {}", release.name, release.namespace)),
                        )
                        .child(badge(
                            release.status.clone(),
                            p.severity(release.severity()),
                            None,
                        ))
                        .child(badge(
                            format!("revision {}", release.revision),
                            p.text_muted,
                            Some(p.elevated),
                        )),
                )
                .when(!release.description.is_empty(), |el| {
                    el.child(
                        div()
                            .text_size(px(10.5))
                            .text_color(p.text_muted)
                            .child(release.description.clone()),
                    )
                })
                .children(vec![
                    kv_mono(
                        "Chart",
                        format!("{} {}", release.chart, release.chart_version),
                    )
                    .into_any_element(),
                    kv_mono("App version", release.app_version.clone()).into_any_element(),
                    kv_mono("Last deployed", release.updated.clone()).into_any_element(),
                ])
                .into_any_element()
        });

        let revisions = self
            .selected_release()
            .cloned()
            .map(|release| self.revisions_panel(&release, cx));
        let ops = self.ops_panel(live, cx);

        div()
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
                            .text_size(px(13.5))
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child("Helm releases"),
                    )
                    .child(badge(count.to_string(), p.text_muted, Some(p.elevated)))
                    .child(badge(format!("{deployed} deployed"), p.success, None))
                    .when(failed > 0, |el| {
                        el.child(badge(format!("{failed} failed"), p.danger, None))
                    })
                    .child(div().flex_1())
                    .when_some(namespace.clone(), |el, ns| el.child(badge(ns, p.cyan, None))),
            )
            .when(count == 0, |el| {
                el.child(empty(
                    IconName::Package,
                    "No Helm releases in this view",
                    "Releases appear here as soon as Helm writes them to the cluster",
                ))
            })
            .when(count > 0, |el| {
                el.child(data_table(
                    cx,
                    "helm-table",
                    columns,
                    rows,
                    selected.map(SharedString::from),
                    None,
                    self.scroll.clone(),
                    move |index: usize, _window, cx| {
                        let _ = list.update(cx, |this, cx| {
                            this.selected = this
                                .releases
                                .get(index)
                                .map(|release| format!("{}:{}", release.namespace, release.name));
                            this.confirm_uninstall = false;
                            cx.notify();
                        });
                    },
                    |_index: usize, _window, _cx| {},
                    None,
                ))
            })
            .when_some(detail, |el, detail| el.child(detail))
            .when_some(revisions, |el, revisions| el.child(revisions))
            .child(ops)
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
                    .child("source: secrets of type helm.sh/release.v1")
                    .child(div().flex_1())
                    .child(format!("{count} releases")),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_and_upgrade_carry_chart_and_values() {
        let install = helm_command(
            HelmOp::Install,
            "ledger",
            "payments",
            "dev-ctx",
            "./charts/ledger",
            "values/prod.yaml",
            "",
        )
        .unwrap();
        assert_eq!(
            install,
            vec![
                "install",
                "ledger",
                "./charts/ledger",
                "-n",
                "payments",
                "--kube-context",
                "dev-ctx",
                "--values",
                "values/prod.yaml"
            ]
        );
        let upgrade = helm_command(
            HelmOp::Upgrade,
            "ledger",
            "payments",
            "dev-ctx",
            "bitnami/nginx",
            "",
            "",
        )
        .unwrap();
        assert_eq!(&upgrade[..3], &["upgrade", "ledger", "bitnami/nginx"]);
        assert!(!upgrade.contains(&"--values".to_string()));
    }

    #[test]
    fn rollback_requires_a_positive_revision() {
        let args = helm_command(
            HelmOp::Rollback,
            "ledger",
            "payments",
            "dev-ctx",
            "",
            "",
            "3",
        )
        .unwrap();
        assert_eq!(&args[..3], &["rollback", "ledger", "3"]);
        assert!(helm_command(
            HelmOp::Rollback,
            "ledger",
            "payments",
            "dev-ctx",
            "",
            "",
            "not-a-number",
        )
        .is_err());
        assert!(helm_command(
            HelmOp::Rollback,
            "ledger",
            "payments",
            "dev-ctx",
            "",
            "",
            "0",
        )
        .is_err());
    }

    #[test]
    fn uninstall_never_carries_a_chart_or_values() {
        let args = helm_command(
            HelmOp::Uninstall,
            "ledger",
            "payments",
            "dev-ctx",
            "./chart",
            "values.yaml",
            "2",
        )
        .unwrap();
        assert_eq!(
            args,
            vec![
                "uninstall",
                "ledger",
                "-n",
                "payments",
                "--kube-context",
                "dev-ctx"
            ]
        );
    }

    #[test]
    fn install_without_a_chart_is_rejected_before_running_helm() {
        assert!(helm_command(
            HelmOp::Install,
            "ledger",
            "payments",
            "dev-ctx",
            "",
            "",
            "",
        )
        .is_err());
    }
}
