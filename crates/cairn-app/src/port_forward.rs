//! Local port forwards owned by a workspace.
//!
//! A forward is a real `kubectl port-forward` child process against the live
//! cluster. In keeping with §3.1/§3.3 of the paper, each one is an ordinary
//! *component fiber*: `ctx.inject(["cluster"])` declares the dependency, and
//! `ctx.effect` registers the one inverse that actually stops the process —
//! `on_dispose` stops the supervisor, kills the child and joins the supervisor
//! and its reader threads. Retiring the fiber (Stop, switching or disabling the
//! cluster, ending the session) runs that inverse in LIFO order and leaves
//! nothing behind.
//!
//! The workspace keeps the handles, so the detail sidebar, the Port forwards
//! page and the Network secondary menu all see one list. Retiring a fiber can
//! wait for a child process to exit, so the UI only ever asks a worker thread
//! to do it and never blocks while the inverse runs.
//!
//! DEMO has no pod to forward to, so starting one is refused instead of
//! inventing a simulation (§6.1). A forward that already reached the cluster
//! is an emission: stopping it cannot undo the bytes that were proxied.

use std::io::BufRead;
use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use cairn_core::component::ApplyResult;
use cairn_core::{Component, ConfigValue, Context as CoreContext, Fiber, State};
use cairn_kube::CLUSTER;

#[derive(Debug, Default)]
pub(crate) struct ForwardStatus {
    lines: Vec<String>,
    /// A kubectl child process is currently running.
    alive: bool,
    /// kubectl printed `Forwarding from`, so the local listener is accepting.
    ready: bool,
}

/// A point-in-time view of a forward, cheap enough to take while rendering.
#[derive(Clone, Debug, Default)]
pub struct ForwardSnapshot {
    pub alive: bool,
    pub ready: bool,
    /// The most recent status lines, newest first.
    pub lines: Vec<String>,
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

/// One forward, holding the `Fiber` handle that makes "stop" a real unload
/// rather than a scattered cleanup call.
pub struct Forward {
    pub id: u64,
    pub namespace: String,
    pub target: String,
    pub local_port: u16,
    pub remote_port: u16,
    pub open_after: bool,
    status: Arc<Mutex<ForwardStatus>>,
    fiber: Fiber,
}

impl Forward {
    pub fn snapshot(&self) -> ForwardSnapshot {
        let status = self
            .status
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        ForwardSnapshot {
            alive: status.alive,
            ready: status.ready,
            lines: status.lines.iter().rev().take(3).cloned().collect(),
        }
    }

    fn status(&self) -> &Arc<Mutex<ForwardStatus>> {
        &self.status
    }

    pub fn state(&self) -> State {
        self.fiber.state()
    }

    /// The local URL a browser should open for this tunnel. HTTPS is assumed
    /// only for the conventional TLS ports; anything else is plain HTTP.
    pub fn local_url(&self) -> String {
        local_url(self.remote_port, self.local_port)
    }

    fn retire_on_worker(&self) {
        let fiber = self.fiber.clone();
        std::thread::spawn(move || fiber.retire());
    }
}

/// `http://127.0.0.1:<local>/`, or `https://` when the remote service port is
/// one of the conventional TLS ports. This is a guess shown to the operator,
/// not a probe of the remote service.
pub fn local_url(remote_port: u16, local_port: u16) -> String {
    let scheme = if matches!(remote_port, 443 | 8443) {
        "https"
    } else {
        "http"
    };
    format!("{scheme}://127.0.0.1:{local_port}/")
}

/// A port the OS reports as free on the loopback interface right now. Port 0
/// asks the system to pick one; the listener is closed immediately so the
/// forward can bind it. There is a race between this probe and kubectl, so the
/// start path still reports a bind failure as an ordinary error.
pub fn free_local_port() -> Option<u16> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).ok()?;
    listener.local_addr().ok().map(|address| address.port())
}

pub fn parse_port(text: &str, label: &str) -> Result<u16, String> {
    match text.trim().parse::<u16>() {
        Ok(port) if port > 0 => Ok(port),
        _ => Err(format!("{label} must be a number between 1 and 65535.")),
    }
}

/// Accept a bare name (kubectl's own default type) or `TYPE/NAME` for the
/// resource kinds `kubectl port-forward` understands.
pub fn validate_target(target: &str) -> bool {
    let target = target.trim();
    if target.is_empty() || target.starts_with('-') {
        return false;
    }
    match target.split_once('/') {
        Some((kind, name)) => {
            !name.is_empty()
                && !name.contains('/')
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
        }
        None => true,
    }
}

/// Hand a URL to the desktop's default browser. This is an emission: the
/// browser tab that opens cannot be closed again by unloading a component.
pub fn open_in_browser(url: &str) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // `rundll32 url.dll,FileProtocolHandler <url>` hands the URL to the
        // default protocol handler without going through a shell.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        Command::new("rundll32.exe")
            .args(["url.dll,FileProtocolHandler", url])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map(|_| ())
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open").arg(url).spawn().map(|_| ())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        Command::new("xdg-open").arg(url).spawn().map(|_| ())
    }
}

/// Watch a forward until it is ready, then open its local URL once. The watcher
/// exits without opening anything if the fiber retires or fails first, or if
/// the tunnel does not become ready within a minute; the forward itself keeps
/// running and the URL can still be opened by hand.
fn fiber_alive(fiber: &Fiber) -> bool {
    !matches!(
        fiber.state(),
        State::Inactive | State::Unloading | State::Failed(_)
    )
}

fn spawn_open_when_ready(fiber: Fiber, status: Arc<Mutex<ForwardStatus>>, url: String) {
    std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            if !fiber_alive(&fiber) {
                return;
            }
            let ready = status
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .ready;
            if ready {
                // Stop can race with the ready flag. Re-check the fiber right
                // before the irreversible browser launch so a retired tunnel
                // never opens a page for a dead local address.
                if !fiber_alive(&fiber) {
                    return;
                }
                let line = match open_in_browser(&url) {
                    Ok(()) => format!("opened {url} in the default browser"),
                    Err(error) => format!("ready, but the browser could not be opened: {error}"),
                };
                status
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .lines
                    .push(line);
                return;
            }
            if Instant::now() >= deadline {
                status
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .lines
                    .push("forward is not ready yet; open the URL by hand once it is".into());
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    });
}

/// The component that owns one forwarded port: a supervisor thread that runs
/// `kubectl port-forward` and restarts it with bounded exponential backoff when
/// the tunnel drops. Its key is namespaced and versioned (§5.3).
pub(crate) fn port_forward_component() -> Component {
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

/// Create one forward fiber and its supervisor. Returns the handle and its
/// status; `Err` is a component that failed to load (already retired).
pub(crate) fn start_component(
    ctx: &CoreContext,
    context: &str,
    kubeconfig: Option<&str>,
    namespace: &str,
    target: &str,
    local_port: u16,
    remote_port: u16,
) -> Result<(Fiber, Arc<Mutex<ForwardStatus>>), String> {
    let status = Arc::new(Mutex::new(ForwardStatus {
        lines: vec![format!("starting kubectl port-forward in {namespace}")],
        alive: false,
        ready: false,
    }));
    let config = ForwardConfig {
        context: context.to_string(),
        kubeconfig: kubeconfig.map(str::to_string),
        namespace: namespace.to_string(),
        target: target.to_string(),
        local_port,
        remote_port,
        status: status.clone(),
    };
    // Loading a component is the only way this process comes into existence.
    // Its own `on_dispose` is the only thing that stops it.
    let fiber = ctx.use_component(port_forward_component(), ConfigValue::new(config));
    match fiber.state() {
        State::Failed(error) => {
            fiber.retire();
            Err(error)
        }
        _ => Ok((fiber, status)),
    }
}

pub(crate) fn build_forward(
    id: u64,
    namespace: String,
    target: String,
    local_port: u16,
    remote_port: u16,
    open_after: bool,
    fiber: Fiber,
    status: Arc<Mutex<ForwardStatus>>,
) -> Forward {
    let forward = Forward {
        id,
        namespace,
        target,
        local_port,
        remote_port,
        open_after,
        status,
        fiber,
    };
    if open_after {
        spawn_open_when_ready(
            forward.fiber.clone(),
            forward.status().clone(),
            forward.local_url(),
        );
    }
    forward
}

/// Ask a worker thread to retire a forward; the UI thread must never wait for
/// a child process to exit.
pub(crate) fn retire_on_worker(forward: Forward) {
    forward.retire_on_worker();
}

/// Retire synchronously. Used only when a session is torn down and the process
/// must not leave a kubectl child behind before the root context is disposed.
pub(crate) fn retire_now(forward: Forward) {
    forward.fiber.retire();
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
        if let Some(thread) =
            reader_thread(stdout, spec.status.clone(), eof.clone(), ready.clone())
        {
            threads.push(thread);
        }
        if let Some(thread) =
            reader_thread(stderr, spec.status.clone(), eof.clone(), ready.clone())
        {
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
            status
                .lines
                .push(format!("kubectl exited; reconnecting in {}s", delay.as_secs()));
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
    Duration::from_secs(1u64 << failures.clamp(1, 4))
}

fn sleep_unless_stopped(duration: Duration, stop: &Arc<AtomicBool>) -> bool {
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_url_uses_loopback_and_a_guessed_scheme() {
        assert_eq!(local_url(80, 18080), "http://127.0.0.1:18080/");
        assert_eq!(local_url(3000, 18081), "http://127.0.0.1:18081/");
        assert_eq!(local_url(443, 18443), "https://127.0.0.1:18443/");
        assert_eq!(local_url(8443, 18444), "https://127.0.0.1:18444/");
    }

    #[test]
    fn free_local_port_reports_a_nonzero_user_port() {
        let port = free_local_port().expect("the loopback interface should hand out a port");
        assert!(port > 0);
    }

    #[test]
    fn target_validation_accepts_kubectl_types_and_rejects_option_like_names() {
        assert!(validate_target("pod/api"));
        assert!(validate_target("service/web"));
        assert!(validate_target("deploy/api"));
        assert!(validate_target("api"));
        assert!(!validate_target(""));
        assert!(!validate_target("--help"));
        assert!(!validate_target("pod/"));
        assert!(!validate_target("secret/foo"));
        assert!(!validate_target("pod/a/b"));
    }

    #[test]
    fn parse_port_rejects_zero_garbage_and_overflow() {
        assert_eq!(parse_port(" 8080 ", "Local port").unwrap(), 8080);
        assert_eq!(parse_port("65535", "Local port").unwrap(), 65535);
        assert!(parse_port("0", "Local port").is_err());
        assert!(parse_port("65536", "Local port").is_err());
        assert!(parse_port("http", "Local port").is_err());
    }
}
