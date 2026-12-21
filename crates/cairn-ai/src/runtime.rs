//! The Python runtime that ships with Cairn.
//!
//! The AI component is usable as soon as it is activated: `runtime/python`
//! next to the executable contains CPython 3.12 plus `deepseek-harness-sdk`.
//! There is no first-run download and no dependency on the machine's Python.
//!
//! `CAIRN_PYTHON` remains an explicit override for development; it is checked
//! first, but the default path is always the bundled interpreter.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const SDK_VERSION: &str = "0.2.2rc2";
/// Upper bound for the bundled-runtime version probe. A hung interpreter must
/// not leave the assistant in "Starting" forever; past this deadline the
/// runtime is reported as not ready.
const PROBE_TIMEOUT: Duration = Duration::from_secs(15);

pub fn ai_root() -> PathBuf {
    // Per-user application data, never the install directory: the AI session
    // state and the provider overlay must survive an upgrade.
    #[cfg(windows)]
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    #[cfg(target_os = "macos")]
    let base = std::env::var_os("HOME")
        .map(|home| PathBuf::from(home).join("Library").join("Application Support"));
    #[cfg(not(any(windows, target_os = "macos")))]
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")));
    base.unwrap_or_else(std::env::temp_dir).join("Cairn").join("ai")
}

#[derive(Clone, Debug)]
pub struct Runtime {
    pub python: PathBuf,
    pub version: String,
    pub sdk: String,
    pub label: String,
}

pub fn bundled_python() -> Option<PathBuf> {
    let relative = if cfg!(windows) {
        Path::new("runtime").join("python").join("python.exe")
    } else {
        Path::new("runtime").join("python").join("bin").join("python")
    };
    let mut roots = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            roots.push(parent.to_path_buf());
            // A macOS bundle keeps the payload in Contents/Resources, next to
            // (not inside) Contents/MacOS where the executable lives.
            if let Some(contents) = parent.parent() {
                roots.push(contents.join("Resources"));
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        roots.push(cwd.clone());
        // A development checkout keeps the packaged runtime under `dist/`.
        roots.push(cwd.join("dist"));
    }
    roots
        .into_iter()
        .map(|root| root.join(&relative))
        .find(|path| path.is_file())
}

pub fn find_ready() -> Option<Runtime> {
    if let Ok(path) = std::env::var("CAIRN_PYTHON") {
        let path = PathBuf::from(path);
        if let Some(runtime) = probe(&path, "external Python") {
            return Some(runtime);
        }
    }
    let python = bundled_python()?;
    probe(&python, "Cairn bundled Python")
}

fn probe(python: &Path, label: &str) -> Option<Runtime> {
    let mut command = std::process::Command::new(python);
    command.args([
        "-c",
        "import sys; print(sys.version.split()[0]); import deepseek_harness; print(getattr(deepseek_harness, '__version__', 'installed'))",
    ]);
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let output = output_with_timeout(command, PROBE_TIMEOUT)?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut lines = text.lines();
    let version = lines.next()?.trim().to_string();
    let sdk = lines.next()?.trim().to_string();
    if version.is_empty() || sdk.is_empty() {
        return None;
    }
    Some(Runtime {
        python: python.to_path_buf(),
        label: format!("{label} · Python {version} · SDK {sdk}"),
        version,
        sdk,
    })
}

/// Run a command to completion, or kill it once `timeout` has elapsed. A
/// plain `Command::output()` waits forever on an interpreter that never exits.
fn output_with_timeout(
    mut command: std::process::Command,
    timeout: Duration,
) -> Option<std::process::Output> {
    let mut child = command.spawn().ok()?;
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    if let Some(mut out) = child.stdout.take() {
        out.read_to_end(&mut stdout).ok()?;
    }
    if let Some(mut err) = child.stderr.take() {
        err.read_to_end(&mut stderr).ok()?;
    }
    Some(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_runtime_is_found_in_a_packaged_tree() {
        // The unit test runs from the workspace; `dist/runtime` may or may not
        // exist. When it does, it must be the one the app would use.
        if let Some(python) = bundled_python() {
            assert!(python.is_file());
            assert!(python.ends_with("python.exe") || python.ends_with("python"));
        }
    }

    #[test]
    fn a_hung_probe_process_is_killed_at_the_deadline() {
        let mut slow = if cfg!(windows) {
            let mut command = std::process::Command::new("cmd");
            command.args(["/C", "ping -n 6 127.0.0.1 >nul"]);
            command
        } else {
            let mut command = std::process::Command::new("sleep");
            command.arg("5");
            command
        };
        slow.stdout(std::process::Stdio::piped());
        slow.stderr(std::process::Stdio::piped());
        let started = Instant::now();
        assert!(
            output_with_timeout(slow, Duration::from_millis(250)).is_none(),
            "a probe that never exits must time out instead of waiting forever"
        );
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "the deadline must bound the wait, took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_quick_probe_process_returns_its_output() {
        let mut quick = if cfg!(windows) {
            let mut command = std::process::Command::new("cmd");
            command.args(["/C", "echo probe-ok"]);
            command
        } else {
            let mut command = std::process::Command::new("echo");
            command.arg("probe-ok");
            command
        };
        quick.stdout(std::process::Stdio::piped());
        quick.stderr(std::process::Stdio::piped());
        let output = output_with_timeout(quick, Duration::from_secs(10)).expect("output");
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains("probe-ok"));
    }
}
