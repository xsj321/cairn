//! Exec credential plugins: how a cloud kubeconfig actually authenticates.
//!
//! `users[].user.exec` names a command the cluster's vendor ships — `aws eks
//! get-token`, `gke-gcloud-auth-plugin`, `kubelogin`, `oidc-login`, `az`. The
//! client runs it and reads an `ExecCredential` document from stdout. That
//! document is the only credential the context has: the kubeconfig itself holds
//! no token and no certificate, which is exactly why a client that ignores
//! `exec` sends an anonymous request and gets `401` while `kubectl` and every
//! Lens-family tool connect fine.
//!
//! The child process is bounded on all three axes that matter: stdin is closed
//! (this client has no terminal to lend it), both pipes are drained on their own
//! threads so a verbose plugin cannot deadlock on a full pipe buffer, and the
//! wait has a deadline so a plugin that blocks forever cannot hold a worker.

use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::kubeconfig::ExecSpec;

/// How long a credential plugin may take before it is killed. `aws sso login`
/// and `kubelogin` can legitimately spend a few seconds on a token exchange;
/// twenty is generous without letting a hung plugin own a thread for minutes.
pub const TIMEOUT: Duration = Duration::from_secs(20);

/// What a plugin returned. One of `token` or the certificate pair is set.
#[derive(Clone, Debug, Default)]
pub struct ExecCredential {
    pub token: Option<String>,
    pub client_certificate: Option<Vec<u8>>,
    pub client_key: Option<Vec<u8>>,
    pub expires: Option<SystemTime>,
}

impl ExecCredential {
    /// True when the credential is past (or within 30 s of) its expiry. The
    /// margin exists so a token does not expire between the check and the
    /// request that uses it.
    pub fn is_expired(&self, now: SystemTime) -> bool {
        match self.expires {
            Some(at) => now + Duration::from_secs(30) >= at,
            None => false,
        }
    }
}

/// Run the plugin and parse what it printed.
pub fn run(spec: &ExecSpec) -> Result<ExecCredential, String> {
    if spec.command.trim().is_empty() {
        return Err("the exec block names no command".into());
    }
    if spec
        .interactive_mode
        .eq_ignore_ascii_case("Always")
    {
        return Err(format!(
            "exec plugin `{}` declares interactiveMode: Always and needs a terminal to prompt, \
             which Cairn cannot give it. Run `kubectl get nodes` once in a shell to complete the \
             login, then reconnect.",
            spec.command
        ));
    }

    let info = exec_info(spec);
    let mut command = Command::new(&spec.command);
    command
        .args(&spec.args)
        .env("KUBERNETES_EXEC_INFO", &info)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (name, value) in &spec.env {
        command.env(name, value);
    }
    // A GUI process has no console of its own. Without this flag Windows gives
    // every vendor credential plugin (`aws`, `gcloud`, `kubelogin`, ...) a fresh
    // console window, which looks like a stray cmd.exe next to Cairn.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }

    let mut child = command.spawn().map_err(|error| {
        format!(
            "cannot run exec plugin `{}`: {error}. Is the vendor CLI installed and on PATH?",
            spec.command
        )
    })?;

    let stdout = child.stdout.take().map(drain);
    let stderr = child.stderr.take().map(drain);
    let status = wait_with_deadline(&mut child, &spec.command)?;
    let stdout = stdout.and_then(|handle| handle.join().ok()).unwrap_or_default();
    let stderr = stderr.and_then(|handle| handle.join().ok()).unwrap_or_default();

    if !status.success() {
        let detail = tail(&stderr);
        return Err(format!(
            "exec plugin `{}` exited with {}{}",
            spec.command,
            status
                .code()
                .map(|code| code.to_string())
                .unwrap_or_else(|| "a signal".into()),
            if detail.is_empty() {
                String::new()
            } else {
                format!(": {detail}")
            }
        ));
    }

    parse(&stdout).map_err(|error| format!("exec plugin `{}` {error}", spec.command))
}

fn drain<R: Read + Send + 'static>(mut pipe: R) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = pipe.read_to_end(&mut buffer);
        buffer
    })
}

fn wait_with_deadline(child: &mut Child, command: &str) -> Result<std::process::ExitStatus, String> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) => {}
            Err(error) => return Err(format!("cannot wait for exec plugin `{command}`: {error}")),
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "exec plugin `{command}` did not answer within {} s and was stopped",
                TIMEOUT.as_secs()
            ));
        }
        thread::sleep(Duration::from_millis(25));
    }
}

/// The `KUBERNETES_EXEC_INFO` document client-go passes to every plugin. It is
/// how a v1 plugin learns it must not prompt, and — when the context sets
/// `provideClusterInfo` — how it reaches the cluster it is authenticating to.
fn exec_info(spec: &ExecSpec) -> String {
    let mut inner = serde_json::Map::new();
    inner.insert("interactive".into(), serde_json::Value::Bool(false));
    if let Some(cluster) = &spec.cluster {
        inner.insert("cluster".into(), cluster.clone());
    }
    let info = serde_json::json!({
        "apiVersion": spec.api_version,
        "kind": "ExecCredential",
        "spec": serde_json::Value::Object(inner),
    });
    info.to_string()
}

fn tail(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let trimmed = text.trim();
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 300 {
        return trimmed.to_string();
    }
    chars[chars.len() - 300..].iter().collect()
}

fn parse(stdout: &[u8]) -> Result<ExecCredential, String> {
    let doc: serde_json::Value = serde_json::from_slice(stdout).map_err(|error| {
        let printed = tail(stdout);
        if printed.is_empty() {
            format!("printed nothing on stdout ({error})")
        } else {
            format!("printed something that is not an ExecCredential ({error}): {printed}")
        }
    })?;
    let status = doc
        .get("status")
        .and_then(|value| value.as_object())
        .ok_or_else(|| "printed no `status` object".to_string())?;

    let token = status
        .get("token")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(str::to_string);
    let certificate = status
        .get("clientCertificateData")
        .and_then(|value| value.as_str())
        .filter(|pem| !pem.trim().is_empty())
        .map(|pem| pem.as_bytes().to_vec());
    let key = status
        .get("clientKeyData")
        .and_then(|value| value.as_str())
        .filter(|pem| !pem.trim().is_empty())
        .map(|pem| pem.as_bytes().to_vec());
    let expires = status
        .get("expirationTimestamp")
        .and_then(|value| value.as_str())
        .and_then(parse_rfc3339);

    if token.is_none() && certificate.is_none() {
        return Err("returned neither a token nor a client certificate".into());
    }
    Ok(ExecCredential {
        token,
        client_certificate: certificate,
        client_key: key,
        expires,
    })
}

/// Parse the RFC 3339 timestamps Kubernetes puts in `expirationTimestamp`.
///
/// A full date-time library would be one dependency for one field; the format
/// here is fixed (`2026-12-03T05:04:05Z`, optional fractional seconds and
/// numeric offset), and a wrong answer only costs an early refresh.
pub fn parse_rfc3339(text: &str) -> Option<SystemTime> {
    let text = text.trim();
    let bytes = text.as_bytes();
    if bytes.len() < 19 || bytes[4] != b'-' || bytes[7] != b'-' || bytes[13] != b':' || bytes[16] != b':' {
        return None;
    }
    let separator = bytes[10];
    if separator != b'T' && separator != b't' && separator != b' ' {
        return None;
    }
    let year: i64 = text.get(0..4)?.parse().ok()?;
    let month: u32 = text.get(5..7)?.parse().ok()?;
    let day: u32 = text.get(8..10)?.parse().ok()?;
    let hour: i64 = text.get(11..13)?.parse().ok()?;
    let minute: i64 = text.get(14..16)?.parse().ok()?;
    let second: i64 = text.get(17..19)?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 60 {
        return None;
    }

    let mut rest = text.get(19..)?;
    if let Some(fraction) = rest.strip_prefix('.') {
        let digits = fraction
            .bytes()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        if digits == 0 {
            return None;
        }
        rest = &fraction[digits..];
    }

    let offset = match rest.as_bytes().first()? {
        b'Z' | b'z' => 0,
        sign @ (b'+' | b'-') => {
            let body = rest.get(1..)?;
            let (hours, minutes) = match body.split_once(':') {
                Some((hours, minutes)) => (hours, minutes),
                None if body.len() >= 4 => (&body[0..2], &body[2..4]),
                None => return None,
            };
            let hours: i64 = hours.parse().ok()?;
            let minutes: i64 = minutes.parse().ok()?;
            let magnitude = hours * 3600 + minutes * 60;
            if *sign == b'-' {
                -magnitude
            } else {
                magnitude
            }
        }
        _ => return None,
    };

    let days = days_from_civil(year, month, day);
    let seconds = days * 86_400 + hour * 3_600 + minute * 60 + second - offset;
    if seconds >= 0 {
        UNIX_EPOCH.checked_add(Duration::from_secs(seconds as u64))
    } else {
        UNIX_EPOCH.checked_sub(Duration::from_secs(seconds.unsigned_abs()))
    }
}

/// Days since 1970-01-01, by Howard Hinnant's civil-from-days inverse. Exact for
/// every date the Gregorian calendar is defined for.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month = month as i64;
    let day_of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day as i64 - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seconds_since_epoch(text: &str) -> u64 {
        parse_rfc3339(text)
            .unwrap_or_else(|| panic!("{text} did not parse"))
            .duration_since(UNIX_EPOCH)
            .expect("after the epoch")
            .as_secs()
    }

    #[test]
    fn parses_the_epoch() {
        assert_eq!(seconds_since_epoch("1970-01-01T00:00:00Z"), 0);
    }

    #[test]
    fn parses_a_known_instant() {
        // 2000-01-01T00:00:00Z
        assert_eq!(seconds_since_epoch("2000-01-01T00:00:00Z"), 946_684_800);
    }

    #[test]
    fn an_offset_is_applied() {
        // Same instant expressed in two zones.
        assert_eq!(
            seconds_since_epoch("2026-12-03T08:00:00+08:00"),
            seconds_since_epoch("2026-12-03T00:00:00Z")
        );
        assert_eq!(
            seconds_since_epoch("2026-12-02T19:00:00-05:00"),
            seconds_since_epoch("2026-12-03T00:00:00Z")
        );
    }

    #[test]
    fn fractional_seconds_are_ignored_not_fatal() {
        assert_eq!(
            seconds_since_epoch("2026-12-03T00:00:00.123456Z"),
            seconds_since_epoch("2026-12-03T00:00:00Z")
        );
    }

    #[test]
    fn nonsense_is_refused() {
        assert!(parse_rfc3339("").is_none());
        assert!(parse_rfc3339("tomorrow").is_none());
        assert!(parse_rfc3339("2026-13-03T00:00:00Z").is_none());
    }

    #[test]
    fn a_credential_without_an_expiry_never_counts_as_expired() {
        let credential = ExecCredential {
            token: Some("t".into()),
            ..Default::default()
        };
        assert!(!credential.is_expired(SystemTime::UNIX_EPOCH));
    }

    #[test]
    fn a_credential_expires_thirty_seconds_early() {
        let at = UNIX_EPOCH + Duration::from_secs(1_000);
        let credential = ExecCredential {
            token: Some("t".into()),
            expires: Some(at),
            ..Default::default()
        };
        assert!(!credential.is_expired(UNIX_EPOCH + Duration::from_secs(900)));
        assert!(credential.is_expired(UNIX_EPOCH + Duration::from_secs(975)));
        assert!(credential.is_expired(at));
    }

    #[test]
    fn a_status_without_a_credential_is_an_error() {
        let stdout = br#"{"apiVersion":"client.authentication.k8s.io/v1beta1","kind":"ExecCredential","status":{}}"#;
        let error = parse(stdout).expect_err("no credential");
        assert!(error.contains("neither a token nor a client certificate"), "{error}");
    }

    #[test]
    fn stdout_that_is_not_json_is_reported_with_what_it_said() {
        let error = parse(b"error: sso session expired\n").expect_err("not json");
        assert!(error.contains("sso session expired"), "{error}");
    }

    #[test]
    fn a_token_is_read_with_its_expiry() {
        let stdout = br#"{"status":{"token":"  abc  ","expirationTimestamp":"2026-12-03T00:00:00Z"}}"#;
        let credential = parse(stdout).expect("credential");
        assert_eq!(credential.token.as_deref(), Some("abc"));
        assert!(credential.expires.is_some());
    }

    #[test]
    fn a_certificate_pair_is_read() {
        let stdout = br#"{"status":{"clientCertificateData":"-----BEGIN CERTIFICATE-----","clientKeyData":"-----BEGIN PRIVATE KEY-----"}}"#;
        let credential = parse(stdout).expect("credential");
        assert!(credential.token.is_none());
        assert!(credential.client_certificate.is_some());
        assert!(credential.client_key.is_some());
    }

    #[test]
    fn interactive_mode_always_is_refused_before_spawning() {
        let spec = ExecSpec {
            command: "definitely-not-a-real-binary-cairn".into(),
            interactive_mode: "Always".into(),
            ..Default::default()
        };
        let error = run(&spec).expect_err("refused");
        assert!(error.contains("interactiveMode: Always"), "{error}");
    }

    #[test]
    fn a_missing_binary_names_the_command_and_the_likely_cause() {
        let spec = ExecSpec {
            command: "definitely-not-a-real-binary-cairn".into(),
            interactive_mode: "Never".into(),
            ..Default::default()
        };
        let error = run(&spec).expect_err("cannot spawn");
        assert!(error.contains("definitely-not-a-real-binary-cairn"), "{error}");
        assert!(error.contains("PATH"), "{error}");
    }

    /// A plugin is a program, so the only honest fixture is a program. On
    /// Windows `cmd /c <script>` is that program; the script prints exactly what
    /// a real plugin prints.
    #[cfg(windows)]
    fn fixture(name: &str, body: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cairn-exec-{}-{}",
            std::process::id(),
            name
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("plugin.cmd");
        std::fs::write(&path, body).expect("write fixture");
        path
    }

    #[cfg(windows)]
    #[test]
    fn runs_a_real_process_and_reads_its_token() {
        let script = fixture(
            "token",
            "@echo off\r\necho {\"apiVersion\":\"client.authentication.k8s.io/v1beta1\",\"kind\":\"ExecCredential\",\"status\":{\"token\":\"from-a-real-process\"}}\r\n",
        );
        let spec = ExecSpec {
            command: "cmd".into(),
            args: vec!["/c".into(), script.to_string_lossy().into_owned()],
            interactive_mode: "Never".into(),
            ..Default::default()
        };
        let credential = run(&spec).expect("credential");
        assert_eq!(credential.token.as_deref(), Some("from-a-real-process"));
    }

    #[cfg(windows)]
    #[test]
    fn a_failing_plugin_reports_its_own_message() {
        let script = fixture(
            "failure",
            "@echo off\r\necho error: token refresh failed 1>&2\r\nexit /b 3\r\n",
        );
        let spec = ExecSpec {
            command: "cmd".into(),
            args: vec!["/c".into(), script.to_string_lossy().into_owned()],
            interactive_mode: "Never".into(),
            ..Default::default()
        };
        let error = run(&spec).expect_err("failed");
        assert!(error.contains("exited with 3"), "{error}");
        assert!(error.contains("token refresh failed"), "{error}");
    }
}
