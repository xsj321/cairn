//! Listening-port extraction shared by list columns, the drawer and
//! port-forward targets.

use serde_json::Value;

use crate::object::{jarr, jint, jstr};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListenerPort {
    pub name: Option<String>,
    pub port: u16,
    pub protocol: String,
    /// Service targetPort, kept as text because it may be a named port.
    pub target: Option<String>,
    pub node_port: Option<u16>,
}

impl ListenerPort {
    /// Compact form for list cells: `name:8080/TCP`, or `8080/TCP`.
    pub fn compact(&self) -> String {
        match self.name.as_deref().filter(|name| !name.is_empty()) {
            Some(name) => format!("{name}:{}/{}", self.port, self.protocol),
            None => format!("{}/{}", self.port, self.protocol),
        }
    }

    /// Service form: `8080:30080/TCP` when the Service owns a node port.
    pub fn service(&self) -> String {
        match self.node_port {
            Some(node) => format!("{}:{node}/{}", self.port, self.protocol),
            None => format!("{}/{}", self.port, self.protocol),
        }
    }
}

fn push_unique(out: &mut Vec<ListenerPort>, port: ListenerPort) {
    if port.port == 0 {
        return;
    }
    if !out.iter().any(|existing| {
        existing.port == port.port
            && existing.protocol == port.protocol
            && existing.name == port.name
            && existing.target == port.target
    }) {
        out.push(port);
    }
}

fn protocol(item: &Value) -> String {
    jstr(item, "protocol").unwrap_or("TCP").to_ascii_uppercase()
}

fn named(item: &Value) -> Option<String> {
    jstr(item, "name").filter(|name| !name.is_empty()).map(str::to_string)
}

/// Container ports declared by a Pod.
pub fn pod_ports(raw: &Value) -> Vec<ListenerPort> {
    let mut out = Vec::new();
    for container in jarr(raw, "spec.containers") {
        for port in jarr(container, "ports") {
            let number = jint(port, "containerPort").unwrap_or(0);
            let Ok(port_number) = u16::try_from(number) else {
                continue;
            };
            push_unique(
                &mut out,
                ListenerPort {
                    name: named(port),
                    port: port_number,
                    protocol: protocol(port),
                    target: None,
                    node_port: None,
                },
            );
        }
    }
    out
}

/// Service ports. `target` keeps named targetPorts as text.
pub fn service_ports(raw: &Value) -> Vec<ListenerPort> {
    let mut out = Vec::new();
    for port in jarr(raw, "spec.ports") {
        let number = jint(port, "port").unwrap_or(0);
        let Ok(port_number) = u16::try_from(number) else {
            continue;
        };
        let target = jstr(port, "targetPort")
            .map(str::to_string)
            .or_else(|| jint(port, "targetPort").map(|value| value.to_string()));
        let node_port = jint(port, "nodePort")
            .and_then(|value| u16::try_from(value).ok());
        push_unique(
            &mut out,
            ListenerPort {
                name: named(port),
                port: port_number,
                protocol: protocol(port),
                target,
                node_port,
            },
        );
    }
    out
}

/// Ports an EndpointSlice exposes.
pub fn endpoint_slice_ports(raw: &Value) -> Vec<ListenerPort> {
    let mut out = Vec::new();
    for port in jarr(raw, "ports") {
        let number = jint(port, "port").unwrap_or(0);
        let Ok(port_number) = u16::try_from(number) else {
            continue;
        };
        push_unique(
            &mut out,
            ListenerPort {
                name: named(port),
                port: port_number,
                protocol: protocol(port),
                target: None,
                node_port: None,
            },
        );
    }
    out
}

/// Ports declared by legacy Endpoints subsets.
pub fn endpoints_ports(raw: &Value) -> Vec<ListenerPort> {
    let mut out = Vec::new();
    for subset in jarr(raw, "subsets") {
        for port in jarr(subset, "ports") {
            let number = jint(port, "port").unwrap_or(0);
            let Ok(port_number) = u16::try_from(number) else {
                continue;
            };
            push_unique(
                &mut out,
                ListenerPort {
                    name: named(port),
                    port: port_number,
                    protocol: protocol(port),
                    target: None,
                    node_port: None,
                },
            );
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pod_container_ports_keep_name_and_protocol() {
        let raw = json!({
            "spec": {"containers": [
                {"ports": [
                    {"name": "http", "containerPort": 8080, "protocol": "TCP"},
                    {"containerPort": 53, "protocol": "UDP"}
                ]},
                {"ports": [{"name": "http", "containerPort": 8080, "protocol": "TCP"}]}
            ]}
        });
        let ports = pod_ports(&raw);
        assert_eq!(ports.len(), 2);
        assert_eq!(ports[0].compact(), "http:8080/TCP");
        assert_eq!(ports[1].compact(), "53/UDP");
    }

    #[test]
    fn service_ports_carry_target_and_node_port() {
        let raw = json!({
            "spec": {"ports": [
                {"name": "http", "port": 80, "targetPort": "http", "nodePort": 30080, "protocol": "TCP"},
                {"port": 9090, "targetPort": 9090}
            ]}
        });
        let ports = service_ports(&raw);
        assert_eq!(ports[0].service(), "80:30080/TCP");
        assert_eq!(ports[0].target.as_deref(), Some("http"));
        assert_eq!(ports[1].service(), "9090/TCP");
    }

    #[test]
    fn endpoint_slice_ports_are_extracted() {
        let raw = json!({"ports": [{"name": "https", "port": 443, "protocol": "TCP"}]});
        let ports = endpoint_slice_ports(&raw);
        assert_eq!(ports.len(), 1);
        assert_eq!(ports[0].compact(), "https:443/TCP");
    }
}
