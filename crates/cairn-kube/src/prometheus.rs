//! Prometheus as a metrics provider.
//!
//! `metrics-server` answers "right now, per object" from a one-minute window.
//! Prometheus answers the same question from whatever retention and recording
//! rules the cluster has, which is why a cluster with the Prometheus Operator
//! installed usually wants this source instead.
//!
//! The queries are deliberately standard cAdvisor ones rather than
//! kube-prometheus recording rules: `container_cpu_usage_seconds_total` and
//! `container_memory_working_set_bytes` exist wherever a kubelet exposes
//! cAdvisor metrics, and they need no recording rules to be enabled. Node usage
//! is summed from the pods on that node — an approximation, and the provider
//! says so in its `detail` line rather than presenting it as node-exporter data.

use std::collections::BTreeMap;
use std::io::Read;
use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::client::KubeClient;
use crate::metrics::MetricSample;
use crate::store::Store;

/// Cores used per pod, in a form that multiplies cleanly to millicores.
pub const CPU_QUERY: &str =
    r#"sum by (namespace, pod) (rate(container_cpu_usage_seconds_total{container!="",container!="POD"}[1m]))"#;
/// Working set per pod, in bytes.
pub const MEMORY_QUERY: &str = r#"sum by (namespace, pod) (container_memory_working_set_bytes{container!="",container!="POD"})"#;
/// Pod network receive/transmit, in bytes per second. cAdvisor exposes these
/// on the pod sandbox; `interface!="lo"` keeps loopback chatter out.
pub const RX_QUERY: &str =
    r#"sum by (namespace, pod) (rate(container_network_receive_bytes_total{interface!="lo"}[1m]))"#;
pub const TX_QUERY: &str =
    r#"sum by (namespace, pod) (rate(container_network_transmit_bytes_total{interface!="lo"}[1m]))"#;

#[derive(Clone)]
pub struct PrometheusClient {
    base: String,
    token: Option<String>,
    agent: ureq::Agent,
}

impl PrometheusClient {
    pub fn new(url: &str, token: Option<String>) -> Result<PrometheusClient, String> {
        let base = url.trim().trim_end_matches('/').to_string();
        if base.is_empty() {
            return Err("Prometheus: no endpoint configured".into());
        }
        if !(base.starts_with("http://") || base.starts_with("https://")) {
            return Err(format!(
                "Prometheus endpoint must be an http(s) URL, not `{base}`"
            ));
        }
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(8))
            .timeout_read(Duration::from_secs(10))
            .user_agent("cairn/0.1 (+prometheus)")
            .build();
        Ok(PrometheusClient {
            base,
            token: token.filter(|token| !token.trim().is_empty()),
            agent,
        })
    }

    pub fn endpoint(&self) -> &str {
        &self.base
    }

    /// The two things an operator needs before trusting a discovered endpoint:
    /// it speaks the Prometheus HTTP API, and it answers a query. A port-forward
    /// can come up before the process behind it is ready, so this is retried by
    /// the caller rather than assumed.
    pub fn probe(&self) -> Result<(), String> {
        let url = format!("{}/api/v1/query?query=1", self.base);
        let mut request = self.agent.get(&url);
        if let Some(token) = &self.token {
            request = request.set("Authorization", &format!("Bearer {token}"));
        }
        let response = request
            .call()
            .map_err(|error| format!("Prometheus is not reachable: {error}"))?;
        let text = response
            .into_string()
            .map_err(|error| format!("Prometheus answered unreadably: {error}"))?;
        let body: Value = serde_json::from_str(&text)
            .map_err(|error| format!("Prometheus did not answer with JSON: {error}"))?;
        if body.get("status").and_then(|status| status.as_str()) == Some("success") {
            Ok(())
        } else {
            let message = body
                .get("error")
                .and_then(|error| error.as_str())
                .unwrap_or("query rejected");
            Err(format!("Prometheus rejected a probe query: {message}"))
        }
    }

    /// One round: both queries, merged by `(namespace, pod)`.
    pub fn pod_samples(&self) -> Result<Vec<MetricSample>, String> {
        let cpu = self.query(CPU_QUERY)?;
        let memory = self.query(MEMORY_QUERY)?;
        let rx = self.query(RX_QUERY)?;
        let tx = self.query(TX_QUERY)?;
        Ok(merge_by_pod_net(&cpu, &memory, &rx, &tx))
    }

    /// Range query over the last `end - start` seconds, for one pod's CPU,
    /// memory and network series. Each series is sampled at `step`.
    pub fn pod_history(
        &self,
        namespace: &str,
        pod: &str,
        start: u64,
        end: u64,
        step: u64,
    ) -> Result<PodHistory, String> {
        let cpu = self.query_range(&cpu_history_query(namespace, pod), start, end, step)?;
        let memory = self.query_range(&memory_history_query(namespace, pod), start, end, step)?;
        let rx = self.query_range(&rx_history_query(namespace, pod), start, end, step)?;
        let tx = self.query_range(&tx_history_query(namespace, pod), start, end, step)?;
        Ok(PodHistory {
            cpu: cpu
                .into_iter()
                .map(|(at, cores)| (at, (cores * 1000.0).round() as i64))
                .collect(),
            memory: memory
                .into_iter()
                .map(|(at, bytes)| (at, (bytes / (1024.0 * 1024.0)).round() as i64))
                .collect(),
            rx: rx.into_iter().map(|(at, bps)| (at, bps.round() as i64)).collect(),
            tx: tx.into_iter().map(|(at, bps)| (at, bps.round() as i64)).collect(),
        })
    }

    /// CPU and memory history for one container, used by the container cards
    /// in the Pod drawer. Network columns stay empty.
    pub fn container_history(
        &self,
        namespace: &str,
        pod: &str,
        container: &str,
        start: u64,
        end: u64,
        step: u64,
    ) -> Result<PodHistory, String> {
        let cpu = self.query_range(
            &cpu_container_history_query(namespace, pod, container),
            start,
            end,
            step,
        )?;
        let memory = self.query_range(
            &memory_container_history_query(namespace, pod, container),
            start,
            end,
            step,
        )?;
        Ok(PodHistory {
            cpu: cpu
                .into_iter()
                .map(|(at, cores)| (at, (cores * 1000.0).round() as i64))
                .collect(),
            memory: memory
                .into_iter()
                .map(|(at, bytes)| (at, (bytes / (1024.0 * 1024.0)).round() as i64))
                .collect(),
            rx: Vec::new(),
            tx: Vec::new(),
        })
    }

    /// Node history uses the same cAdvisor pod series as the live provider:
    /// query every pod's series and sum the ones currently scheduled on the
    /// selected node. This keeps the historical lines consistent with the
    /// "nodes summed from pods" live metric instead of presenting node-exporter
    /// data Cairn does not query.
    pub fn node_history(
        &self,
        store: &Store,
        node: &str,
        start: u64,
        end: u64,
        step: u64,
    ) -> Result<PodHistory, String> {
        let cpu = self.query_range_series(CPU_QUERY, start, end, step)?;
        let memory = self.query_range_series(MEMORY_QUERY, start, end, step)?;
        let rx = self.query_range_series(RX_QUERY, start, end, step)?;
        let tx = self.query_range_series(TX_QUERY, start, end, step)?;
        let cpu = sum_node_series(&cpu, store, node);
        let memory = sum_node_series(&memory, store, node);
        let rx = sum_node_series(&rx, store, node);
        let tx = sum_node_series(&tx, store, node);
        Ok(PodHistory {
            cpu: cpu
                .into_iter()
                .map(|(at, cores)| (at, (cores * 1000.0).round() as i64))
                .collect(),
            memory: memory
                .into_iter()
                .map(|(at, bytes)| (at, (bytes / (1024.0 * 1024.0)).round() as i64))
                .collect(),
            rx: rx.into_iter().map(|(at, bps)| (at, bps.round() as i64)).collect(),
            tx: tx.into_iter().map(|(at, bps)| (at, bps.round() as i64)).collect(),
        })
    }

    fn query_range_series(
        &self,
        expression: &str,
        start: u64,
        end: u64,
        step: u64,
    ) -> Result<Vec<RangeSeries>, String> {
        let url = format!("{}/api/v1/query_range", self.base);
        let mut request = self
            .agent
            .get(&url)
            .query("query", expression)
            .query("start", &start.to_string())
            .query("end", &end.to_string())
            .query("step", &step.to_string());
        if let Some(token) = &self.token {
            request = request.set("Authorization", &format!("Bearer {token}"));
        }
        let response = request
            .call()
            .map_err(|error| format!("Prometheus range query failed: {error}"))?;
        let text = response
            .into_string()
            .map_err(|error| format!("Prometheus answered unreadably: {error}"))?;
        let body: Value = serde_json::from_str(&text)
            .map_err(|error| format!("Prometheus answered with invalid JSON: {error}"))?;
        parse_matrix_series(&body)
    }

    fn query_range(
        &self,
        expression: &str,
        start: u64,
        end: u64,
        step: u64,
    ) -> Result<Vec<(u64, f64)>, String> {
        let url = format!("{}/api/v1/query_range", self.base);
        let mut request = self
            .agent
            .get(&url)
            .query("query", expression)
            .query("start", &start.to_string())
            .query("end", &end.to_string())
            .query("step", &step.to_string());
        if let Some(token) = &self.token {
            request = request.set("Authorization", &format!("Bearer {token}"));
        }
        let response = request
            .call()
            .map_err(|error| format!("Prometheus range query failed: {error}"))?;
        let text = response
            .into_string()
            .map_err(|error| format!("Prometheus answered unreadably: {error}"))?;
        let body: Value = serde_json::from_str(&text)
            .map_err(|error| format!("Prometheus answered with invalid JSON: {error}"))?;
        parse_matrix(&body)
    }

    fn query(&self, expression: &str) -> Result<Vec<VectorPoint>, String> {
        let url = format!("{}/api/v1/query", self.base);
        let mut request = self
            .agent
            .get(&url)
            .query("query", expression);
        if let Some(token) = &self.token {
            request = request.set("Authorization", &format!("Bearer {token}"));
        }
        let response = request
            .call()
            .map_err(|error| format!("Prometheus query failed: {error}"))?;
        let text = response
            .into_string()
            .map_err(|error| format!("Prometheus answered unreadably: {error}"))?;
        let body: Value = serde_json::from_str(&text)
            .map_err(|error| format!("Prometheus answered with invalid JSON: {error}"))?;
        parse_vector(&body)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct VectorPoint {
    pub namespace: String,
    pub pod: String,
    pub value: f64,
}

/// One Prometheus service the cluster exposes.
#[derive(Clone, Debug, PartialEq)]
pub struct DiscoveredPrometheus {
    pub namespace: String,
    pub name: String,
    /// Service port to forward. It is the port an operator would use with
    /// `kubectl port-forward`, not the container port.
    pub port: u16,
    /// Why this service was picked, so the UI can say it rather than imply
    /// something was auto-detected without evidence.
    pub evidence: String,
}

/// Scores a service list. Kept separate from the client so it is testable
/// without a cluster: discovery is a naming convention, not a protocol.
pub fn pick_service(services: &[Value]) -> Option<DiscoveredPrometheus> {
    let mut best: Option<(u16, DiscoveredPrometheus)> = None;
    for item in services {
        let metadata = item.get("metadata");
        let name = metadata
            .and_then(|m| m.get("name"))
            .and_then(|n| n.as_str())
            .unwrap_or("");
        let namespace = metadata
            .and_then(|m| m.get("namespace"))
            .and_then(|n| n.as_str())
            .unwrap_or("");
        if name.is_empty() || namespace.is_empty() {
            continue;
        }
        let labels = metadata.and_then(|m| m.get("labels"));
        let label = |key: &str| {
            labels
                .and_then(|labels| labels.get(key))
                .and_then(|value| value.as_str())
                .unwrap_or("")
        };

        let mut score = 0u16;
        let mut evidence = String::new();
        for (candidate, weight) in [
            ("prometheus-k8s", 100u16),
            ("prometheus-operated", 90),
            ("prometheus-server", 80),
            ("prometheus", 70),
        ] {
            if name == candidate {
                score += weight;
                evidence = format!("service name `{candidate}`");
                break;
            }
        }
        if label("app.kubernetes.io/name") == "prometheus" {
            score += 40;
            if evidence.is_empty() {
                evidence = "label app.kubernetes.io/name=prometheus".into();
            }
        }
        if label("app") == "prometheus" && score < 30 {
            score += 30;
            if evidence.is_empty() {
                evidence = "label app=prometheus".into();
            }
        }
        if label("app.kubernetes.io/component") == "prometheus" && score < 20 {
            score += 20;
            if evidence.is_empty() {
                evidence = "label app.kubernetes.io/component=prometheus".into();
            }
        }
        if score == 0 {
            continue;
        }

        let ports = item
            .get("spec")
            .and_then(|spec| spec.get("ports"))
            .and_then(|ports| ports.as_array())
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let Some(port) = pick_port(ports) else {
            continue;
        };
        let candidate = DiscoveredPrometheus {
            namespace: namespace.to_string(),
            name: name.to_string(),
            port,
            evidence,
        };
        match &best {
            Some((best_score, _)) if *best_score >= score => {}
            _ => best = Some((score, candidate)),
        }
    }
    best.map(|(_, service)| service)
}

fn pick_port(ports: &[Value]) -> Option<u16> {
    let mut fallback: Option<u16> = None;
    for port in ports {
        let Some(number) = port
            .get("port")
            .and_then(|value| value.as_u64())
            .and_then(|value| u16::try_from(value).ok())
        else {
            continue;
        };
        let name = port.get("name").and_then(|name| name.as_str()).unwrap_or("");
        if matches!(name, "web" | "http" | "http-web" | "web-http") {
            return Some(number);
        }
        if number == 9090 {
            return Some(number);
        }
        fallback.get_or_insert(number);
    }
    fallback
}

/// Read every Service once and pick the best Prometheus candidate.
pub fn discover(client: &KubeClient) -> Result<DiscoveredPrometheus, String> {
    let services = client
        .list("/api/v1/services")
        .map_err(|error| format!("cannot list services: {error}"))?;
    pick_service(&services).ok_or_else(|| {
        "no Prometheus service found (looked for prometheus-k8s, prometheus-operated, \
         prometheus-server, and app.kubernetes.io/name=prometheus)"
            .to_string()
    })
}

/// A `kubectl port-forward` child that makes a ClusterIP Prometheus reachable
/// from this machine. It owns exactly one process; `Drop` is the inverse.
pub struct LocalForward {
    child: Child,
    stderr: Arc<Mutex<String>>,
    pub local_port: u16,
}

impl LocalForward {
    pub fn start(
        kubeconfig: Option<&str>,
        context: &str,
        namespace: &str,
        service: &str,
        remote_port: u16,
    ) -> Result<LocalForward, String> {
        let local_port = free_local_port()?;
        let mut command = Command::new("kubectl");
        if let Some(kubeconfig) = kubeconfig {
            command.args(["--kubeconfig", kubeconfig]);
        }
        command.args([
            "--context",
            context,
            "-n",
            namespace,
            "port-forward",
            &format!("svc/{service}"),
            &format!("{local_port}:{remote_port}"),
            "--address",
            "127.0.0.1",
        ]);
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
            .map_err(|error| {
                format!("cannot run kubectl: {error} (is it installed and on PATH?)")
            })?;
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
        Ok(LocalForward {
            child,
            stderr,
            local_port,
        })
    }

    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.local_port)
    }

    /// A forward is usable only when the process is alive and the API answers.
    /// Retry until both hold, or return the process' own error.
    pub fn wait_ready(&mut self, client: &PrometheusClient, timeout: Duration) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        let mut last = String::from("forward did not answer");
        while Instant::now() < deadline {
            if let Ok(Some(status)) = self.child.try_wait() {
                let text = self
                    .stderr
                    .lock()
                    .map(|text| text.trim().to_string())
                    .unwrap_or_default();
                return Err(if text.is_empty() {
                    format!("kubectl port-forward exited with {status}")
                } else {
                    format!("kubectl port-forward exited with {status}: {text}")
                });
            }
            match client.probe() {
                Ok(()) => return Ok(()),
                Err(error) => last = error,
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        Err(last)
    }

    pub fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for LocalForward {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn free_local_port() -> Result<u16, String> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|error| format!("cannot reserve a local port: {error}"))?;
    let port = listener
        .local_addr()
        .map(|address| address.port())
        .map_err(|error| format!("cannot read the reserved port: {error}"))?;
    drop(listener);
    Ok(port)
}

/// Four pod series from one range query round.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PodHistory {
    pub cpu: Vec<(u64, i64)>,
    pub memory: Vec<(u64, i64)>,
    pub rx: Vec<(u64, i64)>,
    pub tx: Vec<(u64, i64)>,
}

fn escape_label(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

fn cpu_history_query(namespace: &str, pod: &str) -> String {
    let ns = escape_label(namespace);
    let pod = escape_label(pod);
    format!(
        r#"sum(rate(container_cpu_usage_seconds_total{{namespace="{ns}",pod="{pod}",container!="",container!="POD"}}[1m]))"#
    )
}

fn memory_history_query(namespace: &str, pod: &str) -> String {
    let ns = escape_label(namespace);
    let pod = escape_label(pod);
    format!(
        r#"sum(container_memory_working_set_bytes{{namespace="{ns}",pod="{pod}",container!="",container!="POD"}})"#
    )
}

fn rx_history_query(namespace: &str, pod: &str) -> String {
    let ns = escape_label(namespace);
    let pod = escape_label(pod);
    format!(
        r#"sum(rate(container_network_receive_bytes_total{{namespace="{ns}",pod="{pod}",interface!="lo"}}[1m]))"#
    )
}

fn tx_history_query(namespace: &str, pod: &str) -> String {
    let ns = escape_label(namespace);
    let pod = escape_label(pod);
    format!(
        r#"sum(rate(container_network_transmit_bytes_total{{namespace="{ns}",pod="{pod}",interface!="lo"}}[1m]))"#
    )
}

fn cpu_container_history_query(namespace: &str, pod: &str, container: &str) -> String {
    let ns = escape_label(namespace);
    let pod = escape_label(pod);
    let container = escape_label(container);
    format!(
        r#"sum(rate(container_cpu_usage_seconds_total{{namespace="{ns}",pod="{pod}",container="{container}"}}[1m]))"#
    )
}

fn memory_container_history_query(namespace: &str, pod: &str, container: &str) -> String {
    let ns = escape_label(namespace);
    let pod = escape_label(pod);
    let container = escape_label(container);
    format!(
        r#"sum(container_memory_working_set_bytes{{namespace="{ns}",pod="{pod}",container="{container}"}})"#
    )
}

/// `{"status":"success","data":{"resultType":"matrix","result":[…]}}`
/// One named series returned by a range query. Node history asks for all pod
/// series at once and aggregates only the pods on the selected node.
#[derive(Clone, Debug, PartialEq)]
pub struct RangeSeries {
    pub namespace: String,
    pub pod: String,
    pub points: Vec<(u64, f64)>,
}

fn sum_node_series(series: &[RangeSeries], store: &Store, node: &str) -> Vec<(u64, f64)> {
    let mut totals: BTreeMap<u64, f64> = BTreeMap::new();
    for item in series {
        let on_node = store
            .get_by("Pod", Some(&item.namespace), &item.pod)
            .and_then(|resource| {
                resource
                    .raw
                    .get("spec")
                    .and_then(|spec| spec.get("nodeName"))
                    .and_then(|value| value.as_str())
                    .map(|value| value == node)
            })
            .unwrap_or(false);
        if !on_node {
            continue;
        }
        for (at, value) in &item.points {
            *totals.entry(*at).or_insert(0.0) += *value;
        }
    }
    totals.into_iter().collect()
}

fn matrix_points(item: &Value) -> Vec<(u64, f64)> {
    let Some(values) = item.get("values").and_then(|values| values.as_array()) else {
        return Vec::new();
    };
    let mut points = Vec::with_capacity(values.len());
    for entry in values {
        let Some(pair) = entry.as_array() else { continue };
        let at = pair
            .first()
            .and_then(|value| value.as_f64().or_else(|| value.as_str()?.parse().ok()))
            .unwrap_or(0.0);
        let value = pair
            .get(1)
            .and_then(|value| value.as_str())
            .and_then(|value| value.parse::<f64>().ok());
        if let Some(value) = value {
            points.push((at.max(0.0) as u64, value));
        }
    }
    points
}

/// Parse every labelled pod series from a range query response.
pub fn parse_matrix_series(body: &Value) -> Result<Vec<RangeSeries>, String> {
    if body.get("status").and_then(|s| s.as_str()) != Some("success") {
        let message = body
            .get("error")
            .and_then(|e| e.as_str())
            .unwrap_or("range query rejected");
        return Err(format!("Prometheus: {message}"));
    }
    let result = body
        .get("data")
        .and_then(|data| data.get("result"))
        .and_then(|result| result.as_array())
        .ok_or_else(|| "Prometheus: response has no data.result".to_string())?;
    let mut series = Vec::new();
    for item in result {
        let labels = item.get("metric");
        let namespace = labels
            .and_then(|metric| metric.get("namespace"))
            .and_then(|value| value.as_str())
            .unwrap_or("");
        let pod = labels
            .and_then(|metric| metric.get("pod"))
            .and_then(|value| value.as_str())
            .unwrap_or("");
        if namespace.is_empty() || pod.is_empty() {
            continue;
        }
        let points = matrix_points(item);
        if !points.is_empty() {
            series.push(RangeSeries {
                namespace: namespace.to_string(),
                pod: pod.to_string(),
                points,
            });
        }
    }
    Ok(series)
}

pub fn parse_matrix(body: &Value) -> Result<Vec<(u64, f64)>, String> {
    if body.get("status").and_then(|s| s.as_str()) != Some("success") {
        let message = body
            .get("error")
            .and_then(|e| e.as_str())
            .unwrap_or("range query rejected");
        return Err(format!("Prometheus: {message}"));
    }
    let result = body
        .get("data")
        .and_then(|data| data.get("result"))
        .and_then(|result| result.as_array())
        .ok_or_else(|| "Prometheus: response has no data.result".to_string())?;
    let Some(series) = result.first() else {
        return Ok(Vec::new());
    };
    Ok(matrix_points(series))
}

/// `{"status":"success","data":{"resultType":"vector","result":[…]}}`
pub fn parse_vector(body: &Value) -> Result<Vec<VectorPoint>, String> {
    if body.get("status").and_then(|s| s.as_str()) != Some("success") {
        let message = body
            .get("error")
            .and_then(|e| e.as_str())
            .unwrap_or("query rejected");
        return Err(format!("Prometheus: {message}"));
    }
    let result = body
        .get("data")
        .and_then(|data| data.get("result"))
        .and_then(|result| result.as_array())
        .ok_or_else(|| "Prometheus: response has no data.result".to_string())?;

    let mut points = Vec::new();
    for item in result {
        let labels = item.get("metric");
        let namespace = labels
            .and_then(|metric| metric.get("namespace"))
            .and_then(|value| value.as_str())
            .unwrap_or("");
        let pod = labels
            .and_then(|metric| metric.get("pod"))
            .and_then(|value| value.as_str())
            .unwrap_or("");
        if namespace.is_empty() || pod.is_empty() {
            continue;
        }
        let Some(value) = item
            .get("value")
            .and_then(|value| value.get(1))
            .and_then(|value| value.as_str())
            .and_then(|value| value.parse::<f64>().ok())
        else {
            continue;
        };
        points.push(VectorPoint {
            namespace: namespace.to_string(),
            pod: pod.to_string(),
            value,
        });
    }
    Ok(points)
}

/// Join the CPU and memory vectors. Kept for callers that do not ask for
/// network; the provider uses [`merge_by_pod_net`].
pub fn merge_by_pod(cpu: &[VectorPoint], memory: &[VectorPoint]) -> Vec<MetricSample> {
    merge_by_pod_net(cpu, memory, &[], &[])
}

/// Join CPU, memory, receive and transmit vectors by `(namespace, pod)`.
pub fn merge_by_pod_net(
    cpu: &[VectorPoint],
    memory: &[VectorPoint],
    rx: &[VectorPoint],
    tx: &[VectorPoint],
) -> Vec<MetricSample> {
    let mut merged: BTreeMap<(String, String), (f64, f64, Option<f64>, Option<f64>)> =
        BTreeMap::new();
    for point in cpu {
        merged
            .entry((point.namespace.clone(), point.pod.clone()))
            .or_insert((0.0, 0.0, None, None))
            .0 = point.value;
    }
    for point in memory {
        merged
            .entry((point.namespace.clone(), point.pod.clone()))
            .or_insert((0.0, 0.0, None, None))
            .1 = point.value;
    }
    for point in rx {
        merged
            .entry((point.namespace.clone(), point.pod.clone()))
            .or_insert((0.0, 0.0, None, None))
            .2 = Some(point.value);
    }
    for point in tx {
        merged
            .entry((point.namespace.clone(), point.pod.clone()))
            .or_insert((0.0, 0.0, None, None))
            .3 = Some(point.value);
    }
    merged
        .into_iter()
        .map(|((namespace, pod), (cpu, memory, rx, tx))| MetricSample {
            kind: "Pod",
            namespace: Some(namespace),
            name: pod,
            // Prometheus reports cores and bytes; the store speaks millicores
            // and MiB, like the metrics-server parser does.
            cpu_millis: (cpu * 1000.0).round() as i64,
            memory_mib: (memory / (1024.0 * 1024.0)).round() as i64,
            rx_bps: rx.map(|value| value.round() as i64),
            tx_bps: tx.map(|value| value.round() as i64),
            containers: Vec::new(),
        })
        .collect()
}

/// Sum pod usage onto the node each pod runs on. `node_of` resolves a pod to a
/// node name; the store-backed wrapper is [`node_samples`].
pub fn node_samples_with(
    pods: &[MetricSample],
    node_of: impl Fn(&str, &str) -> Option<String>,
) -> Vec<MetricSample> {
    let mut nodes: BTreeMap<String, (i64, i64, Option<i64>, Option<i64>)> = BTreeMap::new();
    for pod in pods {
        let Some(namespace) = pod.namespace.as_deref() else {
            continue;
        };
        let Some(node) = node_of(namespace, &pod.name) else {
            continue;
        };
        let entry = nodes.entry(node).or_insert((0, 0, None, None));
        entry.0 += pod.cpu_millis;
        entry.1 += pod.memory_mib;
        if let Some(rx) = pod.rx_bps {
            entry.2 = Some(entry.2.unwrap_or(0) + rx);
        }
        if let Some(tx) = pod.tx_bps {
            entry.3 = Some(entry.3.unwrap_or(0) + tx);
        }
    }
    nodes
        .into_iter()
        .map(|(name, (cpu, memory, rx, tx))| MetricSample {
            kind: "Node",
            namespace: None,
            name,
            cpu_millis: cpu,
            memory_mib: memory,
            rx_bps: rx,
            tx_bps: tx,
            containers: Vec::new(),
        })
        .collect()
}

/// The same aggregation, reading each pod's `spec.nodeName` from the store.
pub fn node_samples(store: &Store, pods: &[MetricSample]) -> Vec<MetricSample> {
    node_samples_with(pods, |namespace, pod| {
        store
            .get_by("Pod", Some(namespace), pod)
            .and_then(|resource| {
                resource
                    .raw
                    .get("spec")
                    .and_then(|spec| spec.get("nodeName"))
                    .and_then(|node| node.as_str())
                    .map(str::to_string)
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rate_queries_use_a_one_minute_window() {
        assert!(CPU_QUERY.contains("[1m]"));
        assert!(RX_QUERY.contains("[1m]"));
        assert!(TX_QUERY.contains("[1m]"));
        assert!(!CPU_QUERY.contains("[5m]"));
        assert!(!RX_QUERY.contains("[5m]"));
        assert!(!TX_QUERY.contains("[5m]"));
    }

    #[test]
    fn a_vector_response_becomes_points() {
        let body = json!({
            "status": "success",
            "data": {
                "resultType": "vector",
                "result": [
                    {"metric": {"namespace": "payments", "pod": "ledger-0"}, "value": [1765000000, "0.125"]},
                    {"metric": {"namespace": "payments", "pod": "ledger-1"}, "value": [1765000000, "0.25"]}
                ]
            }
        });
        let points = parse_vector(&body).expect("points");
        assert_eq!(points.len(), 2);
        assert_eq!(points[0].pod, "ledger-0");
        assert!((points[0].value - 0.125).abs() < f64::EPSILON);
    }

    #[test]
    fn an_error_response_is_an_error_not_an_empty_result() {
        let body = json!({"status": "error", "error": "parse error"});
        assert!(parse_vector(&body).is_err());
    }

    #[test]
    fn discovery_prefers_the_operator_service_and_its_web_port() {
        let services = vec![
            json!({
                "metadata": {"name": "kubernetes", "namespace": "default", "labels": {}},
                "spec": {"ports": [{"port": 443, "name": "https"}]}
            }),
            json!({
                "metadata": {"name": "prometheus-k8s", "namespace": "monitoring",
                             "labels": {"app.kubernetes.io/name": "prometheus"}},
                "spec": {"ports": [{"port": 9090, "name": "web"}]}
            }),
            json!({
                "metadata": {"name": "prometheus-operated", "namespace": "monitoring",
                             "labels": {}},
                "spec": {"ports": [{"port": 9090, "name": "web"}]}
            }),
        ];
        let found = pick_service(&services).expect("a candidate");
        assert_eq!(found.name, "prometheus-k8s");
        assert_eq!(found.port, 9090);
        assert_eq!(found.evidence, "service name `prometheus-k8s`");
    }

    #[test]
    fn a_label_only_service_is_still_discovered() {
        let services = vec![json!({
            "metadata": {"name": "metrics-proxy", "namespace": "obs",
                         "labels": {"app.kubernetes.io/name": "prometheus"}},
            "spec": {"ports": [{"port": 8080}]}
        })];
        let found = pick_service(&services).expect("a candidate");
        assert_eq!(found.namespace, "obs");
        assert_eq!(found.port, 8080);
        assert!(found.evidence.contains("app.kubernetes.io/name"));
    }

    #[test]
    fn an_unrelated_service_list_yields_none() {
        let services = vec![json!({
            "metadata": {"name": "metrics-server", "namespace": "kube-system", "labels": {}},
            "spec": {"ports": [{"port": 443}]}
        })];
        assert!(pick_service(&services).is_none());
    }

    #[test]
    fn cpu_and_memory_merge_by_pod_in_store_units() {
        let cpu = vec![VectorPoint {
            namespace: "payments".into(),
            pod: "ledger-0".into(),
            value: 0.125,
        }];
        let memory = vec![VectorPoint {
            namespace: "payments".into(),
            pod: "ledger-0".into(),
            value: 128.0 * 1024.0 * 1024.0,
        }];
        let samples = merge_by_pod(&cpu, &memory);
        assert_eq!(samples.len(), 1);
        assert_eq!(samples[0].cpu_millis, 125);
        assert_eq!(samples[0].memory_mib, 128);
    }

    #[test]
    fn node_usage_is_summed_from_the_pods_on_it() {
        let pods = vec![
            MetricSample {
                kind: "Pod",
                namespace: Some("payments".into()),
                name: "ledger-0".into(),
                cpu_millis: 100,
                memory_mib: 256,
                rx_bps: Some(1_000),
                tx_bps: Some(400),
                containers: Vec::new(),
            },
            MetricSample {
                kind: "Pod",
                namespace: Some("payments".into()),
                name: "ledger-1".into(),
                cpu_millis: 50,
                memory_mib: 128,
                rx_bps: Some(500),
                tx_bps: Some(100),
                containers: Vec::new(),
            },
        ];
        let nodes = node_samples_with(&pods, |_, pod| {
            if pod.starts_with("ledger") {
                Some("worker-1".to_string())
            } else {
                None
            }
        });
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].name, "worker-1");
        assert_eq!(nodes[0].cpu_millis, 150);
        assert_eq!(nodes[0].memory_mib, 384);
        assert_eq!(nodes[0].rx_bps, Some(1_500));
        assert_eq!(nodes[0].tx_bps, Some(500));
    }
    #[test]
    fn a_range_matrix_becomes_timestamped_points() {
        let body = json!({
            "status": "success",
            "data": {"resultType": "matrix", "result": [{
                "metric": {},
                "values": [[1700000000, "0.25"], [1700000030, "0.5"]]
            }]}
        });
        let points = parse_matrix(&body).unwrap();
        assert_eq!(points, vec![(1_700_000_000, 0.25), (1_700_000_030, 0.5)]);
    }

    #[test]
    fn history_queries_filter_one_pod_and_escape_labels() {
        let query = cpu_history_query(r#"team"a"#, "api-0");
        assert!(query.contains(r#"namespace="team\"a""#));
        assert!(query.contains(r#"pod="api-0""#));
        assert!(query.contains("[1m]"));
    }

    #[test]
    fn container_history_filters_the_named_container() {
        let query = cpu_container_history_query("payments", "checkout-4k2m", "app");
        assert!(query.contains(r#"namespace="payments""#));
        assert!(query.contains(r#"pod="checkout-4k2m""#));
        assert!(query.contains(r#"container="app""#));
        let memory = memory_container_history_query("payments", "checkout-4k2m", "app");
        assert!(memory.contains("container_memory_working_set_bytes"));
        assert!(memory.contains(r#"container="app""#));
    }


    #[test]
    fn matrix_series_keeps_each_pod_with_its_labels() {
        let body = json!({
            "status": "success",
            "data": {"resultType": "matrix", "result": [
                {"metric": {"namespace": "payments", "pod": "ledger-0"},
                 "values": [[1700000000, "1.5"], [1700000030, "2.5"]]},
                {"metric": {"namespace": "platform", "pod": "gateway-0", "container": "app"},
                 "values": [[1700000000, "3.0"]]},
                {"metric": {"namespace": "payments"},
                 "values": [[1700000000, "9.0"]]}
            ]}
        });
        let series = parse_matrix_series(&body).unwrap();
        assert_eq!(series.len(), 2);
        assert_eq!(series[0].namespace, "payments");
        assert_eq!(series[0].pod, "ledger-0");
        assert_eq!(series[0].points, vec![(1700000000, 1.5), (1700000030, 2.5)]);
        assert_eq!(series[1].pod, "gateway-0");
    }

    #[test]
    fn node_series_sums_only_pods_scheduled_on_that_node() {
        let store = Store::new();
        for (name, node) in [("ledger-0", "worker-1"), ("api-0", "worker-1"), ("cache-0", "worker-2")] {
            let raw = json!({
                "apiVersion": "v1",
                "kind": "Pod",
                "metadata": {"name": name, "namespace": "default", "uid": format!("uid-{name}")},
                "spec": {"nodeName": node}
            });
            store.upsert(crate::object::Resource::parse("Pod", raw).unwrap());
        }
        let series = vec![
            RangeSeries {
                namespace: "default".into(),
                pod: "ledger-0".into(),
                points: vec![(100, 1.0), (130, 2.0)],
            },
            RangeSeries {
                namespace: "default".into(),
                pod: "api-0".into(),
                points: vec![(100, 0.5), (130, 1.5)],
            },
            RangeSeries {
                namespace: "default".into(),
                pod: "cache-0".into(),
                points: vec![(100, 50.0)],
            },
        ];
        let summed = sum_node_series(&series, &store, "worker-1");
        assert_eq!(summed, vec![(100, 1.5), (130, 3.5)]);
        assert!(sum_node_series(&series, &store, "worker-9").is_empty());
    }

}
