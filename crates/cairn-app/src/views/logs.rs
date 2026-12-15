//! The log pane.
//!
//! A real stream in a real cluster is a follow-watch on
//! `/api/v1/namespaces/{ns}/pods/{pod}/log`. Against the simulator the stream is
//! synthesised, but the pane — filters, levels, follow mode, virtualised rows —
//! is the pane that a live stream would feed.
use cairn_ui::theme::px;

use std::time::{Duration, Instant};

use cairn_core::Context as CoreContext;
use cairn_ui::theme::{FONT_MONO, palette};
use cairn_ui::widget::code::{LogLevel, LogLine, log_view};
use cairn_ui::widget::{badge, dot, icon, icon_button};
use gpui_kit::{
    AnyElement, App, Entity, MouseButton, Render, ScrollStrategy, UniformListScrollHandle,
    WeakEntity, Window, div, prelude::*, };
use gpui_kit::assets::IconName;

use crate::app::Cairn;
use crate::views::PaneSeed;

pub struct LogsView {
    workbench: WeakEntity<Cairn>,
    #[allow(dead_code)]
    core: CoreContext,
    namespace: String,
    pod: String,
    container: Option<String>,
    containers: Vec<String>,
    following: bool,
    previous: bool,
    live: bool,
    loading: bool,
    error: Option<String>,
    fetch_seq: u64,
    /// The first `pods/log` request happens on the first frame. Starting it in
    /// `new` would read the workbench while it is still leased by `open`.
    pending_first_fetch: bool,
    started: Instant,
    shown: usize,
    /// Scroll to the newest line after the next batch. Set by fetches and by
    /// demo growth; cleared once the list has been asked to scroll.
    auto_scroll: bool,
    lines: Vec<LogLine>,
    filter: Entity<cairn_ui::widget::TextBox>,
    scroll: UniformListScrollHandle,
    _poll: Option<gpui_kit::Task<()>>,
}

const MAX_LINES: usize = 600;

impl LogsView {
    pub fn new(
        workbench: WeakEntity<Cairn>,
        core: CoreContext,
        namespace: String,
        pod: String,
        container: Option<String>,
        seed: PaneSeed,
        cx: &mut gpui_kit::Context<Self>,
    ) -> LogsView {
        let filter = cx.new(|cx| cairn_ui::widget::TextBox::new("Filter lines", cx));
        let weak = cx.entity().downgrade();
        filter.update(cx, |text_box, _| {
            text_box.set_on_change(Box::new(move |_, _, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.auto_scroll = true;
                    cx.notify();
                });
            }));
        });
        // Both values come from the coeffects injected by `open`. Reading the
        // workbench entity here would be a double-lease panic.
        let containers = seed.pod_containers(&namespace, &pod);
        let container = container.or_else(|| containers.first().cloned());
        let live = seed.is_live();
        let mut view = LogsView {
            workbench,
            core,
            namespace,
            pod,
            container,
            containers,
            following: true,
            previous: false,
            live,
            loading: false,
            error: None,
            fetch_seq: 0,
            pending_first_fetch: live,
            started: Instant::now(),
            shown: 40,
            auto_scroll: true,
            lines: Vec::new(),
            filter,
            scroll: UniformListScrollHandle::new(),
            _poll: None,
        };
        let weak = cx.entity().downgrade();
        let poll = cx.spawn(async move |_, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(1))
                    .await;
                let alive = weak
                    .update(cx, |this, cx| {
                        if this.live && this.following {
                            this.fetch(cx, false);
                        }
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        });
        view._poll = Some(poll);
        view
    }

    fn fetch(&mut self, cx: &mut gpui_kit::Context<Self>, force: bool) {
        if !self.live || (!self.following && !force) || self.loading {
            return;
        }
        let Some(cluster) = self
            .workbench
            .upgrade()
            .and_then(|workbench| workbench.read(cx).cluster())
        else {
            self.error = Some("No live cluster is attached.".into());
            return;
        };
        let Some(client) = cluster.client() else {
            self.error = Some("This cluster has no HTTP client.".into());
            return;
        };
        let namespace = self.namespace.clone();
        let pod = self.pod.clone();
        let container = self.container.clone();
        let previous = self.previous;
        let seq = self.fetch_seq + 1;
        self.fetch_seq = seq;
        self.loading = true;
        self.error = None;
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    client.pod_logs(&namespace, &pod, container.as_deref(), previous, 500)
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if this.fetch_seq != seq {
                    return;
                }
                this.loading = false;
                match result {
                    Ok(text) => {
                        this.lines = parse_live_lines(&text);
                        this.auto_scroll = true;
                        this.error = None;
                    }
                    Err(error) => {
                        this.error = Some(format!("pods/log request failed: {error}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn select_container(&mut self, name: String, cx: &mut gpui_kit::Context<Self>) {
        if self.container.as_deref() == Some(name.as_str()) {
            return;
        }
        self.container = Some(name);
        self.lines.clear();
        self.error = None;
        self.fetch_seq = self.fetch_seq.wrapping_add(1);
        self.loading = false;
        self.fetch(cx, true);
        cx.notify();
    }

    fn toggle_previous(&mut self, cx: &mut gpui_kit::Context<Self>) {
        self.previous = !self.previous;
        self.lines.clear();
        self.error = None;
        self.fetch_seq = self.fetch_seq.wrapping_add(1);
        self.loading = false;
        self.fetch(cx, true);
        cx.notify();
    }

    fn refresh_lines(&mut self, cx: &App) {
        if self.live {
            return;
        }
        let elapsed = self.started.elapsed().as_millis() as usize;
        let target = if self.following {
            (40 + elapsed / 320).min(MAX_LINES)
        } else {
            self.shown
        };
        if target != self.shown || self.lines.is_empty() {
            self.shown = target;
            self.lines = synth_logs(&self.pod, target);
            self.auto_scroll = self.following;
        }
        let _ = cx;
    }
}

impl Render for LogsView {
    fn render(&mut self, _window: &mut Window, cx: &mut gpui_kit::Context<Self>) -> AnyElement {
        // The first fetch is a request to the API server, and it resolves the
        // cluster through the workbench. It must wait until this pane is a real
        // entity in a frame, not run inside `Cairn::open`'s constructor.
        if self.pending_first_fetch {
            self.pending_first_fetch = false;
            self.fetch(cx, true);
        }
        let p = palette(cx);
        self.refresh_lines(cx);
        let raw_query = self.filter.read(cx).text().to_string();
        let query = raw_query.to_lowercase();
        let visible: Vec<LogLine> = if query.is_empty() {
            self.lines.clone()
        } else {
            self.lines
                .iter()
                .filter(|line| line.text.to_lowercase().contains(&query))
                .cloned()
                .collect()
        };
        let errors = visible
            .iter()
            .filter(|line| line.level == LogLevel::Error)
            .count();
        let warnings = visible
            .iter()
            .filter(|line| line.level == LogLevel::Warn)
            .count();
        let header = self.header(&p, visible.len(), errors, warnings, cx);
        let status = self.status_bar(&p, cx);
        // Opening the pane lands on the newest line, and follow mode keeps
        // landing there. The flag is one-shot, so scrolling up is not undone
        // on the next repaint.
        if self.auto_scroll && self.following && !visible.is_empty() {
            self.scroll
                .scroll_to_item(visible.len() - 1, ScrollStrategy::Bottom);
            self.auto_scroll = false;
        }
        let body = if visible.is_empty() {
            self.empty_body(&p)
        } else {
            log_view(cx, "logs-body", &visible, self.scroll.clone(), &raw_query)
                .into_any_element()
        };
        let mut root = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(header)
            .child(status);
        if let Some(error) = self.error.clone() {
            root = root.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .px(px(12.0))
                    .py(px(4.0))
                    .bg(p.danger.opacity(0.12))
                    .border_b_1()
                    .border_color(p.danger.opacity(0.3))
                    .child(icon(IconName::TriangleAlert, 11.0, p.danger))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(9.5))
                            .text_color(p.danger)
                            .child(error),
                    ),
            );
        }
        root.child(body).into_any_element()
    }
}

impl LogsView {
    fn header(
        &self,
        p: &cairn_ui::theme::Palette,
        lines: usize,
        errors: usize,
        warnings: usize,
        cx: &mut gpui_kit::Context<Self>,
    ) -> AnyElement {
        let following = self.following;
        let container = self
            .container
            .clone()
            .unwrap_or_else(|| "all containers".to_string());
        div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .h(px(42.0))
            .px(px(12.0))
            .flex_shrink_0()
            .border_b_1()
            .border_color(p.border_soft)
            .child(icon(IconName::ScrollText, 14.0, p.cyan))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(0.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .child(self.pod.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(9.5))
                            .font_family(FONT_MONO)
                            .text_color(p.text_faint)
                            .child(format!("{} / {}", self.namespace, container)),
                    ),
            )
            .child(badge(
                if self.live { "LIVE" } else { "DEMO" },
                if self.live { p.success } else { p.cyan },
                None,
            ))
            .child(badge(format!("{lines} lines"), p.text_muted, Some(p.elevated)))
            .when(errors > 0, |el| el.child(badge(format!("{errors} errors"), p.danger, None)))
            .when(warnings > 0, |el| {
                el.child(badge(format!("{warnings} warnings"), p.warning, None))
            })
            .child(div().flex_1())
            .child(div().w(px(220.0)).child(self.filter.clone()))
            .child(icon_button(
                "toggle-follow",
                if following {
                    IconName::Pause
                } else {
                    IconName::Play
                },
                if following { "Pause" } else { "Follow" },
                if following { p.success } else { p.text_muted },
                cx.listener(|this, _, _, cx| {
                    this.following = !this.following;
                    if this.following {
                        this.started = Instant::now();
                        this.fetch(cx, true);
                    }
                    cx.notify();
                }),
            ))
            .into_any_element()
    }

    fn status_bar(
        &self,
        p: &cairn_ui::theme::Palette,
        cx: &mut gpui_kit::Context<Self>,
    ) -> AnyElement {
        let mut chips: Vec<AnyElement> = Vec::new();
        for name in &self.containers {
            let selected = self.container.as_deref() == Some(name.as_str());
            let target = name.clone();
            chips.push(
                div()
                    .id(gpui_kit::SharedString::from(format!("log-container-{name}")))
                    .flex()
                    .items_center()
                    .h(px(18.0))
                    .px(px(6.0))
                    .rounded(px(4.0))
                    .when(selected, |el| el.bg(p.accent_soft))
                    .when(!selected, |el| el.hover(|s| s.bg(p.hover)))
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.select_container(target.clone(), cx)
                        }),
                    )
                    .child(
                        div()
                            .font_family(FONT_MONO)
                            .text_size(px(9.0))
                            .text_color(if selected { p.accent } else { p.text_muted })
                            .child(name.clone()),
                    )
                    .into_any_element(),
            );
        }
        let previous = self.previous;
        let live = self.live;
        let following = self.following;
        div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .h(px(24.0))
            .px(px(12.0))
            .border_b_1()
            .border_color(p.border_soft)
            .child(dot(if following { p.success } else { p.text_faint }, 5.0))
            .child(
                div()
                    .text_size(px(9.5))
                    .text_color(p.text_faint)
                    .child(if following {
                        if live {
                            "following · pods/log · 1s tail"
                        } else {
                            "following · demo stream"
                        }
                    } else {
                        "paused"
                    }),
            )
            .when(!chips.is_empty(), |el| {
                el.child(
                    div()
                        .ml(px(4.0))
                        .text_size(px(9.0))
                        .text_color(p.text_faint)
                        .child("container"),
                )
                .children(chips)
            })
            .when(live, |el| {
                el.child(div().flex_1()).child(
                    div()
                        .id("log-previous")
                        .flex()
                        .items_center()
                        .h(px(18.0))
                        .px(px(6.0))
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(if previous { p.warning } else { p.border })
                        .bg(if previous {
                            p.warning.opacity(0.12)
                        } else {
                            p.elevated
                        })
                        .cursor_pointer()
                        .hover(|s| s.bg(p.hover))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| this.toggle_previous(cx)),
                        )
                        .child(
                            div()
                                .text_size(px(9.0))
                                .text_color(if previous { p.warning } else { p.text_muted })
                                .child("Previous"),
                        ),
                )
            })
            .into_any_element()
    }

    fn empty_body(&self, p: &cairn_ui::theme::Palette) -> AnyElement {
        div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .px(px(12.0))
            .py(px(10.0))
            .text_size(px(10.0))
            .text_color(p.text_faint)
            .child(if self.loading {
                "Loading logs from the API server…"
            } else if self.live {
                "No log lines returned. The container may be idle, or the API may have denied pods/log."
            } else {
                "No log lines."
            })
            .into_any_element()
    }
}

fn parse_live_lines(text: &str) -> Vec<LogLine> {
    text.lines()
        .filter(|line| !line.is_empty())
        .take(MAX_LINES)
        .map(|line| {
            let text = line.trim_end_matches('\r').to_string();
            let level = LogLevel::parse(&text);
            LogLine { text, level }
        })
        .collect()
}

/// Deterministic, plausible container logs for a pod.
pub fn synth_logs(pod: &str, count: usize) -> Vec<LogLine> {
    let seed = pod.bytes().fold(7u64, |acc, b| acc.wrapping_mul(31).wrapping_add(b as u64));
    let mut lines = Vec::with_capacity(count);
    let start = 1_799_000_000u64 + seed % 100_000;
    for index in 0..count {
        let r = mix(seed ^ (index as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let level = match r % 100 {
            0..=3 => LogLevel::Error,
            4..=10 => LogLevel::Warn,
            11..=24 => LogLevel::Debug,
            _ => LogLevel::Info,
        };
        let secs = start + index as u64 / 3;
        let stamp = format_hms(secs);
        let body = match level {
            LogLevel::Error => pick(
                r,
                &[
                    "upstream request failed: connection reset by peer",
                    "failed to commit transaction: deadlock detected",
                    "panic: runtime error: invalid memory address or nil pointer dereference",
                    "context deadline exceeded after 5s",
                ],
            ),
            LogLevel::Warn => pick(
                r,
                &[
                    "retrying request in 250ms (attempt 2/5)",
                    "cache miss ratio above threshold (0.42)",
                    "slow query took 1.284s",
                    "client disconnected before response was written",
                ],
            ),
            LogLevel::Debug => pick(
                r,
                &[
                    "pool stats: idle=8 active=3 waiting=0",
                    "resolved peer 10.244.3.19:9090",
                    "otel span exported",
                ],
            ),
            LogLevel::Info => pick(
                r,
                &[
                    "GET /healthz 200 1.2ms",
                    "POST /v1/payments 201 42.8ms",
                    "GET /v1/catalog?page=2 200 18.4ms",
                    "flushed 128 spans to collector",
                    "reconcile loop finished in 12ms",
                    "serving on 0.0.0.0:8080",
                    "worker heartbeat ok",
                ],
            ),
        };
        let line = format!(
            "{stamp} {} {}",
            match level {
                LogLevel::Error => "ERROR",
                LogLevel::Warn => " WARN",
                LogLevel::Debug => "DEBUG",
                LogLevel::Info => " INFO",
            },
            body
        );
        lines.push(LogLine { text: line, level });
    }
    lines
}

fn mix(mut x: u64) -> u64 {
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    x ^ (x >> 33)
}

fn pick(r: u64, options: &'static [&'static str]) -> &'static str {
    options[(r as usize / 7) % options.len()]
}

fn format_hms(secs: u64) -> String {
    let s = secs % 86_400;
    format!("{:02}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
}


#[cfg(test)]
mod tests {
    use super::parse_live_lines;
    use cairn_ui::widget::code::LogLevel;

    #[test]
    fn api_log_lines_keep_timestamps_and_infer_levels() {
        let lines = parse_live_lines(
            "2026-11-30T10:00:00Z INFO ready\r\n2026-11-30T10:00:01Z ERROR boom\n\n",
        );
        assert_eq!(lines.len(), 2);
        assert!(lines[0].text.starts_with("2026-11-30T10:00:00Z"));
        assert!(matches!(lines[0].level, LogLevel::Info));
        assert!(matches!(lines[1].level, LogLevel::Error));
    }
}
