//! Local port forwards.
//!
//! A forward is a real `kubectl port-forward` child process against the live
//! cluster. In keeping with §3.1/§3.3 of the paper, each one is an ordinary
//! *component fiber*: `ctx.inject(["cluster"])` declares the dependency, and
//! `ctx.effect` registers the one inverse that actually stops the process —
//! `on_dispose` kills the child and joins its reader threads. Retiring the fiber
//! (Stop, closing the pane, or deactivating the cluster) runs that inverse in
//! LIFO order and leaves nothing behind.
//!
//! DEMO has no pod to forward to, so the pane refuses to start one instead of
//! inventing a simulation (§6.1). A forward that already reached the cluster
//! is an emission: stopping it cannot undo the bytes that were proxied.
use cairn_ui::theme::px;

use std::io::BufRead;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use cairn_core::component::ApplyResult;
use cairn_core::{Component, ConfigValue, Context as CoreContext, Fiber, State};
use cairn_kube::CLUSTER;
use cairn_ui::theme::{FONT_MONO, RADIUS, palette};
use cairn_ui::widget::{TextBox, icon};
use gpui_kit::{
    AnyElement, App, Entity, MouseButton, Render, SharedString, WeakEntity, Window, div,
    prelude::*, };
use gpui_kit::assets::IconName;

use crate::app::Cairn;
use crate::views::PaneSeed;

#[derive(Debug, Default)]
struct ForwardStatus {
    lines: Vec<String>,
    /// A kubectl child process is currently running.
    alive: bool,
    /// kubectl printed `Forwarding from`, so the local listener is accepting.
    ready: bool,
}

/// The configuration bound into one port-forward component. `Debug` is part of
/// `ConfigValue`'s fingerprint contract; nothing here is a credential.
#[derive(Clone, Debug)]
struct ForwardConfig {
    context: String,
    kubeconfig: Option<String>,
    namespace: String,
    target: String,
    local_port: u16,
    remote_port: u16,
    status: Arc<Mutex<ForwardStatus>>,
}

/// One running forward, kept by the pane. The `Fiber` handle is what makes
/// "stop" a real unload rather than a scattered cleanup call.
struct Forward {
    id: u64,
    namespace: String,
    target: String,
    local_port: u16,
    remote_port: u16,
    status: Arc<Mutex<ForwardStatus>>,
    fiber: Fiber,
}

pub struct PortForwardView {
    workbench: WeakEntity<Cairn>,
    core: CoreContext,
    namespace: Entity<TextBox>,
    target: Entity<TextBox>,
    local: Entity<TextBox>,
    remote: Entity<TextBox>,
    forwards: Vec<Forward>,
    next_id: u64,
    error: Option<String>,
    _ticker: Option<gpui_kit::Task<()>>,
}

impl PortForwardView {
    pub fn new(
        workbench: WeakEntity<Cairn>,
        core: CoreContext,
        seed: PaneSeed,
        cx: &mut gpui_kit::Context<Self>,
    ) -> PortForwardView {
        // Injected by `open`: reading the workbench here would double-lease the
        // entity that is currently constructing this pane.
        let namespace_value = seed.namespace.clone().unwrap_or_else(|| "default".into());
        let namespace = cx.new(|cx| {
            let mut box_state = TextBox::new("namespace", cx);
            box_state.set_text(namespace_value, cx);
            box_state
        });
        let target = cx.new(|cx| {
            let mut box_state = TextBox::new("pod name (service/ also works)", cx);
            if let Some(value) = seed.target.clone() {
                box_state.set_text(value, cx);
            }
            box_state
        });
        let local_value = seed.forward_local.unwrap_or(8080).to_string();
        let remote_value = seed.forward_remote.unwrap_or(80).to_string();
        let local = cx.new(|cx| {
            let mut box_state = TextBox::new("local port", cx);
            box_state.set_text(local_value, cx);
            box_state
        });
        let remote = cx.new(|cx| {
            let mut box_state = TextBox::new("remote port", cx);
            box_state.set_text(remote_value, cx);
            box_state
        });

        let mut view = PortForwardView {
            workbench,
            core,
            namespace,
            target,
            local,
            remote,
            forwards: Vec::new(),
            next_id: 1,
            error: None,
            _ticker: None,
        };
        let weak = cx.entity().downgrade();
        let poll = cx.spawn(async move |_, cx| loop {
            cx.background_executor()
                .timer(Duration::from_secs(1))
                .await;
            let alive = weak
                .update(cx, |this, cx| {
                    // Status lines are written by the component's reader
                    // threads; one refresh per second is enough to show them.
                    if !this.forwards.is_empty() {
                        cx.notify();
                    }
                })
                .is_ok();
            if !alive {
                break;
            }
        });
        view._ticker = Some(poll);
        if seed.forward_auto_start {
            let weak = cx.entity().downgrade();
            cx.spawn(async move |_, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(80))
                    .await;
                let _ = weak.update(cx, |this, cx| this.start(cx));
            })
            .detach();
        }
        view
    }

    fn cluster(&self, cx: &App) -> Option<cairn_kube::ClusterHandle> {
        self.workbench.upgrade()?.read(cx).cluster()
    }

    fn start(&mut self, cx: &mut gpui_kit::Context<Self>) {
        let Some(cluster) = self.cluster(cx) else {
            self.error = Some("No cluster connection is active.".into());
            cx.notify();
            return;
        };
        if cluster.client().is_none() {
            self.error = Some(
                "Port forwarding needs a LIVE cluster with kubectl on PATH. The DEMO cluster has no real pod to forward to."
                    .into(),
            );
            cx.notify();
            return;
        }
        let namespace = self.namespace.read(cx).text().trim().to_string();
        let target = self.target.read(cx).text().trim().to_string();
        let local_text = self.local.read(cx).text().trim().to_string();
        let remote_text = self.remote.read(cx).text().trim().to_string();
        if namespace.is_empty() || target.is_empty() {
            self.error = Some("Fill in the namespace and the target name.".into());
            cx.notify();
            return;
        }
        let (local_port, remote_port) = match (local_text.parse::<u16>(), remote_text.parse::<u16>()) {
            (Ok(local), Ok(remote)) if local > 0 && remote > 0 => (local, remote),
            _ => {
                self.error = Some("Ports must be numbers between 1 and 65535.".into());
                cx.notify();
                return;
            }
        };
        let valid_target = if target.starts_with('-') {
            false
        } else if let Some((kind, name)) = target.split_once('/') {
            !name.is_empty()
                && matches!(
                    kind,
                    "pod"
                        | "po"
                        | "pods"
                        | "service"
                        | "svc"
                        | "services"
                        | "deployment"
                        | "deploy"
                        | "deployments"
                        | "replicaset"
                        | "rs"
                        | "replicasets"
                )
        } else {
            !target.is_empty()
        };
        if !valid_target {
            self.error = Some(
                "Target must be a pod name or TYPE/NAME (pod, service, deployment or replicaset)."
                    .into(),
            );
            cx.notify();
            return;
        }
        if self.forwards.iter().any(|f| f.local_port == local_port) {
            self.error = Some(format!("Local port {local_port} is already forwarded."));
            cx.notify();
            return;
        }
        if std::net::TcpListener::bind(("127.0.0.1", local_port)).is_err() {
            self.error = Some(format!(
                "Local port {local_port} on 127.0.0.1 is already in use by another process."
            ));
            cx.notify();
            return;
        }

        let status = Arc::new(Mutex::new(ForwardStatus {
            lines: vec![format!("starting kubectl port-forward in {namespace}")],
            alive: false,
            ready: false,
        }));
        let config = ForwardConfig {
            context: cluster.info().name.clone(),
            kubeconfig: cluster.info().kubeconfig.clone(),
            namespace: namespace.clone(),
            target: target.clone(),
            local_port,
            remote_port,
            status: status.clone(),
        };
        // Loading a component is the only way this process comes into existence.
        // Its own `on_dispose` is the only thing that stops it.
        let fiber = self.core.use_component(port_forward_component(), ConfigValue::new(config));
        let id = self.next_id;
        self.next_id += 1;
        match fiber.state() {
            State::Failed(error) => {
                self.error = Some(error);
                fiber.retire();
            }
            _ => {
                self.error = None;
                self.forwards.push(Forward {
                    id,
                    namespace,
                    target,
                    local_port,
                    remote_port,
                    status,
                    fiber,
                });
            }
        }
        cx.notify();
    }

    fn stop(&mut self, id: u64, cx: &mut gpui_kit::Context<Self>) {
        if let Some(index) = self.forwards.iter().position(|f| f.id == id) {
            let forward = self.forwards.remove(index);
            // Retire → fiber.unload → ctx.drain → on_dispose → kill + join.
            forward.fiber.retire();
        }
        cx.notify();
    }
}

impl Drop for PortForwardView {
    fn drop(&mut self) {
        // Closing the pane is an unload too. The inverses themselves live in
        // `ctx.effect`; here we only retire the fibers so the runtime runs them.
        for forward in self.forwards.drain(..) {
            forward.fiber.retire();
        }
    }
}

/// The component that owns one forwarded port: a supervisor thread that runs
/// `kubectl port-forward` and restarts it with bounded exponential backoff when
/// the tunnel drops. Its key is namespaced and versioned (§5.3).
fn port_forward_component() -> Component {
    Component::builder("cairn.net/port-forward@1")
        .inject([CLUSTER])
        .apply(|ctx: &CoreContext, config: &ConfigValue| -> ApplyResult {
            let Some(spec) = config.with::<ForwardConfig, _>(Clone::clone) else {
                return Err("port-forward: invalid component configuration".into());
            };
            let cluster = ctx
                .resolve::<cairn_kube::ClusterHandle>(CLUSTER)
                .map_err(|error| error.to_string())?;
            if cluster.client().is_none() {
                return Err("port-forward: no live cluster client".into());
            }

            let stop = Arc::new(AtomicBool::new(false));
            let child_slot: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
            let supervisor = {
                let spec = spec.clone();
                let stop = stop.clone();
                let child_slot = child_slot.clone();
                std::thread::spawn(move || supervise_forward(spec, stop, child_slot))
            };
            // The inverse is held by the runtime: LIFO, idempotent, and executed
            // even if the fiber is retired because the cluster went away. It
            // stops the supervisor (including any backoff sleep) and kills the
            // current child; the supervisor joins the pipe readers itself.
            let cleanup_status = spec.status.clone();
            let _ = ctx.effect(move |scope| {
                scope.on_dispose(move || {
                    stop.store(true, Ordering::SeqCst);
                    if let Some(mut child) = child_slot
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .take()
                    {
                        let _ = child.kill();
                        let _ = child.wait();
                    }
                    let _ = supervisor.join();
                    let mut status = cleanup_status
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    status.alive = false;
                    status.ready = false;
                    status.lines.push("stopped (fiber retired)".into());
                });
            });
            Ok(())
        })
        .build()
}

fn forward_command(spec: &ForwardConfig) -> Command {
    let mut command = Command::new("kubectl");
    if let Some(kubeconfig) = &spec.kubeconfig {
        command.args(["--kubeconfig", kubeconfig]);
    }
    command.args([
        "--context",
        &spec.context,
        "-n",
        &spec.namespace,
        "port-forward",
        &spec.target,
        &format!("{}:{}", spec.local_port, spec.remote_port),
        "--address",
        "127.0.0.1",
        "--pod-running-timeout=30s",
    ]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: a GUI app should not flash a console.
        command.creation_flags(0x0800_0000);
    }
    command
}

/// Run and supervise the tunnel until the fiber is retired. The supervisor owns
/// the child lifecycle while it is running; the fiber inverse can take the
/// child out of `child_slot` and kill it at any time, which also breaks the
/// wait loop below.
fn supervise_forward(
    spec: ForwardConfig,
    stop: Arc<AtomicBool>,
    child_slot: Arc<Mutex<Option<Child>>>,
) {
    let mut failures: u32 = 0;
    loop {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let mut child = match forward_command(&spec)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(child) => child,
            Err(error) => {
                failures += 1;
                {
                    let mut status = spec
                        .status
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    status.alive = false;
                    status.ready = false;
                    status.lines.push(format!(
                        "cannot run kubectl: {error} (is it installed and on PATH?)"
                    ));
                    if failures >= 5 {
                        status
                            .lines
                            .push("giving up after 5 attempts".into());
                    }
                }
                if failures >= 5 {
                    break;
                }
                if !sleep_unless_stopped(retry_delay(failures), &stop) {
                    break;
                }
                continue;
            }
        };
        if stop.load(Ordering::SeqCst) {
            let _ = child.kill();
            let _ = child.wait();
            break;
        }
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let ready = Arc::new(AtomicBool::new(false));
        let eof = Arc::new(AtomicUsize::new(0));
        {
            let mut status = spec
                .status
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            status.alive = true;
            status.ready = false;
            status.lines.push(format!(
                "started: {}/{} 127.0.0.1:{} -> {}",
                spec.namespace, spec.target, spec.local_port, spec.remote_port
            ));
        }
        *child_slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(child);
        let mut threads = Vec::new();
        if let Some(thread) = reader_thread(
            stdout,
            spec.status.clone(),
            eof.clone(),
            ready.clone(),
        ) {
            threads.push(thread);
        }
        if let Some(thread) = reader_thread(
            stderr,
            spec.status.clone(),
            eof.clone(),
            ready.clone(),
        ) {
            threads.push(thread);
        }

        // Poll for exit rather than blocking on `wait`: the inverse may take
        // and kill the child concurrently, and must not deadlock on the lock.
        loop {
            if stop.load(Ordering::SeqCst) {
                break;
            }
            let exited = {
                let mut guard = child_slot
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                match guard.as_mut() {
                    Some(child) => match child.try_wait() {
                        Ok(Some(_)) => {
                            guard.take();
                            true
                        }
                        Ok(None) => false,
                        Err(_) => {
                            guard.take();
                            true
                        }
                    },
                    None => true,
                }
            };
            if exited {
                break;
            }
            std::thread::sleep(Duration::from_millis(150));
        }
        if let Some(mut child) = child_slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
        for thread in threads {
            let _ = thread.join();
        }
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let was_ready = ready.load(Ordering::SeqCst);
        if was_ready {
            failures = 0;
        } else {
            failures += 1;
        }
        if failures >= 5 {
            let mut status = spec
                .status
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            status.alive = false;
            status.ready = false;
            status
                .lines
                .push("kubectl exited; giving up after 5 attempts".into());
            break;
        }
        let delay = retry_delay(failures);
        {
            let mut status = spec
                .status
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            status.alive = false;
            status.ready = false;
            status.lines.push(format!(
                "kubectl exited; reconnecting in {}s",
                delay.as_secs()
            ));
        }
        if !sleep_unless_stopped(delay, &stop) {
            break;
        }
    }
    let mut status = spec
        .status
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    status.alive = false;
    status.ready = false;
}

fn retry_delay(failures: u32) -> Duration {
    Duration::from_secs(1u64 << failures.min(4).max(1))
}

fn sleep_unless_stopped(duration: Duration, stop: &Arc<AtomicBool>) -> bool {
    let deadline = std::time::Instant::now() + duration;
    while std::time::Instant::now() < deadline {
        if stop.load(Ordering::SeqCst) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    !stop.load(Ordering::SeqCst)
}

/// One pipe per thread: both streams must be drained or a chatty kubectl can
/// block on a full pipe. Both threads are joined by the supervisor, and the
/// effect's inverse joins the supervisor.
fn reader_thread<R: std::io::Read + Send + 'static>(
    stream: Option<R>,
    status: Arc<Mutex<ForwardStatus>>,
    eof: Arc<AtomicUsize>,
    ready: Arc<AtomicBool>,
) -> Option<JoinHandle<()>> {
    let stream = stream?;
    Some(std::thread::spawn(move || {
        for line in std::io::BufReader::new(stream).lines().map_while(Result::ok) {
            let is_forwarding = line.contains("Forwarding from");
            let mut status = status
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if is_forwarding {
                ready.store(true, Ordering::SeqCst);
                status.ready = true;
            }
            status.lines.push(line);
            if status.lines.len() > 40 {
                status.lines.drain(0..20);
            }
        }
        if eof.fetch_add(1, Ordering::SeqCst) == 1 {
            let mut status = status
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            status.alive = false;
            status.ready = false;
            status.lines.push("kubectl exited".into());
        }
    }))
}

fn read_status(status: &Arc<Mutex<ForwardStatus>>) -> (bool, bool, Vec<String>) {
    let status = status
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    (
        status.alive,
        status.ready,
        status.lines.iter().rev().take(3).cloned().collect(),
    )
}

impl Render for PortForwardView {
    fn render(&mut self, _window: &mut Window, cx: &mut gpui_kit::Context<Self>) -> AnyElement {
        let p = palette(cx);
        let live = self.cluster(cx).and_then(|c| c.client()).is_some();
        let badge_color = if live { p.success } else { p.warning };
        let namespace = self.namespace.clone();
        let target = self.target.clone();
        let local = self.local.clone();
        let remote = self.remote.clone();

        let input = |label: &'static str, field: Entity<TextBox>, width: f32| {
            div()
                .flex()
                .flex_col()
                .gap(px(3.0))
                .w(px(width))
                .child(
                    div()
                        .text_size(px(9.5))
                        .text_color(p.text_faint)
                        .child(label),
                )
                .child(field)
        };

        let rows: Vec<AnyElement> = self
            .forwards
            .iter()
            .map(|forward| {
                let (alive, ready, lines) = read_status(&forward.status);
                let state = match forward.fiber.state() {
                    State::Inactive | State::Unloading => "retired",
                    State::Failed(_) => "failed",
                    State::Pending | State::Loading => "starting",
                    State::Active if ready => "forwarding",
                    State::Active if alive => "connecting",
                    State::Active => "retrying",
                };
                let id = forward.id;
                let color = if ready {
                    p.success
                } else if alive {
                    p.warning
                } else {
                    p.text_muted
                };
                let mut row = div()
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
                            .child(icon(IconName::PlugZap, 12.0, color))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_family(FONT_MONO)
                                    .text_color(p.text)
                                    .child(format!(
                                        "127.0.0.1:{} → {}/{}:{}",
                                        forward.local_port,
                                        forward.namespace,
                                        forward.target,
                                        forward.remote_port
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(9.5))
                                    .text_color(color)
                                    .child(format!("{state} · fiber #{}", forward.id)),
                            )
                            .child(div().flex_1())
                            .child(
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
                                        cx.listener(move |this, _, _, cx| {
                                            this.stop(id, cx);
                                        }),
                                    )
                                    .child("Stop"),
                            ),
                    );
                for line in lines.iter().rev() {
                    row = row.child(
                        div()
                            .text_size(px(9.5))
                            .font_family(FONT_MONO)
                            .text_color(p.text_faint)
                            .child(line.clone()),
                    );
                }
                row.into_any_element()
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
                    .gap(px(8.0))
                    .m(px(12.0))
                    .p(px(10.0))
                    .rounded(px(RADIUS))
                    .border_1()
                    .border_color(p.border)
                    .bg(p.panel)
                    .child(
                        div()
                            .flex()
                            .items_end()
                            .flex_wrap()
                            .gap(px(8.0))
                            .child(input("Namespace", namespace, 130.0))
                            .child(input("Target", target, 230.0))
                            .child(input("Local", local, 90.0))
                            .child(input("Remote", remote, 90.0))
                            .child(
                                div()
                                    .id("pf-start")
                                    .flex()
                                    .items_center()
                                    .h(px(28.0))
                                    .px(px(12.0))
                                    .rounded(px(5.0))
                                    .bg(if live { p.accent } else { p.elevated })
                                    .cursor_pointer()
                                    .hover(|s| s.opacity(0.85))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| this.start(cx)),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(if live { p.bg } else { p.text_faint })
                                            .child("Start forward"),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(9.5))
                            .text_color(p.text_faint)
                            .child(
                                "Runs `kubectl --context <active> -n <ns> port-forward <target> <local>:<remote>` on 127.0.0.1. A dropped tunnel reconnects with backoff; five failed attempts stop it. Use a pod name or pod/, service/, deployment/, replicaset/.",
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(9.5))
                            .text_color(p.warning)
                            .child(
                                "Stopping a forward ends the local proxy; bytes already proxied to the cluster are an emission and cannot be rolled back.",
                            ),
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
            .when(self.forwards.is_empty(), |el| {
                el.child(
                    div()
                        .px(px(12.0))
                        .py(px(6.0))
                        .text_size(px(10.5))
                        .text_color(p.text_faint)
                        .child(if live {
                            "No active forwards. Each one is a component fiber; stopping or closing this pane retires it."
                        } else {
                            "DEMO has no real pods: connect to a LIVE cluster to forward ports."
                        }),
                )
            })
            .children(rows)
            .into_any_element()
    }
}
