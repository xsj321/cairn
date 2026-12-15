//! Kubernetes objects, as the IDE sees them.
//!
//! Cairn deliberately keeps objects as JSON rather than generated types: an IDE
//! must render custom resources it has never heard of, and a `serde_json::Value`
//! is exactly the shape the API server returns. Typed access is provided by the
//! path helpers below, which also let the table model stay declarative.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

/// Decode one value of a Secret's `data` map for display. The API stores these
/// base64-encoded; a payload that is not valid UTF-8 has no text form, so the
/// caller falls back to showing its size instead of guessing an encoding.
pub fn decode_secret(value: &str) -> Option<String> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(value.trim())
        .ok()?;
    String::from_utf8(bytes).ok()
}

/// Read a dotted path out of a JSON document.
pub fn jstr<'a>(v: &'a Value, path: &str) -> Option<&'a str> {
    path_get(v, path).and_then(|v| v.as_str())
}

pub fn jint(v: &Value, path: &str) -> Option<i64> {
    let v = path_get(v, path)?;
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

pub fn jbool(v: &Value, path: &str) -> Option<bool> {
    path_get(v, path).and_then(|v| v.as_bool())
}

pub fn jarr<'a>(v: &'a Value, path: &str) -> &'a [Value] {
    match path_get(v, path) {
        Some(Value::Array(a)) => a,
        _ => &[],
    }
}

pub fn path_get<'a>(v: &'a Value, path: &str) -> Option<&'a Value> {
    let mut cursor = v;
    for segment in path.split('.') {
        if segment.is_empty() {
            continue;
        }
        cursor = match cursor {
            Value::Object(map) => map.get(segment)?,
            Value::Array(items) => items.get(segment.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(cursor)
}

/// Parse an RFC3339 timestamp into seconds since the epoch.
///
/// Deliberately dependency-free: the only timestamps the IDE handles are the
/// `creationTimestamp` fields the API server emits.
pub fn parse_rfc3339(s: &str) -> Option<i64> {
    let bytes = s.as_bytes();
    if bytes.len() < 19 {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: i64 = s.get(5..7)?.parse().ok()?;
    let day: i64 = s.get(8..10)?.parse().ok()?;
    let hour: i64 = s.get(11..13)?.parse().ok()?;
    let minute: i64 = s.get(14..16)?.parse().ok()?;
    let second: i64 = s.get(17..19)?.parse().ok()?;
    let days = days_from_civil(year, month, day);
    Some(days * 86_400 + hour * 3600 + minute * 60 + second)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// `3d`, `4h`, `12m`, `8s` — the age column every kubectl user reads.
/// A timestamp in the format the Kubernetes API uses.
pub fn rfc3339(seconds: i64) -> String {
    let days = seconds.div_euclid(86_400);
    let secs = seconds.rem_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

pub fn rfc3339_now() -> String {
    rfc3339(now_secs())
}

pub fn format_age(seconds: i64) -> String {
    let s = seconds.max(0);
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m", s / 60)
    } else if s < 86_400 {
        format!("{}h", s / 3600)
    } else if s < 86_400 * 365 {
        format!("{}d", s / 86_400)
    } else {
        format!("{}y", s / (86_400 * 365))
    }
}

pub fn format_cpu(millis: i64) -> String {
    if millis >= 1000 {
        format!("{:.2}", millis as f64 / 1000.0)
    } else {
        format!("{millis}m")
    }
}

pub fn format_mem(mib: i64) -> String {
    if mib >= 1024 {
        format!("{:.1} GiB", mib as f64 / 1024.0)
    } else {
        format!("{mib} MiB")
    }
}

/// CPU usage in the table. Sub-core values stay in millicores, while values
/// above one core use cores with trailing zeros trimmed so `1500m` reads as
/// `1.5 cores` instead of an unreadable four-digit millicore count.
pub fn format_cpu_usage(millis: i64) -> String {
    if millis >= 1000 {
        let cores = millis as f64 / 1000.0;
        let text = format!("{cores:.2}");
        let text = text.trim_end_matches('0').trim_end_matches('.');
        format!("{text} cores")
    } else {
        format!("{millis}m")
    }
}

/// Table cells distinguish "not measured" from a real zero.
fn format_cpu_cell(v: &Value) -> String {
    jint(v, "metrics.cpu_millis")
        .map(format_cpu_usage)
        .unwrap_or_else(|| "—".into())
}

fn format_mem_cell(v: &Value) -> String {
    jint(v, "metrics.memory_mib")
        .map(format_mem)
        .unwrap_or_else(|| "—".into())
}

/// Sum of memory limits declared by the pod's containers, when every container
/// that declares one uses a parseable quantity.
fn pod_memory_limit_mib(v: &Value) -> Option<i64> {
    let mut total = 0i64;
    for container in jarr(v, "spec.containers") {
        let Some(raw) = path_get(container, "resources.limits.memory").and_then(|value| value.as_str())
        else {
            continue;
        };
        total += crate::metrics::parse_memory_mib(raw)?;
    }
    (total > 0).then_some(total)
}

fn pod_memory_cell(v: &Value) -> String {
    let Some(usage) = jint(v, "metrics.memory_mib") else {
        return "—".into();
    };
    match pod_memory_limit_mib(v) {
        Some(limit) => {
            let percent = (usage as f64 / limit as f64 * 100.0).round() as i64;
            format!("{} / {} ({percent}%)", format_mem(usage), format_mem(limit))
        }
        None => format_mem(usage),
    }
}

fn net_rx(v: &Value) -> String {
    jint(v, "metrics.network_rx_bps")
        .map(format_rate)
        .unwrap_or_else(|| "—".into())
}

fn net_tx(v: &Value) -> String {
    jint(v, "metrics.network_tx_bps")
        .map(format_rate)
        .unwrap_or_else(|| "—".into())
}

/// Bytes per second, in the largest unit that stays readable.
pub fn format_rate(bytes_per_sec: i64) -> String {
    let b = bytes_per_sec.max(0) as f64;
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    if b >= GIB {
        format!("{:.2} GiB/s", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MiB/s", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB/s", b / KIB)
    } else {
        format!("{:.0} B/s", b)
    }
}

/// `status.capacity.cpu` is a quantity string on a real node, while the
/// simulator writes normalized `*_millis`. Read both, so cluster percentages
/// are not silently 0 on live clusters.
pub fn node_cpu_capacity_millis(v: &Value) -> i64 {
    jint(v, "status.capacity.cpu_millis").unwrap_or_else(|| {
        jstr(v, "status.capacity.cpu")
            .and_then(crate::metrics::parse_cpu_millis)
            .unwrap_or(0)
    })
}

pub fn node_memory_capacity_mib(v: &Value) -> i64 {
    jint(v, "status.capacity.memory_mib").unwrap_or_else(|| {
        jstr(v, "status.capacity.memory")
            .and_then(crate::metrics::parse_memory_mib)
            .unwrap_or(0)
    })
}

/// A rendered cell of a resource table.
#[derive(Clone, Copy)]
pub struct Column {
    pub title: &'static str,
    pub width: f32,
    pub get: fn(&Value) -> String,
    /// Optional numeric sort key; falls back to lexicographic order.
    pub sort_key: Option<fn(&Value) -> i64>,
}

impl Column {
    pub const fn text(title: &'static str, width: f32, get: fn(&Value) -> String) -> Column {
        Column {
            title,
            width,
            get,
            sort_key: None,
        }
    }

    pub const fn numeric(
        title: &'static str,
        width: f32,
        get: fn(&Value) -> String,
        sort_key: fn(&Value) -> i64,
    ) -> Column {
        Column {
            title,
            width,
            get,
            sort_key: Some(sort_key),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Category {
    Workloads,
    Config,
    Network,
    Storage,
    Access,
    Cluster,
    Custom,
}

impl Category {
    pub fn label(&self) -> &'static str {
        match self {
            Category::Workloads => "Workloads",
            Category::Config => "Configuration",
            Category::Network => "Network",
            Category::Storage => "Storage",
            Category::Access => "Access Control",
            Category::Cluster => "Cluster",
            Category::Custom => "Custom Resources",
        }
    }
}

pub struct KindInfo {
    pub kind: &'static str,
    pub api: &'static str,
    pub namespaced: bool,
    pub category: Category,
    pub columns: &'static [Column],
    /// A short description shown in the catalog.
    pub summary: &'static str,
}

fn name(v: &Value) -> String {
    jstr(v, "metadata.name").unwrap_or_default().to_string()
}

fn namespace(v: &Value) -> String {
    jstr(v, "metadata.namespace").unwrap_or("—").to_string()
}

fn age(v: &Value) -> String {
    let created = jstr(v, "metadata.creationTimestamp")
        .and_then(parse_rfc3339)
        .unwrap_or_else(now_secs);
    format_age(now_secs() - created)
}

fn created_key(v: &Value) -> i64 {
    jstr(v, "metadata.creationTimestamp")
        .and_then(parse_rfc3339)
        .unwrap_or(0)
}

fn pod_ready(v: &Value) -> String {
    let statuses = jarr(v, "status.containerStatuses");
    let total = jarr(v, "spec.containers").len().max(statuses.len());
    let ready = statuses
        .iter()
        .filter(|c| jbool(c, "ready").unwrap_or(false))
        .count();
    let percent = if total == 0 {
        0
    } else {
        (ready as f64 / total as f64 * 100.0).round() as i64
    };
    format!("{ready}/{total} · {percent}%")
}

pub fn pod_restart_count(v: &Value) -> i64 {
    pod_restarts(v)
}

fn pod_restarts(v: &Value) -> i64 {
    jarr(v, "status.containerStatuses")
        .iter()
        .filter_map(|c| jint(c, "restartCount"))
        .sum()
}

fn pod_status(v: &Value) -> String {
    let phase = jstr(v, "status.phase").unwrap_or("Unknown");
    for c in jarr(v, "status.containerStatuses") {
        if let Some(waiting) = path_get(c, "state.waiting.reason").and_then(|r| r.as_str()) {
            return waiting.to_string();
        }
    }
    if phase == "Running" {
        if let Some(false) = jbool(v, "status.conditions.0.ready") {
            return "NotReady".into();
        }
    }
    phase.to_string()
}

fn pod_cpu(v: &Value) -> i64 {
    jint(v, "metrics.cpu_millis").unwrap_or(0)
}

fn pod_mem(v: &Value) -> i64 {
    jint(v, "metrics.memory_mib").unwrap_or(0)
}

/// Container ports, as `80/TCP,9090/TCP`. Port names are not shown: the number
/// and protocol are what an operator reaches the pod on.
fn pod_ports(v: &Value) -> String {
    let mut ports: Vec<String> = Vec::new();
    for container in jarr(v, "spec.containers") {
        for port in jarr(container, "ports") {
            let number = jint(port, "containerPort").unwrap_or(0);
            if number == 0 {
                continue;
            }
            let protocol = jstr(port, "protocol").unwrap_or("TCP");
            let entry = format!("{number}/{protocol}");
            if !ports.contains(&entry) {
                ports.push(entry);
            }
        }
    }
    if ports.is_empty() {
        "—".into()
    } else {
        format!("{} · {}", ports.len(), ports.join(", "))
    }
}

/// The Ingress class: the field first, then the annotation that predates it.
fn ingress_class(v: &Value) -> String {
    if let Some(class) = jstr(v, "spec.ingressClassName") {
        return class.to_string();
    }
    v.get("metadata")
        .and_then(|meta| meta.get("annotations"))
        .and_then(|annotations| annotations.get("kubernetes.io/ingress.class"))
        .and_then(|class| class.as_str())
        .unwrap_or("—")
        .to_string()
}

fn ingress_hosts(v: &Value) -> String {
    let hosts: Vec<String> = jarr(v, "spec.rules")
        .iter()
        .filter_map(|rule| jstr(rule, "host").map(str::to_string))
        .collect();
    if hosts.is_empty() {
        "—".into()
    } else {
        hosts.join(", ")
    }
}

fn ingress_address(v: &Value) -> String {
    let addresses: Vec<String> = jarr(v, "status.loadBalancer.ingress")
        .iter()
        .filter_map(|entry| {
            jstr(entry, "ip")
                .or_else(|| jstr(entry, "hostname"))
                .map(str::to_string)
        })
        .collect();
    if addresses.is_empty() {
        "—".into()
    } else {
        addresses.join(", ")
    }
}

fn endpoint_addresses(v: &Value) -> String {
    jarr(v, "endpoints")
        .iter()
        .map(|endpoint| jarr(endpoint, "addresses").len())
        .sum::<usize>()
        .to_string()
}

fn endpoint_ports(v: &Value) -> String {
    let mut ports: Vec<String> = jarr(v, "ports")
        .iter()
        .filter_map(|port| {
            let number = jint(port, "port").map(|p| p.to_string());
            let name = jstr(port, "name").filter(|n| !n.is_empty()).map(str::to_string);
            match (name, number) {
                (Some(name), Some(number)) => Some(format!("{name}:{number}")),
                (None, Some(number)) => Some(number),
                _ => None,
            }
        })
        .collect();
    ports.sort();
    ports.dedup();
    if ports.is_empty() {
        "—".into()
    } else {
        ports.join(", ")
    }
}

fn pod_node(v: &Value) -> String {
    jstr(v, "spec.nodeName").unwrap_or("—").to_string()
}

fn deployment_ready(v: &Value) -> String {
    let ready = jint(v, "status.readyReplicas").unwrap_or(0);
    let desired = jint(v, "spec.replicas").unwrap_or(0);
    format!("{ready}/{desired}")
}

fn svc_type(v: &Value) -> String {
    jstr(v, "spec.type").unwrap_or("ClusterIP").to_string()
}

fn svc_ports(v: &Value) -> String {
    let ports: Vec<String> = jarr(v, "spec.ports")
        .iter()
        .map(|p| {
            let port = jint(p, "port").unwrap_or(0);
            let node = jint(p, "nodePort");
            match node {
                Some(np) => format!("{port}:{np}"),
                None => format!("{port}"),
            }
        })
        .collect();
    if ports.is_empty() {
        "—".into()
    } else {
        ports.join(", ")
    }
}

fn node_status(v: &Value) -> String {
    let ready = jarr(v, "status.conditions")
        .iter()
        .find(|c| jstr(c, "type") == Some("Ready"))
        .and_then(|c| jstr(c, "status"));
    match ready {
        Some("True") => "Ready".into(),
        Some(_) => "NotReady".into(),
        None => "Unknown".into(),
    }
}

fn node_roles(v: &Value) -> String {
    let mut roles: Vec<String> = v
        .get("metadata")
        .and_then(|m| m.get("labels"))
        .and_then(|l| l.as_object())
        .map(|labels| {
            labels
                .keys()
                .filter_map(|k| {
                    k.strip_prefix("node-role.kubernetes.io/")
                        .filter(|r| !r.is_empty())
                        .map(|r| r.to_string())
                })
                .collect()
        })
        .unwrap_or_default();
    roles.sort();
    if roles.is_empty() {
        "<none>".into()
    } else {
        roles.join(",")
    }
}

/// A Job's outcome, from the counts the controller keeps for it.
fn job_status(v: &Value) -> String {
    let active = jint(v, "status.active").unwrap_or(0);
    let succeeded = jint(v, "status.succeeded").unwrap_or(0);
    let failed = jint(v, "status.failed").unwrap_or(0);
    if active > 0 {
        "Running".into()
    } else if failed > 0 && succeeded == 0 {
        "Failed".into()
    } else if succeeded > 0 {
        "Complete".into()
    } else {
        "Pending".into()
    }
}

fn cronjob_status(v: &Value) -> String {
    if jbool(v, "spec.suspend").unwrap_or(false) {
        "Suspended".into()
    } else if !jarr(v, "status.active").is_empty() {
        "Running".into()
    } else {
        "Scheduled".into()
    }
}

fn simple_status(v: &Value) -> String {    for path in [
        "status.phase",
        "status.reason",
        "status.conditions.0.reason",
        "status.conditions.0.type",
    ] {
        if let Some(s) = jstr(v, path) {
            return s.to_string();
        }
    }
    "—".into()
}

fn int_field(v: &Value, path: &str) -> String {
    jint(v, path).map(|n| n.to_string()).unwrap_or_else(|| "—".into())
}

static POD_COLUMNS: &[Column] = &[
    Column::text("Name", 220.0, name),
    Column::text("Namespace", 120.0, namespace),
    Column::text("Ready", 110.0, pod_ready),
    Column::text("Status", 130.0, pod_status),
    Column::numeric("Restarts", 72.0, |v| pod_restarts(v).to_string(), pod_restarts),
    Column::numeric("CPU", 96.0, format_cpu_cell, pod_cpu),
    Column::numeric("Memory", 180.0, pod_memory_cell, pod_mem),
    Column::numeric("Net In", 92.0, net_rx, |v| {
        jint(v, "metrics.network_rx_bps").unwrap_or(0)
    }),
    Column::numeric("Net Out", 92.0, net_tx, |v| {
        jint(v, "metrics.network_tx_bps").unwrap_or(0)
    }),
    Column::text("Ports", 160.0, pod_ports),
    Column::text("Node", 128.0, pod_node),
    Column::numeric("Age", 60.0, age, |v| -created_key(v)),
];

static DEPLOYMENT_COLUMNS: &[Column] = &[
    Column::text("Name", 220.0, name),
    Column::text("Namespace", 120.0, namespace),
    Column::text("Ready", 80.0, deployment_ready),
    Column::numeric("Up-to-date", 84.0, |v| {
        int_field(v, "status.updatedReplicas")
    }, |v| jint(v, "status.updatedReplicas").unwrap_or(0)),
    Column::numeric("Available", 84.0, |v| {
        int_field(v, "status.availableReplicas")
    }, |v| jint(v, "status.availableReplicas").unwrap_or(0)),
    Column::text("Image", 200.0, |v| {
        jstr(v, "spec.template.spec.containers.0.image")
            .unwrap_or("—")
            .to_string()
    }),
    Column::numeric("Age", 60.0, age, |v| -created_key(v)),
];

static INGRESS_COLUMNS: &[Column] = &[
    Column::text("Name", 260.0, name),
    Column::text("Namespace", 120.0, namespace),
    Column::text("Class", 140.0, ingress_class),
    Column::text("Hosts", 220.0, ingress_hosts),
    Column::text("Address", 180.0, ingress_address),
    Column::numeric("Age", 60.0, age, |v| -created_key(v)),
];

static DAEMONSET_COLUMNS: &[Column] = &[
    Column::text("Name", 220.0, name),
    Column::text("Namespace", 120.0, namespace),
    Column::text("Ready", 80.0, |v| {
        let ready = jint(v, "status.numberReady").unwrap_or(0);
        let desired = jint(v, "status.desiredNumberScheduled").unwrap_or(0);
        format!("{ready}/{desired}")
    }),
    Column::numeric("Up-to-date", 84.0, |v| {
        int_field(v, "status.updatedNumberScheduled")
    }, |v| jint(v, "status.updatedNumberScheduled").unwrap_or(0)),
    Column::numeric("Available", 84.0, |v| {
        int_field(v, "status.numberAvailable")
    }, |v| jint(v, "status.numberAvailable").unwrap_or(0)),
    Column::text("Image", 200.0, |v| {
        jstr(v, "spec.template.spec.containers.0.image")
            .unwrap_or("—")
            .to_string()
    }),
    Column::numeric("Age", 60.0, age, |v| -created_key(v)),
];

static SERVICE_COLUMNS: &[Column] = &[
    Column::text("Name", 220.0, name),
    Column::text("Namespace", 120.0, namespace),
    Column::text("Type", 100.0, svc_type),
    Column::text("Cluster IP", 120.0, |v| {
        jstr(v, "spec.clusterIP").unwrap_or("—").to_string()
    }),
    Column::text("Ports", 110.0, svc_ports),
    Column::numeric("Age", 60.0, age, |v| -created_key(v)),
];

static NODE_COLUMNS: &[Column] = &[
    Column::text("Name", 240.0, name),
    Column::text("Status", 100.0, node_status),
    Column::text("Roles", 120.0, node_roles),
    Column::text("Version", 120.0, |v| {
        jstr(v, "status.nodeInfo.kubeletVersion")
            .unwrap_or("—")
            .to_string()
    }),
    Column::text("Kernel", 130.0, |v| {
        jstr(v, "status.nodeInfo.kernelVersion")
            .unwrap_or("—")
            .to_string()
    }),
    Column::numeric("CPU", 72.0, format_cpu_cell, pod_cpu),
    Column::numeric("Memory", 84.0, format_mem_cell, pod_mem),
    Column::numeric("Net In", 92.0, net_rx, |v| {
        jint(v, "metrics.network_rx_bps").unwrap_or(0)
    }),
    Column::numeric("Net Out", 92.0, net_tx, |v| {
        jint(v, "metrics.network_tx_bps").unwrap_or(0)
    }),
    Column::numeric("Age", 60.0, age, |v| -created_key(v)),
];

static EVENT_COLUMNS: &[Column] = &[
    Column::text("Type", 90.0, |v| {
        jstr(v, "type").unwrap_or("Normal").to_string()
    }),
    Column::text("Reason", 130.0, |v| {
        jstr(v, "reason").unwrap_or("—").to_string()
    }),
    Column::text("Object", 180.0, |v| {
        let kind = jstr(v, "involvedObject.kind").unwrap_or("");
        let name = jstr(v, "involvedObject.name").unwrap_or("");
        format!("{kind}/{name}")
    }),
    Column::text("Message", 380.0, |v| {
        jstr(v, "message").unwrap_or("").to_string()
    }),
    Column::numeric("Age", 60.0, |v| {
        let last = jstr(v, "lastTimestamp")
            .or_else(|| jstr(v, "eventTime"))
            .and_then(parse_rfc3339)
            .unwrap_or_else(now_secs);
        format_age(now_secs() - last)
    }, |v| {
        jstr(v, "lastTimestamp")
            .and_then(parse_rfc3339)
            .unwrap_or(0)
    }),
];

static CONFIG_COLUMNS: &[Column] = &[
    Column::text("Name", 300.0, name),
    Column::text("Namespace", 120.0, namespace),
    Column::numeric("Keys", 56.0, |v| {
        v.get("data")
            .and_then(|d| d.as_object())
            .map(|m| m.len().to_string())
            .unwrap_or_else(|| "0".into())
    }, |v| {
        v.get("data")
            .and_then(|d| d.as_object())
            .map(|m| m.len() as i64)
            .unwrap_or(0)
    }),
    Column::text("Type", 160.0, |v| {
        jstr(v, "type").unwrap_or("Opaque").to_string()
    }),
    Column::numeric("Age", 60.0, age, |v| -created_key(v)),
];

static PVC_COLUMNS: &[Column] = &[
    Column::text("Name", 220.0, name),
    Column::text("Namespace", 120.0, namespace),
    Column::text("Status", 110.0, simple_status),
    Column::text("Capacity", 90.0, |v| {
        jstr(v, "status.capacity.storage").unwrap_or("—").to_string()
    }),
    Column::text("Class", 110.0, |v| {
        jstr(v, "spec.storageClassName").unwrap_or("—").to_string()
    }),
    Column::numeric("Age", 60.0, age, |v| -created_key(v)),
];

static GENERIC_COLUMNS: &[Column] = &[
    Column::text("Name", 300.0, name),
    Column::text("Namespace", 120.0, namespace),
    Column::numeric("Age", 60.0, age, |v| -created_key(v)),
];

static ENDPOINTSLICE_COLUMNS: &[Column] = &[
    Column::text("Name", 260.0, name),
    Column::text("Namespace", 120.0, namespace),
    Column::numeric("Addresses", 96.0, endpoint_addresses, |v| {
        jarr(v, "endpoints")
            .iter()
            .map(|e| jarr(e, "addresses").len() as i64)
            .sum()
    }),
    Column::text("Ports", 160.0, endpoint_ports),
    Column::numeric("Age", 60.0, age, |v| -created_key(v)),
];

static STORAGECLASS_COLUMNS: &[Column] = &[
    Column::text("Name", 240.0, name),
    Column::text("Provisioner", 240.0, |v| {
        jstr(v, "provisioner").unwrap_or("—").to_string()
    }),
    Column::text("Reclaim Policy", 130.0, |v| {
        jstr(v, "reclaimPolicy").unwrap_or("Delete").to_string()
    }),
    Column::text("Volume Binding Mode", 160.0, |v| {
        jstr(v, "volumeBindingMode").unwrap_or("Immediate").to_string()
    }),
    Column::numeric("Age", 60.0, age, |v| -created_key(v)),
];

static SERVICE_ACCOUNT_COLUMNS: &[Column] = &[
    Column::text("Name", 280.0, name),
    Column::text("Namespace", 120.0, namespace),
    Column::numeric("Secrets", 72.0, |v| {
        jarr(v, "secrets").len().to_string()
    }, |v| jarr(v, "secrets").len() as i64),
    Column::numeric("Age", 60.0, age, |v| -created_key(v)),
];

static ROLE_COLUMNS: &[Column] = &[
    Column::text("Name", 260.0, name),
    Column::text("Namespace", 120.0, namespace),
    Column::numeric("Rules", 72.0, |v| {
        jarr(v, "rules").len().to_string()
    }, |v| jarr(v, "rules").len() as i64),
    Column::numeric("Age", 60.0, age, |v| -created_key(v)),
];

static ROLE_BINDING_COLUMNS: &[Column] = &[
    Column::text("Name", 260.0, name),
    Column::text("Namespace", 120.0, namespace),
    Column::text("Role", 220.0, |v| {
        let kind = jstr(v, "roleRef.kind").unwrap_or("");
        let name = jstr(v, "roleRef.name").unwrap_or("");
        if kind.is_empty() {
            name.to_string()
        } else {
            format!("{kind}/{name}")
        }
    }),
    Column::numeric("Subjects", 72.0, |v| {
        jarr(v, "subjects").len().to_string()
    }, |v| jarr(v, "subjects").len() as i64),
    Column::numeric("Age", 60.0, age, |v| -created_key(v)),
];

static HPA_COLUMNS: &[Column] = &[
    Column::text("Name", 220.0, name),
    Column::text("Namespace", 120.0, namespace),
    Column::text("Reference", 200.0, |v| {
        let kind = jstr(v, "spec.scaleTargetRef.kind").unwrap_or("");
        let name = jstr(v, "spec.scaleTargetRef.name").unwrap_or("");
        if kind.is_empty() {
            "—".into()
        } else {
            format!("{kind}/{name}")
        }
    }),
    Column::numeric("Current", 72.0, |v| {
        int_field(v, "status.currentReplicas")
    }, |v| jint(v, "status.currentReplicas").unwrap_or(0)),
    Column::numeric("Min", 56.0, |v| jint(v, "spec.minReplicas").unwrap_or(1).to_string(),
        |v| jint(v, "spec.minReplicas").unwrap_or(1)),
    Column::numeric("Max", 56.0, |v| int_field(v, "spec.maxReplicas"),
        |v| jint(v, "spec.maxReplicas").unwrap_or(0)),
    Column::numeric("Age", 60.0, age, |v| -created_key(v)),
];

static NAMESPACE_COLUMNS: &[Column] = &[
    Column::text("Name", 280.0, name),
    Column::text("Status", 100.0, simple_status),
    Column::numeric("Age", 60.0, age, |v| -created_key(v)),
];

static PV_COLUMNS: &[Column] = &[
    Column::text("Name", 240.0, name),
    Column::text("Status", 100.0, simple_status),
    Column::text("Capacity", 90.0, |v| {
        jstr(v, "spec.capacity.storage").unwrap_or("—").to_string()
    }),
    Column::text("Reclaim Policy", 120.0, |v| {
        jstr(v, "spec.persistentVolumeReclaimPolicy")
            .unwrap_or("—")
            .to_string()
    }),
    Column::text("Claim", 180.0, |v| {
        let name = jstr(v, "spec.claimRef.name").unwrap_or("");
        let ns = jstr(v, "spec.claimRef.namespace").unwrap_or("");
        if name.is_empty() {
            "—".into()
        } else if ns.is_empty() {
            name.to_string()
        } else {
            format!("{ns}/{name}")
        }
    }),
    Column::text("Class", 140.0, |v| {
        jstr(v, "spec.storageClassName").unwrap_or("—").to_string()
    }),
    Column::numeric("Age", 60.0, age, |v| -created_key(v)),
];

/// A Job's status is its completion counts, not a `status.phase` it never has.
static JOB_COLUMNS: &[Column] = &[
    Column::text("Name", 260.0, name),
    Column::text("Namespace", 120.0, namespace),
    Column::text("Status", 100.0, job_status),
    Column::text("Completions", 100.0, |v| {
        let done = jint(v, "status.succeeded").unwrap_or(0);
        match jint(v, "spec.completions") {
            Some(total) => format!("{done}/{total}"),
            None => done.to_string(),
        }
    }),
    Column::numeric("Age", 60.0, age, |v| -created_key(v)),
];

/// A CronJob has no run of its own; what matters is when it runs and whether it
/// is paused.
static CRONJOB_COLUMNS: &[Column] = &[
    Column::text("Name", 240.0, name),
    Column::text("Namespace", 120.0, namespace),
    Column::text("Schedule", 120.0, |v| {
        jstr(v, "spec.schedule").unwrap_or("—").to_string()
    }),
    Column::text("Status", 90.0, cronjob_status),
    Column::text("Last schedule", 120.0, |v| {
        jstr(v, "status.lastScheduleTime")
            .and_then(parse_rfc3339)
            .map(|at| format!("{} ago", format_age(now_secs() - at)))
            .unwrap_or_else(|| "—".to_string())
    }),
    Column::numeric("Age", 60.0, age, |v| -created_key(v)),
];

/// The kinds Cairn ships first-class support for. Anything else is rendered
/// through the generic columns — an IDE must not need a release to show a CRD.
pub static KINDS: &[KindInfo] = &[
    KindInfo {
        kind: "Pod",
        api: "v1",
        namespaced: true,
        category: Category::Workloads,
        columns: POD_COLUMNS,
        summary: "The smallest deployable unit of computing",
    },
    KindInfo {
        kind: "Deployment",
        api: "apps/v1",
        namespaced: true,
        category: Category::Workloads,
        columns: DEPLOYMENT_COLUMNS,
        summary: "Declarative rollout of replicated pods",
    },
    KindInfo {
        kind: "StatefulSet",
        api: "apps/v1",
        namespaced: true,
        category: Category::Workloads,
        columns: DEPLOYMENT_COLUMNS,
        summary: "Pods with stable identity and storage",
    },
    KindInfo {
        kind: "DaemonSet",
        api: "apps/v1",
        namespaced: true,
        category: Category::Workloads,
        columns: DAEMONSET_COLUMNS,
        summary: "One pod per node, for node-level agents",
    },
    KindInfo {
        kind: "ReplicaSet",
        api: "apps/v1",
        namespaced: true,
        category: Category::Workloads,
        columns: DEPLOYMENT_COLUMNS,
        summary: "The pods a deployment currently owns",
    },
    KindInfo {
        kind: "Job",
        api: "batch/v1",
        namespaced: true,
        category: Category::Workloads,
        columns: JOB_COLUMNS,
        summary: "Run to completion",
    },
    KindInfo {
        kind: "CronJob",
        api: "batch/v1",
        namespaced: true,
        category: Category::Workloads,
        columns: CRONJOB_COLUMNS,
        summary: "Jobs on a schedule",
    },
    KindInfo {
        kind: "Service",
        api: "v1",
        namespaced: true,
        category: Category::Network,
        columns: SERVICE_COLUMNS,
        summary: "A stable virtual IP for a set of pods",
    },
    KindInfo {
        kind: "Ingress",
        api: "networking.k8s.io/v1",
        namespaced: true,
        category: Category::Network,
        columns: INGRESS_COLUMNS,
        summary: "HTTP routing into the cluster",
    },
    KindInfo {
        kind: "EndpointSlice",
        api: "discovery.k8s.io/v1",
        namespaced: true,
        category: Category::Network,
        columns: ENDPOINTSLICE_COLUMNS,
        summary: "The addresses behind a service",
    },
    KindInfo {
        kind: "ConfigMap",
        api: "v1",
        namespaced: true,
        category: Category::Config,
        columns: CONFIG_COLUMNS,
        summary: "Non-confidential configuration",
    },
    KindInfo {
        kind: "Secret",
        api: "v1",
        namespaced: true,
        category: Category::Config,
        columns: CONFIG_COLUMNS,
        summary: "Credentials and other sensitive data",
    },
    KindInfo {
        kind: "PersistentVolumeClaim",
        api: "v1",
        namespaced: true,
        category: Category::Storage,
        columns: PVC_COLUMNS,
        summary: "A request for storage",
    },
    KindInfo {
        kind: "PersistentVolume",
        api: "v1",
        namespaced: false,
        category: Category::Storage,
        columns: PV_COLUMNS,
        summary: "Cluster storage, bound to a claim",
    },
    KindInfo {
        kind: "StorageClass",
        api: "storage.k8s.io/v1",
        namespaced: false,
        category: Category::Storage,
        columns: STORAGECLASS_COLUMNS,
        summary: "How volumes are provisioned",
    },
    KindInfo {
        kind: "ServiceAccount",
        api: "v1",
        namespaced: true,
        category: Category::Access,
        columns: SERVICE_ACCOUNT_COLUMNS,
        summary: "An identity for processes in pods",
    },
    KindInfo {
        kind: "Role",
        api: "rbac.authorization.k8s.io/v1",
        namespaced: true,
        category: Category::Access,
        columns: ROLE_COLUMNS,
        summary: "Permissions within a namespace",
    },
    KindInfo {
        kind: "ClusterRole",
        api: "rbac.authorization.k8s.io/v1",
        namespaced: false,
        category: Category::Access,
        columns: ROLE_COLUMNS,
        summary: "Permissions across the cluster",
    },
    KindInfo {
        kind: "RoleBinding",
        api: "rbac.authorization.k8s.io/v1",
        namespaced: true,
        category: Category::Access,
        columns: ROLE_BINDING_COLUMNS,
        summary: "Binds a role to subjects",
    },
    KindInfo {
        kind: "Node",
        api: "v1",
        namespaced: false,
        category: Category::Cluster,
        columns: NODE_COLUMNS,
        summary: "A machine in the cluster",
    },
    KindInfo {
        kind: "Namespace",
        api: "v1",
        namespaced: false,
        category: Category::Cluster,
        columns: NAMESPACE_COLUMNS,
        summary: "A partition of the cluster",
    },
    KindInfo {
        kind: "Event",
        api: "v1",
        namespaced: true,
        category: Category::Cluster,
        columns: EVENT_COLUMNS,
        summary: "What the cluster is telling you",
    },
    KindInfo {
        kind: "HorizontalPodAutoscaler",
        api: "autoscaling/v2",
        namespaced: true,
        category: Category::Cluster,
        columns: HPA_COLUMNS,
        summary: "Scale workloads on load",
    },
];

/// Intern a string so it can be used as a `&'static str` kind.
///
/// Cluster-served kinds are discovered at runtime, but the store carries kinds as
/// `&'static str` everywhere. The set of distinct kinds in a cluster is small and
/// bounded by the CRDs installed, so leaking one allocation per kind is a fair
/// price for keeping the hot paths free of string comparisons.
pub fn intern(name: &str) -> &'static str {
    use parking_lot::Mutex;
    use std::collections::HashMap;
    use std::sync::OnceLock;

    static INTERNED: OnceLock<Mutex<HashMap<String, &'static str>>> = OnceLock::new();
    let table = INTERNED.get_or_init(|| Mutex::new(HashMap::new()));
    let mut table = table.lock();
    if let Some(existing) = table.get(name) {
        return existing;
    }
    let leaked: &'static str = Box::leak(name.to_string().into_boxed_str());
    table.insert(name.to_string(), leaked);
    leaked
}

pub fn kind_info(kind: &str) -> Option<&'static KindInfo> {
    KINDS.iter().find(|k| k.kind == kind)
}

pub fn columns_for(kind: &str) -> &'static [Column] {
    kind_info(kind).map(|k| k.columns).unwrap_or(GENERIC_COLUMNS)
}

/// One object in the store.
#[derive(Clone)]
pub struct Resource {
    pub uid: String,
    pub kind: &'static str,
    pub api: String,
    pub name: String,
    pub namespace: Option<String>,
    pub created: i64,
    pub labels: BTreeMap<String, String>,
    pub raw: Arc<Value>,
}

impl Resource {
    pub fn parse(kind: &'static str, value: Value) -> Option<Resource> {
        let meta = value.get("metadata")?;
        let name = meta.get("name")?.as_str()?.to_string();
        let uid = meta
            .get("uid")
            .and_then(|u| u.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| {
                let ns = meta.get("namespace").and_then(|n| n.as_str()).unwrap_or("");
                format!("{kind}:{ns}:{name}")
            });
        let namespace = meta
            .get("namespace")
            .and_then(|n| n.as_str())
            .map(|s| s.to_string());
        let created = meta
            .get("creationTimestamp")
            .and_then(|t| t.as_str())
            .and_then(parse_rfc3339)
            .unwrap_or_else(now_secs);
        let labels = meta
            .get("labels")
            .and_then(|l| l.as_object())
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                    .collect()
            })
            .unwrap_or_default();
        let api = value
            .get("apiVersion")
            .and_then(|a| a.as_str())
            .unwrap_or("v1")
            .to_string();
        Some(Resource {
            uid,
            kind,
            api,
            name,
            namespace,
            created,
            labels,
            raw: Arc::new(value),
        })
    }

    pub fn age_secs(&self) -> i64 {
        now_secs() - self.created
    }

    pub fn age(&self) -> String {
        format_age(self.age_secs())
    }

    pub fn status(&self) -> String {
        match self.kind {
            "Pod" => pod_status(&self.raw),
            "Node" => node_status(&self.raw),
            "Deployment" | "StatefulSet" | "DaemonSet" | "ReplicaSet" => {
                let ready = jint(&self.raw, "status.readyReplicas").unwrap_or(0);
                let desired = jint(&self.raw, "spec.replicas").unwrap_or(0);
                if ready >= desired && desired > 0 {
                    "Running".into()
                } else {
                    "Progressing".into()
                }
            }
            // A Job has no readyReplicas; its outcome is the count the
            // controller keeps for it.
            "Job" => job_status(&self.raw),
            "CronJob" => cronjob_status(&self.raw),
            _ => simple_status(&self.raw),
        }
    }

    /// A severity used to colour the status: 0 healthy, 1 warning, 2 error.
    pub fn severity(&self) -> u8 {
        let status = self.status();
        let lower = status.to_ascii_lowercase();
        if ["crashloopbackoff", "imagepullbackoff", "err", "failed", "notready", "oomkilled"]
            .iter()
            .any(|bad| lower.contains(bad))
        {
            2
        } else if ["pending", "progressing", "unknown", "terminating", "notready", "suspended"]
            .iter()
            .any(|warn| lower.contains(warn))
        {
            1
        } else {
            0
        }
    }

    pub fn yaml(&self) -> String {
        serde_yaml::to_string(self.raw.as_ref()).unwrap_or_else(|_| "{}".into())
    }

    pub fn json(&self) -> String {
        serde_json::to_string_pretty(self.raw.as_ref()).unwrap_or_else(|_| "{}".into())
    }

    pub fn image(&self) -> Option<String> {
        jstr(&self.raw, "spec.template.spec.containers.0.image")
            .or_else(|| jstr(&self.raw, "spec.containers.0.image"))
            .map(|s| s.to_string())
    }

    pub fn title(&self) -> String {
        match &self.namespace {
            Some(ns) => format!("{}/{}", ns, self.name),
            None => self.name.clone(),
        }
    }

    pub fn short_api(&self) -> String {
        if self.api.contains('/') {
            self.api.clone()
        } else {
            self.api.clone()
        }
    }
}

/// A cluster-level summary for the overview screen.
#[derive(Clone, Copy, Debug, Default)]
pub struct Summary {
    pub nodes_ready: usize,
    pub nodes_total: usize,
    pub pods_running: usize,
    pub pods_total: usize,
    pub pods_failing: usize,
    pub deployments: usize,
    pub deployments_unavailable: usize,
    pub namespaces: usize,
    pub cpu_used: i64,
    pub cpu_capacity: i64,
    pub mem_used: i64,
    pub mem_capacity: i64,
}

#[cfg(test)]
mod display_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cpu_usage_switches_to_cores_above_one_core() {
        assert_eq!(format_cpu_usage(0), "0m");
        assert_eq!(format_cpu_usage(250), "250m");
        assert_eq!(format_cpu_usage(1500), "1.5 cores");
        assert_eq!(format_cpu_usage(2000), "2 cores");
    }

    #[test]
    fn pod_memory_shows_usage_against_limit() {
        let pod = json!({
            "spec": { "containers": [ { "resources": { "limits": { "memory": "1Gi" } } } ] },
            "metrics": { "memory_mib": 256 }
        });
        assert_eq!(pod_memory_cell(&pod), "256 MiB / 1.0 GiB (25%)");
        let no_limit = json!({ "metrics": { "memory_mib": 256 }, "spec": { "containers": [] } });
        assert_eq!(pod_memory_cell(&no_limit), "256 MiB");
    }

    #[test]
    fn missing_metrics_are_a_dash_not_zero() {
        assert_eq!(format_cpu_cell(&json!({})), "—");
        assert_eq!(format_mem_cell(&json!({})), "—");
        assert_eq!(pod_memory_cell(&json!({})), "—");
        assert_eq!(net_rx(&json!({})), "—");
        assert_eq!(net_tx(&json!({})), "—");
    }

    #[test]
    fn network_rates_pick_a_readable_unit() {
        assert_eq!(format_rate(900), "900 B/s");
        assert_eq!(format_rate(1536), "1.5 KiB/s");
        assert_eq!(format_rate(2 * 1024 * 1024), "2.0 MiB/s");
        assert_eq!(format_rate(3 * 1024 * 1024 * 1024), "3.00 GiB/s");
    }

    #[test]
    fn live_node_capacity_quantities_are_parsed() {
        let node = json!({
            "status": {
                "capacity": {"cpu": "8", "memory": "16384000Ki"}
            }
        });
        assert_eq!(node_cpu_capacity_millis(&node), 8000);
        assert_eq!(node_memory_capacity_mib(&node), 16000);
    }
}
