//! Local port-forwards owned by the app.
//!
//! Each forward is one `kubectl port-forward` child bound to 127.0.0.1. The
//! manager owns the children for the lifetime of the window and kills them when
//! the operator stops a forward or the app exits.

use std::io::Read;
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct ForwardView {
    pub id: u64,
    pub resource_uid: String,
    pub label: String,
    pub target: String,
    pub protocol: String,
    pub remote_port: u16,
    pub local_port: u16,
}

pub struct PortForward {
    pub id: u64,
    pub resource_uid: String,
    pub label: String,
    pub target: String,
    pub protocol: String,
    pub remote_port: u16,
    pub local_port: u16,
    child: Child,
    stderr: Arc<Mutex<String>>,
}

impl Drop for PortForward {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl PortForward {
    fn view(&self) -> ForwardView {
        ForwardView {
            id: self.id,
            resource_uid: self.resource_uid.clone(),
            label: self.label.clone(),
            target: self.target.clone(),
            protocol: self.protocol.clone(),
            remote_port: self.remote_port,
            local_port: self.local_port,
        }
    }
}

#[derive(Default)]
pub struct PortForwardManager {
    entries: Vec<PortForward>,
    next_id: u64,
}

impl PortForwardManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reserve_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    pub fn insert(&mut self, forward: PortForward) {
        self.entries.push(forward);
    }

    pub fn stop(&mut self, id: u64) {
        self.entries.retain(|entry| entry.id != id);
    }

    pub fn views_for(&self, resource_uid: &str) -> Vec<ForwardView> {
        self.entries
            .iter()
            .filter(|entry| entry.resource_uid == resource_uid)
            .map(PortForward::view)
            .collect()
    }
}

/// The argument list for one `kubectl port-forward` child. Kept public so the
/// command shape can be unit-tested without spawning a process.
pub fn forward_args(
    kubeconfig: Option<&str>,
    context: Option<&str>,
    namespace: &str,
    target: &str,
    local_port: u16,
    remote_port: u16,
) -> Vec<String> {
    let mut args = Vec::new();
    if let Some(kubeconfig) = kubeconfig.filter(|path| !path.trim().is_empty()) {
        args.push("--kubeconfig".into());
        args.push(kubeconfig.to_string());
    }
    if let Some(context) = context.filter(|context| !context.trim().is_empty()) {
        args.push("--context".into());
        args.push(context.to_string());
    }
    args.extend([
        "-n".into(),
        namespace.to_string(),
        "port-forward".into(),
        target.to_string(),
        format!("{local_port}:{remote_port}"),
        "--address".into(),
        "127.0.0.1".into(),
    ]);
    args
}

#[allow(clippy::too_many_arguments)]
pub fn spawn_forward(
    id: u64,
    kubeconfig: Option<&str>,
    context: Option<&str>,
    namespace: &str,
    target: &str,
    remote_port: u16,
    protocol: &str,
    label: String,
    resource_uid: String,
) -> Result<PortForward, String> {
    let local_port = free_local_port()?;
    let args = forward_args(
        kubeconfig,
        context,
        namespace,
        target,
        local_port,
        remote_port,
    );
    let mut command = Command::new("kubectl");
    command.args(&args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("cannot run kubectl: {error} (is it installed and on PATH?)"))?;
    let stderr = Arc::new(Mutex::new(String::new()));
    if let Some(mut pipe) = child.stderr.take() {
        let sink = stderr.clone();
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = pipe.read_to_string(&mut text);
            if let Ok(mut sink) = sink.lock() {
                *sink = text;
            }
        });
    }

    // kubectl binds the local listener quickly; wait for it so the UI never
    // reports an address that is not accepting connections yet.
    let address = format!("127.0.0.1:{local_port}");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            let text = stderr
                .lock()
                .map(|text| text.trim().to_string())
                .unwrap_or_default();
            return Err(if text.is_empty() {
                format!("kubectl port-forward exited with {status}")
            } else {
                format!("kubectl port-forward exited with {status}: {text}")
            });
        }
        if TcpStream::connect_timeout(
            &address.parse().map_err(|error| format!("bad local address: {error}"))?,
            Duration::from_millis(120),
        )
        .is_ok()
        {
            return Ok(PortForward {
                id,
                resource_uid,
                label,
                target: target.to_string(),
                protocol: protocol.to_string(),
                remote_port,
                local_port,
                child,
                stderr,
            });
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let text = stderr
                .lock()
                .map(|text| text.trim().to_string())
                .unwrap_or_default();
            return Err(if text.is_empty() {
                format!("port-forward did not open {address} in time")
            } else {
                format!("port-forward failed: {text}")
            });
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn free_local_port() -> Result<u16, String> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|error| format!("cannot reserve a local port: {error}"))?;
    listener
        .local_addr()
        .map(|address| address.port())
        .map_err(|error| format!("cannot read the reserved port: {error}"))
}

#[cfg(test)]
mod tests {
    use super::forward_args;

    #[test]
    fn forward_args_pin_the_context_namespace_and_loopback() {
        let args = forward_args(
            Some("C:/kube/config"),
            Some("prod"),
            "payments",
            "pod/checkout-4k2m",
            18080,
            8080,
        );
        assert_eq!(
            args,
            vec![
                "--kubeconfig",
                "C:/kube/config",
                "--context",
                "prod",
                "-n",
                "payments",
                "port-forward",
                "pod/checkout-4k2m",
                "18080:8080",
                "--address",
                "127.0.0.1",
            ]
        );
    }
}
