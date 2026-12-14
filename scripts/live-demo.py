#!/usr/bin/env python3
"""A local Kubernetes API endpoint for exercising Cairn's real client path.

This is NOT a Kubernetes cluster. It is a small HTTP server that speaks the
subset of the API Cairn uses. The point is that Cairn goes through exactly the
same path it uses against a production cluster:

    kubeconfig -> KubeClient (ureq/rustls) -> /api discovery -> list every kind
    -> replace the snapshot -> metrics.k8s.io -> DELETE / merge-patch

Nothing in the application is switched into a special mode: the only difference
from a real cluster is who answers the HTTP requests. Every request, including
writes from the UI, is printed here so the traffic is visible.

Usage:
    python scripts/live-demo.py                       # server only
    python scripts/live-demo.py --launch dist/Cairn.exe
"""

from __future__ import annotations

import argparse
import base64
import gzip
import hashlib
import json
import math
import os
import struct
import subprocess
import sys
import threading
import time
from datetime import datetime, timedelta, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlparse

CONTEXT = "cairn-live"
TOKEN = "cairn-local-demo-token"  # placeholder, not a credential
VERSION = "v1.31.2+cairn-live"

LOCK = threading.RLock()


def stamp(days: int = 0, hours: int = 0) -> str:
    moment = datetime.now(timezone.utc) - timedelta(days=days, hours=hours)
    return moment.strftime("%Y-%m-%dT%H:%M:%SZ")


def meta(name, ns=None, days=1, labels=None, kind=None):
    # Kubernetes UIDs are unique across all kinds. Including the kind keeps
    # same-named objects (ledger Deployment / ServiceAccount / Service) from
    # overwriting one another in the client's UID-keyed store.
    result = {
        "name": name,
        "uid": "uid-" + (kind.lower() + "-" if kind else "") + (ns + "-" if ns else "") + name,
        "creationTimestamp": stamp(days),
    }
    if ns:
        result["namespace"] = ns
    if labels:
        result["labels"] = labels
    return result


def node(name, role, cpu_millis, memory_mib):
    return {
        "apiVersion": "v1",
        "kind": "Node",
        "metadata": meta(
            name,
            kind="Node",
            days=42,
            labels={
                "node-role.kubernetes.io/" + role: "",
                "kubernetes.io/hostname": name,
            },
        ),
        "status": {
            "conditions": [{"type": "Ready", "status": "True", "reason": "KubeletReady"}],
            "capacity": {"cpu_millis": cpu_millis, "memory_mib": memory_mib},
            "nodeInfo": {
                "kubeletVersion": "v1.31.2",
                "kernelVersion": "6.8.0-45-generic",
                "osImage": "Debian 12",
            },
        },
    }


def pod(name, ns, node_name, image, phase="Running", ready=True, restarts=0, waiting=None, days=2,
        last_applied=False):
    state = {"waiting": {"reason": waiting}} if waiting else {"running": {"startedAt": stamp(0, 1)}}
    metadata = meta(name, ns, days=days, labels={"app": name.rsplit("-", 2)[0]}, kind="Pod")
    if last_applied:
        metadata["annotations"] = {
            "kubectl.kubernetes.io/last-applied-configuration": json.dumps({
                "apiVersion": "v1",
                "kind": "Pod",
                "metadata": {"name": name, "namespace": ns,
                             "labels": {"app": name.rsplit("-", 2)[0]}},
                "spec": {"containers": [{"name": "app", "image": image}]},
            }, indent=2)
        }
    return {
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": metadata,
        "spec": {
            "nodeName": node_name,
            "containers": [
                {"name": "app", "image": image, "ports": [{"containerPort": 8080, "protocol": "TCP"}]}
            ],
        },
        "status": {
            "phase": phase,
            "containerStatuses": [
                {"name": "app", "ready": ready, "restartCount": restarts, "state": state}
            ],
            "conditions": [{"type": "Ready", "status": "True" if ready else "False"}],
        },
    }


def deployment(name, ns, replicas, ready, image, last_applied=False):
    metadata = meta(name, ns, days=6, labels={"app": name}, kind="Deployment")
    if last_applied:
        metadata["annotations"] = {
            "kubectl.kubernetes.io/last-applied-configuration": json.dumps({
                "apiVersion": "apps/v1",
                "kind": "Deployment",
                "metadata": {"name": name, "namespace": ns, "labels": {"app": name}},
                "spec": {
                    "replicas": replicas,
                    "template": {"spec": {"containers": [{"name": "app", "image": image}]}},
                },
            }, indent=2)
        }
    return {
        "apiVersion": "apps/v1",
        "kind": "Deployment",
        "metadata": metadata,
        "spec": {
            "replicas": replicas,
            "template": {"spec": {"containers": [{"name": "app", "image": image}]}},
        },
        "status": {
            "replicas": replicas,
            "readyReplicas": ready,
            "updatedReplicas": replicas,
            "availableReplicas": ready,
        },
    }


def service(name, ns, port, kind="ClusterIP"):
    return {
        "apiVersion": "v1",
        "kind": "Service",
        "metadata": meta(name, ns, days=6, kind="Service"),
        "spec": {
            "type": kind,
            "clusterIP": "10.96." + str(port // 100) + ".12",
            "ports": [{"port": port, "protocol": "TCP"}],
        },
    }


def configmap(name, ns, keys):
    return {
        "apiVersion": "v1",
        "kind": "ConfigMap",
        "metadata": meta(name, ns, days=8, kind="ConfigMap"),
        "data": {key: "value-" + key for key in keys},
    }


def secret(name, ns, kind="Opaque", keys=("password",)):
    return {
        "apiVersion": "v1",
        "kind": "Secret",
        "metadata": meta(name, ns, days=8, kind="Secret"),
        "type": kind,
        "data": {key: base64.b64encode(b"placeholder").decode() for key in keys},
    }


def tls_secret(name, ns):
    """A real PEM certificate, so the detail drawer's certificate view has
    something to parse. The key is a placeholder: nothing here terminates TLS."""
    fixture = Path(__file__).resolve().parent.parent / "crates/cairn-kube/tests/fixtures/leaf.pem"
    try:
        certificate = fixture.read_text(encoding="utf-8")
    except OSError:
        certificate = "-----BEGIN CERTIFICATE-----\n-----END CERTIFICATE-----\n"
    return {
        "apiVersion": "v1",
        "kind": "Secret",
        "metadata": meta(name, ns, days=3, kind="Secret"),
        "type": "kubernetes.io/tls",
        "data": {
            "tls.crt": base64.b64encode(certificate.encode("utf-8")).decode(),
            "tls.key": base64.b64encode(b"placeholder-key").decode(),
        },
    }


def helm_secret(release, ns, revision, status, chart, chart_version, app_version):
    payload = {
        "name": release,
        "namespace": ns,
        "version": revision,
        "info": {
            "status": status,
            "first_deployed": stamp(9),
            "last_deployed": stamp(2),
            "description": "Upgrade complete",
        },
        "chart": {
            "metadata": {"name": chart, "version": chart_version, "appVersion": app_version}
        },
    }
    packed = base64.b64encode(gzip.compress(json.dumps(payload).encode())).decode()
    return {
        "apiVersion": "v1",
        "kind": "Secret",
        "metadata": meta(
            "sh.helm.release.v1.%s.v%d" % (release, revision),
            ns,
            days=2,
            kind="Secret",
            labels={"owner": "helm", "status": status},
        ),
        "type": "helm.sh/release.v1",
        "data": {"release": packed},
    }


def event(name, ns, reason, message, kind="Pod", object_name="ledger", etype="Normal"):
    return {
        "apiVersion": "v1",
        "kind": "Event",
        "metadata": meta(name, ns, days=0, kind="Event"),
        "involvedObject": {"kind": kind, "name": object_name, "namespace": ns},
        "reason": reason,
        "message": message,
        "type": etype,
        "lastTimestamp": stamp(0, 1),
        "count": 1,
    }


def simple(kind, name, ns=None, phase="Active", api="v1", extra=None):
    obj = {
        "apiVersion": api,
        "kind": kind,
        "metadata": meta(name, ns, days=7, kind=kind),
        "status": {"phase": phase},
    }
    if extra:
        obj.update(extra)
    return obj


def build_state():
    namespaces = ["default", "payments", "platform", "monitoring"]
    state = {
        "Node": [
            node("control-plane", "control-plane", 8000, 32768),
            node("worker-1", "worker", 16000, 65536),
            node("worker-2", "worker", 16000, 65536),
        ],
        "Namespace": [simple("Namespace", ns) for ns in namespaces],
        "Pod": [
            pod("ledger-7c9f4b-abc12", "payments", "worker-1", "ghcr.io/example/ledger:3.1.7", last_applied=True),
            pod("ledger-7c9f4b-def34", "payments", "worker-2", "ghcr.io/example/ledger:3.1.7", restarts=2),
            pod("gateway-5d8b-x7k2p", "platform", "worker-1", "ghcr.io/example/gateway:2.4.0"),
            pod("redis-0", "platform", "worker-2", "redis:7.4"),
            pod("prometheus-6f4c9-q2m8n", "monitoring", "worker-2", "prom/prometheus:v3.0"),
            pod("migrator-2h9k", "payments", "worker-1", "ghcr.io/example/migrate:1.2", phase="Succeeded", ready=False),
            pod("checkout-broken-4k2m", "payments", "worker-2", "ghcr.io/example/checkout:1.8", phase="Running", ready=False, restarts=9, waiting="CrashLoopBackOff"),
            pod("webhook-7b1c-pending", "default", "worker-1", "ghcr.io/example/webhook:0.9", phase="Pending", ready=False, waiting="ContainerCreating"),
        ],
        "Deployment": [
            deployment("ledger", "payments", 2, 2, "ghcr.io/example/ledger:3.1.7"),
            deployment("gateway", "platform", 1, 1, "ghcr.io/example/gateway:2.4.0"),
            deployment("checkout", "payments", 3, 1, "ghcr.io/example/checkout:1.8"),
        ],
        "ReplicaSet": [
            simple("ReplicaSet", "ledger-7c9f4b", "payments", api="apps/v1",
                   extra={"spec": {"replicas": 2}, "status": {"replicas": 2, "readyReplicas": 2}}),
        ],
        "StatefulSet": [
            simple("StatefulSet", "redis", "platform", api="apps/v1",
                   extra={"spec": {"replicas": 1}, "status": {"replicas": 1, "readyReplicas": 1}}),
        ],
        "DaemonSet": [
            simple("DaemonSet", "node-exporter", "monitoring", api="apps/v1",
                   extra={"spec": {"replicas": 3}, "status": {"replicas": 3, "readyReplicas": 3}}),
        ],
        "Service": [
            service("ledger", "payments", 8080),
            service("gateway", "platform", 80, "LoadBalancer"),
            service("redis", "platform", 6379),
        ],
        "Ingress": [
            simple("Ingress", "gateway", "platform", api="networking.k8s.io/v1",
                   extra={"spec": {
                       "ingressClassName": "nginx",
                       "rules": [{"host": "api.example.internal"}],
                   }}),
        ],
        "EndpointSlice": [
            simple("EndpointSlice", "ledger-9xk2m", "payments", api="discovery.k8s.io/v1"),
        ],
        "ConfigMap": [
            configmap("ledger-config", "payments", ["config.yaml", "features.json"]),
            configmap("gateway-config", "platform", ["nginx.conf"]),
        ],
        "Secret": [
            secret("db-credentials", "payments"),
            secret("registry-pull", "platform", "kubernetes.io/dockerconfigjson", [".dockerconfigjson"]),
            tls_secret("ledger-tls", "payments"),
            helm_secret("ledger", "payments", 3, "deployed", "ledger", "1.4.2", "3.1.7"),
            helm_secret("prometheus", "monitoring", 1, "failed", "kube-prometheus-stack", "67.2.0", "v3.0"),
        ],
        "Event": [
            event("ledger-started", "payments", "Started", "Started container app", "Pod", "ledger-7c9f4b-abc12"),
            event("checkout-backoff", "payments", "BackOff", "Back-off restarting failed container", "Pod", "checkout-broken-4k2m", "Warning"),
            event("gateway-scaled", "platform", "ScalingReplicaSet", "Scaled up replica set gateway-5d8b to 1"),
        ],
        "PersistentVolumeClaim": [
            simple("PersistentVolumeClaim", "ledger-data", "payments", phase="Bound",
                   extra={"spec": {"storageClassName": "fast"}, "status": {"capacity": {"storage": "20Gi"}}}),
        ],
        "PersistentVolume": [
            simple("PersistentVolume", "pv-0001", phase="Bound",
                   extra={"spec": {"storageClassName": "fast"}, "status": {"capacity": {"storage": "20Gi"}}}),
        ],
        "StorageClass": [simple("StorageClass", "fast", api="storage.k8s.io/v1")],
        "Job": [simple("Job", "migrator", "payments", phase="Complete", api="batch/v1")],
        "CronJob": [simple("CronJob", "nightly-report", "platform", api="batch/v1")],
        "HorizontalPodAutoscaler": [
            simple("HorizontalPodAutoscaler", "ledger", "payments", api="autoscaling/v2",
                   extra={"spec": {"minReplicas": 2, "maxReplicas": 8}}),
        ],
        "ServiceAccount": [simple("ServiceAccount", "ledger", "payments")],
        "Role": [simple("Role", "pod-reader", "payments", api="rbac.authorization.k8s.io/v1")],
        "ClusterRole": [simple("ClusterRole", "view", api="rbac.authorization.k8s.io/v1")],
        "RoleBinding": [simple("RoleBinding", "ledger-view", "payments", api="rbac.authorization.k8s.io/v1")],
        "Widget": [
            simple("Widget", "alpha-widget", "default", phase="Ready", api="example.com/v1"),
            simple("Widget", "beta-widget", "platform", phase="Provisioning", api="example.com/v1"),
        ],
    }
    return state


STATE = build_state()

# Kubernetes UIDs are unique across kinds, and the client's store is keyed by
# UID. A duplicate here would silently replace one object with another during
# sync; fail at startup instead of showing a misleading list.
_seen_uids = {}
for _kind, _items in STATE.items():
    for _item in _items:
        _uid = _item["metadata"]["uid"]
        assert _uid not in _seen_uids, (
            "duplicate demo uid %s in %s and %s" % (_uid, _seen_uids.get(_uid), _kind)
        )
        _seen_uids[_uid] = _kind

PATHS = {
    "/api/v1/nodes": "Node",
    "/api/v1/namespaces": "Namespace",
    "/api/v1/pods": "Pod",
    "/api/v1/services": "Service",
    "/api/v1/configmaps": "ConfigMap",
    "/api/v1/secrets": "Secret",
    "/api/v1/serviceaccounts": "ServiceAccount",
    "/api/v1/persistentvolumeclaims": "PersistentVolumeClaim",
    "/api/v1/persistentvolumes": "PersistentVolume",
    "/api/v1/events": "Event",
    "/apis/apps/v1/deployments": "Deployment",
    "/apis/apps/v1/replicasets": "ReplicaSet",
    "/apis/apps/v1/statefulsets": "StatefulSet",
    "/apis/apps/v1/daemonsets": "DaemonSet",
    "/apis/batch/v1/jobs": "Job",
    "/apis/batch/v1/cronjobs": "CronJob",
    "/apis/networking.k8s.io/v1/ingresses": "Ingress",
    "/apis/discovery.k8s.io/v1/endpointslices": "EndpointSlice",
    "/apis/autoscaling/v2/horizontalpodautoscalers": "HorizontalPodAutoscaler",
    "/apis/storage.k8s.io/v1/storageclasses": "StorageClass",
    "/apis/rbac.authorization.k8s.io/v1/roles": "Role",
    "/apis/rbac.authorization.k8s.io/v1/clusterroles": "ClusterRole",
    "/apis/rbac.authorization.k8s.io/v1/rolebindings": "RoleBinding",
    "/apis/example.com/v1/widgets": "Widget",
}


def resource(name, plural, kind, namespaced=True, verbs=None):
    return {
        "name": plural,
        "singularName": name,
        "namespaced": namespaced,
        "kind": kind,
        "verbs": verbs or ["get", "list", "watch", "create", "update", "patch", "delete"],
    }


CORE_RESOURCES = [
    resource("pod", "pods", "Pod"),
    resource("service", "services", "Service"),
    resource("configmap", "configmaps", "ConfigMap"),
    resource("secret", "secrets", "Secret"),
    resource("serviceaccount", "serviceaccounts", "ServiceAccount"),
    resource("node", "nodes", "Node", namespaced=False),
    resource("namespace", "namespaces", "Namespace", namespaced=False),
    resource("event", "events", "Event"),
    resource("persistentvolumeclaim", "persistentvolumeclaims", "PersistentVolumeClaim"),
    resource("persistentvolume", "persistentvolumes", "PersistentVolume", namespaced=False),
    resource("pod", "pods/log", "Pod", verbs=["get"]),
]

GROUPS = [
    ("apps", "apps/v1", [
        resource("deployment", "deployments", "Deployment"),
        resource("replicaset", "replicasets", "ReplicaSet"),
        resource("statefulset", "statefulsets", "StatefulSet"),
        resource("daemonset", "daemonsets", "DaemonSet"),
        resource("deployment", "deployments/scale", "Scale", verbs=["get", "patch"]),
    ]),
    ("batch", "batch/v1", [
        resource("job", "jobs", "Job"), resource("cronjob", "cronjobs", "CronJob")
    ]),
    ("networking.k8s.io", "networking.k8s.io/v1", [resource("ingress", "ingresses", "Ingress")]),
    ("discovery.k8s.io", "discovery.k8s.io/v1", [resource("endpointslice", "endpointslices", "EndpointSlice")]),
    ("autoscaling", "autoscaling/v2", [resource("horizontalpodautoscaler", "horizontalpodautoscalers", "HorizontalPodAutoscaler")]),
    ("storage.k8s.io", "storage.k8s.io/v1", [resource("storageclass", "storageclasses", "StorageClass", namespaced=False)]),
    ("rbac.authorization.k8s.io", "rbac.authorization.k8s.io/v1", [
        resource("role", "roles", "Role"),
        resource("clusterrole", "clusterroles", "ClusterRole", namespaced=False),
        resource("rolebinding", "rolebindings", "RoleBinding"),
    ]),
    ("example.com", "example.com/v1", [
        resource("widget", "widgets", "Widget"),
        resource("widget", "widgets/status", "Widget", verbs=["get", "patch"]),
    ]),
]

GROUP_RESOURCES = {version: resources for _, version, resources in GROUPS}


def wave(base, amplitude, period=17.0, phase=0.0):
    return max(1, int(base + amplitude * math.sin(time.time() / period + phase)))


def metrics_nodes():
    items = []
    for index, item in enumerate(STATE["Node"]):
        items.append({
            "metadata": {"name": item["metadata"]["name"]},
            "timestamp": stamp(),
            "window": "20s",
            "usage": {
                "cpu": "%dm" % wave(900 + index * 350, 420, phase=index),
                "memory": "%dMi" % wave(6200 + index * 2100, 1400, phase=index + 1),
            },
        })
    return {"kind": "NodeMetricsList", "apiVersion": "metrics.k8s.io/v1beta1", "items": items}


def metrics_pods():
    items = []
    for index, item in enumerate(STATE["Pod"]):
        metadata = item["metadata"]
        items.append({
            "metadata": {"name": metadata["name"], "namespace": metadata.get("namespace", "default")},
            "timestamp": stamp(),
            "window": "20s",
            "containers": [{
                "name": "app",
                "usage": {
                    "cpu": "%dm" % wave(90 + index * 17, 55, phase=index),
                    "memory": "%dMi" % wave(180 + index * 33, 90, phase=index + 2),
                },
            }],
        })
    return {"kind": "PodMetricsList", "apiVersion": "metrics.k8s.io/v1beta1", "items": items}


def collection_for(path):
    """Map a collection URL (with or without a namespace) to a kind."""
    if path in PATHS:
        return PATHS[path], None
    parts = path.strip("/").split("/")
    if len(parts) == 5 and parts[0] == "api" and parts[2] == "namespaces":
        return PATHS.get("/api/v1/" + parts[4]), parts[3]
    if len(parts) == 6 and parts[0] == "apis" and parts[3] == "namespaces":
        return PATHS.get("/apis/%s/%s/%s" % (parts[1], parts[2], parts[5])), parts[4]
    return None, None


def split_object(path):
    """Return (collection_path, kind, namespace, name, is_scale)."""
    base, name = path.rsplit("/", 1)
    is_scale = name == "scale"
    if is_scale:
        base, name = base.rsplit("/", 1)
    kind, namespace = collection_for(base)
    return base, kind, namespace, name, is_scale


def find_object(kind, namespace, name):
    for item in STATE.get(kind, []):
        metadata = item["metadata"]
        if metadata["name"] != name:
            continue
        if namespace and metadata.get("namespace") != namespace:
            continue
        return item
    return None


def pod_logs(namespace, pod, container, previous, tail):
    """Synthetic but timestamped container log, exposed through the real route."""
    now = datetime.now(timezone.utc)
    tail = max(1, min(tail, 2000))
    seed = sum(ord(ch) for ch in (namespace + "/" + pod + "/" + container))
    rows = []
    for index in range(tail):
        stamp = (now - timedelta(seconds=(tail - index) / 2.0)).isoformat(
            timespec="milliseconds"
        ).replace("+00:00", "Z")
        if (seed + index) % 37 == 0:
            level, body = "ERROR", "upstream request failed: connection reset by peer"
        elif (seed + index) % 11 == 0:
            level, body = "WARN", "retrying request in 250ms (attempt 2/5)"
        elif (seed + index) % 7 == 0:
            level, body = "DEBUG", "pool stats: idle=8 active=3 waiting=0"
        else:
            level, body = "INFO", "GET /healthz 200 %d.%02dms" % (index % 9, index % 100)
        if previous:
            body = "previous container: " + body
        rows.append(
            "%s %-5s [%s/%s/%s] %s"
            % (stamp, level, namespace, pod, container, body)
        )
    return "\n".join(rows) + "\n"


# --- exec WebSocket -------------------------------------------------------
#
# Cairn's terminal speaks the Kubernetes v4 channel protocol. A real cluster
# answers it with a pty; this server cannot (there is no pty to allocate), so it
# answers with a small simulated shell instead. The framing is the real one, so
# the client path under test is the production path: a WebSocket upgrade, a
# binary frame per input, channel bytes in front of every payload, and a status
# object on channel 3 when the shell exits. The shell itself says it is
# simulated, because presenting it as a pty would be a lie.

WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"


class WebSocket:
    """Just enough RFC 6455 for the exec channel: binary frames, ping, close."""

    def __init__(self, rfile, wfile):
        self.rfile = rfile
        self.wfile = wfile

    def _read_exact(self, count):
        data = self.rfile.read(count)
        if len(data) != count:
            raise EOFError("socket closed")
        return data

    def read(self):
        first = self._read_exact(2)
        opcode = first[0] & 0x0F
        masked = first[1] & 0x80
        length = first[1] & 0x7F
        if length == 126:
            length = struct.unpack(">H", self._read_exact(2))[0]
        elif length == 127:
            length = struct.unpack(">Q", self._read_exact(8))[0]
        mask = self._read_exact(4) if masked else b""
        payload = bytearray(self._read_exact(length))
        if masked:
            for index in range(length):
                payload[index] ^= mask[index % 4]
        return opcode, bytes(payload)

    def send(self, opcode, payload=b""):
        header = bytearray([0x80 | opcode])
        length = len(payload)
        if length < 126:
            header.append(length)
        elif length < 65536:
            header.append(126)
            header += struct.pack(">H", length)
        else:
            header.append(127)
            header += struct.pack(">Q", length)
        self.wfile.write(bytes(header) + payload)
        self.wfile.flush()

    def binary(self, channel, payload):
        self.send(0x2, bytes([channel]) + payload)

    def close(self, code=1000):
        self.send(0x8, struct.pack(">H", code))


class Shell:
    """A line editor, not a pty: no cursor addressing, no full-screen apps."""

    PROMPT = b"\x1b[32mcairn-sim\x1b[0m \x1b[90m(demo)\x1b[0m $ "

    def __init__(self, socket):
        self.socket = socket
        self.line = bytearray()
        self.cols, self.rows = 80, 24
        self.escape = False

    def write(self, text):
        self.socket.binary(1, text.encode("utf-8") if isinstance(text, str) else text)

    def run(self):
        self.write(
            "\x1b[1mcairn simulated shell\x1b[0m\r\n"
            "\x1b[90mThis demo endpoint is not a pty: type help, echo, ls, colors, clear or exit.\x1b[0m\r\n"
            "\x1b[90mA real cluster runs /bin/sh with a real terminal, so vim/top work there.\x1b[0m\r\n\r\n"
        )
        self.write(self.PROMPT)
        while True:
            try:
                opcode, frame = self.socket.read()
            except (EOFError, OSError):
                return
            if opcode == 0x8:
                return
            if opcode == 0x9:
                self.socket.send(0xA, frame)
                continue
            if opcode != 0x2 or not frame:
                continue
            channel, payload = frame[0], frame[1:]
            if channel == 4:
                self.resize(payload)
                continue
            if channel != 0:
                continue
            if not self.feed(payload):
                return

    def resize(self, payload):
        try:
            size = json.loads(payload.decode("utf-8"))
            self.cols = int(size.get("Width", self.cols))
            self.rows = int(size.get("Height", self.rows))
        except (ValueError, TypeError, UnicodeDecodeError):
            return
        # Redraw through the emulator so a resize is visible on screen.
        self.write(
            "\x1b[2J\x1b[H\x1b[36m[demo] pty size is now %dx%d\x1b[0m\r\n"
            % (self.cols, self.rows)
        )
        self.write(self.PROMPT)

    def feed(self, data):
        for byte in data:
            if self.escape:
                # Swallow CSI/SS3 sequences: the demo shell has no cursor keys.
                if 0x40 <= byte <= 0x7E and byte not in (0x5B, 0x4F):
                    self.escape = False
                continue
            if byte == 0x1B:
                self.escape = True
            elif byte in (0x0D, 0x0A):
                line = self.line.decode("utf-8", "replace").strip()
                self.line.clear()
                self.write("\r\n")
                if not self.command(line):
                    return False
                self.write(self.PROMPT)
            elif byte in (0x7F, 0x08):
                if self.line:
                    self.line.pop()
                    self.write("\b \b")
            elif byte == 0x03:
                self.line.clear()
                self.write("^C\r\n")
                self.write(self.PROMPT)
            elif byte == 0x04:
                return self.exit("Success", 0)
            elif byte >= 0x20:
                self.line.append(byte)
                self.write(bytes([byte]))
        return True

    def exit(self, verdict, code):
        self.write("\r\n")
        self.socket.binary(
            3,
            json.dumps({
                "status": verdict,
                "code": code,
                "message": "simulated shell exited",
            }).encode("utf-8"),
        )
        self.socket.close()
        return False

    def command(self, line):
        if not line:
            return True
        name, _, rest = line.partition(" ")
        if name in ("exit", "quit"):
            return self.exit("Success", 0)
        if name == "help":
            self.write(
                "commands: help, echo, ls, pwd, seq N, uname, colors, clear, exit\r\n"
            )
        elif name == "echo":
            self.write(rest + "\r\n")
        elif name == "pwd":
            self.write("/demo/workspace\r\n")
        elif name == "ls":
            self.write(
                "\x1b[34mapp\x1b[0m  \x1b[32mconfig\x1b[0m  \x1b[1mREADME.md\x1b[0m  "
                "\x1b[33mdata.json\x1b[0m\r\n"
            )
        elif name == "seq":
            try:
                count = max(1, min(1000, int(rest.strip() or "10")))
            except ValueError:
                count = 10
            for number in range(1, count + 1):
                self.write("%d\r\n" % number)
        elif name == "uname":
            self.write("Linux cairn-demo 1.0.0 #demo (simulated shell, not a pty)\r\n")
        elif name == "colors":
            for index in range(16):
                self.write("\x1b[48;5;%dm %2d \x1b[0m" % (index, index))
            self.write("\r\n")
        elif name == "clear":
            self.write("\x1b[2J\x1b[H")
        else:
            self.write("sh: %s: command not found (simulated shell)\r\n" % name)
        return True


class QuietServer(ThreadingHTTPServer):
    """A watch that closes on its timeout is normal, not a server error."""
    daemon_threads = True
    allow_reuse_address = True

    def handle_error(self, request, client_address):
        pass


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):
        # Stem the default stderr noise; the app's own traffic log is below.
        pass

    def websocket_exec(self, path):
        key = self.headers.get("Sec-WebSocket-Key", "")
        if not key:
            return self.send_text(400, "missing Sec-WebSocket-Key")
        accept = base64.b64encode(
            hashlib.sha1((key + WS_GUID).encode("ascii")).digest()
        ).decode("ascii")
        self.send_response(101, "Switching Protocols")
        self.send_header("Upgrade", "websocket")
        self.send_header("Connection", "Upgrade")
        self.send_header("Sec-WebSocket-Accept", accept)
        # A client that offers a subprotocol refuses a server that ignores it.
        offered = self.headers.get("Sec-WebSocket-Protocol") or "v4.channel.k8s.io"
        self.send_header("Sec-WebSocket-Protocol", offered.split(",")[0].strip())
        self.end_headers()
        self.wfile.flush()
        self.close_connection = True
        Shell(WebSocket(self.rfile, self.wfile)).run()
        print("[%s] exec     session closed" % datetime.now().strftime("%H:%M:%S"), flush=True)

    def send_json(self, status, payload):
        body = json.dumps(payload).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(body)

    def send_text(self, status, body):
        data = body.encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "text/plain; charset=utf-8")
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(data)

    def send_watch(self, kind, namespace, resource_version, timeout):
        """Stream one bounded, newline-delimited watch connection."""
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Transfer-Encoding", "chunked")
        self.end_headers()

        def frame(event):
            raw = (json.dumps(event, separators=(",", ":")) + "\n").encode("utf-8")
            self.wfile.write(("%x\r\n" % len(raw)).encode("ascii") + raw + b"\r\n")
            self.wfile.flush()

        try:
            with LOCK:
                items = [item for item in STATE.get(kind, [])
                         if not namespace or item["metadata"].get("namespace") == namespace]
            for item in items:
                frame({"type": "ADDED", "object": item})
            frame({"type": "BOOKMARK", "object": {"metadata": {"resourceVersion": "demo-rv"}}})
            deadline = time.monotonic() + timeout
            while time.monotonic() < deadline:
                time.sleep(min(0.25, max(0.0, deadline - time.monotonic())))
            self.wfile.write(b"0\r\n\r\n")
            self.wfile.flush()
        except (BrokenPipeError, ConnectionResetError, OSError):
            # The watcher was closed by the client or the process is shutting
            # down; that is the normal end of a watch connection.
            pass

    def traffic(self, method, path, note=""):
        auth = "auth" if self.headers.get("Authorization") else "no-auth"
        suffix = " " + note if note else ""
        print("[%s] %-6s %-70s %s%s" % (
            datetime.now().strftime("%H:%M:%S"), method, path, auth, suffix
        ), flush=True)

    def body_json(self):
        length = int(self.headers.get("Content-Length") or 0)
        if not length:
            return {}
        try:
            return json.loads(self.rfile.read(length).decode("utf-8"))
        except (ValueError, UnicodeDecodeError):
            return {}

    def do_GET(self):
        parsed = urlparse(self.path)
        path = parsed.path.rstrip("/") or "/"
        query = parse_qs(parsed.query)
        self.traffic("GET", path, "watch" if query.get("watch") == ["true"] else "")

        if path.endswith("/exec") and self.headers.get("Upgrade"):
            return self.websocket_exec(path)

        if path == "/version":
            return self.send_json(200, {"gitVersion": VERSION, "platform": "linux/amd64"})
        if path == "/api":
            return self.send_json(200, {"kind": "APIVersions", "versions": ["v1"]})
        if path == "/api/v1":
            return self.send_json(200, {"groupVersion": "v1", "resources": CORE_RESOURCES})
        if path == "/apis":
            groups = [{
                "name": name,
                "versions": [{"groupVersion": version, "version": version.rsplit("/", 1)[-1]}],
                "preferredVersion": {"groupVersion": version, "version": version.rsplit("/", 1)[-1]},
            } for name, version, _ in GROUPS]
            return self.send_json(200, {"kind": "APIGroupList", "groups": groups})
        if path.startswith("/apis/") and path.count("/") == 3:
            version = path[len("/apis/"):]
            resources = GROUP_RESOURCES.get(version)
            if resources is not None:
                return self.send_json(200, {"groupVersion": version, "resources": resources})
        if path == "/apis/metrics.k8s.io/v1beta1/nodes":
            return self.send_json(200, metrics_nodes())
        if path == "/apis/metrics.k8s.io/v1beta1/pods":
            return self.send_json(200, metrics_pods())

        if "/pods/" in path and path.endswith("/log"):
            parts = path.strip("/").split("/")
            # api/v1/namespaces/<ns>/pods/<pod>/log
            namespace = parts[3]
            pod = parts[5]
            container = (query.get("container") or ["app"])[0]
            previous = (query.get("previous") or ["false"])[0] == "true"
            tail = int((query.get("tailLines") or ["200"])[0])
            return self.send_text(200, pod_logs(namespace, pod, container, previous, tail))

        kind, namespace = collection_for(path)
        if kind:
            if query.get("watch") == ["true"]:
                timeout = int((query.get("timeoutSeconds") or ["8"])[0])
                return self.send_watch(kind, namespace, (query.get("resourceVersion") or ["0"])[0], timeout)
            with LOCK:
                items = [item for item in STATE.get(kind, [])
                         if not namespace or item["metadata"].get("namespace") == namespace]
            return self.send_json(200, {
                "kind": kind + "List",
                "metadata": {"resourceVersion": "demo-rv"},
                "items": items,
            })

        # An object GET, or a path Cairn probes but this demo does not model.
        # Answer with an empty collection rather than a 404: a 404 would show up
        # as a connection error in the status bar and obscure the demo.
        _, kind, namespace, name, _ = split_object(path)
        if kind:
            with LOCK:
                found = find_object(kind, namespace, name)
            if found:
                return self.send_json(200, found)
        return self.send_json(200, {"kind": "List", "items": []})

    def do_DELETE(self):
        path = urlparse(self.path).path.rstrip("/")
        _, kind, namespace, name, _ = split_object(path)
        with LOCK:
            found = find_object(kind, namespace, name) if kind else None
            if found:
                STATE[kind].remove(found)
        self.traffic("DELETE", path, "removed=%s" % bool(found))
        if found:
            return self.send_json(200, {"kind": "Status", "status": "Success", "code": 200})
        return self.send_json(404, {"kind": "Status", "status": "Failure", "code": 404,
                                    "message": "not found: " + path})

    def do_PATCH(self):
        path = urlparse(self.path).path.rstrip("/")
        patch = self.body_json()
        _, kind, namespace, name, is_scale = split_object(path)
        with LOCK:
            found = find_object(kind, namespace, name) if kind else None
            if found:
                spec = patch.get("spec", {})
                if "replicas" in spec:
                    replicas = spec["replicas"]
                    found.setdefault("spec", {})["replicas"] = replicas
                    found.setdefault("status", {}).update({
                        "replicas": replicas,
                        "readyReplicas": replicas,
                        "updatedReplicas": replicas,
                        "availableReplicas": replicas,
                    })
                if "template" in spec:
                    annotations = (spec["template"].get("metadata", {}) or {}).get("annotations", {})
                    found.setdefault("metadata", {}).setdefault("annotations", {}).update(annotations)
        self.traffic("PATCH", path, "scale=%s applied=%s body=%s" % (
            is_scale, bool(found), json.dumps(patch, separators=(",", ":"))[:160]))
        if found:
            return self.send_json(200, found)
        return self.send_json(404, {"kind": "Status", "status": "Failure", "code": 404,
                                    "message": "not found: " + path})

    def _write_object(self, method, replace):
        """POST creates, PUT replaces: the demo keeps the manifest so the next
        sync shows the object Cairn just wrote, instead of a canned 201."""
        path = urlparse(self.path).path.rstrip("/")
        body = self.body_json()
        if replace:
            _, kind, namespace, name, _ = split_object(path)
        else:
            kind, namespace = collection_for(path)
            name = None
        if not kind or not isinstance(body, dict) or not body:
            return self.send_json(400, {"kind": "Status", "status": "Failure", "code": 400,
                                        "message": "unsupported write path: " + path})
        metadata = body.get("metadata") or {}
        name = metadata.get("name") or name
        if not name:
            return self.send_json(422, {"kind": "Status", "status": "Failure", "code": 422,
                                        "message": "metadata.name is required"})
        namespace = metadata.get("namespace") or namespace
        if namespace:
            metadata["namespace"] = namespace
        metadata["name"] = name
        metadata.setdefault("uid", "%s:%s:%s" % (kind, namespace or "", name))
        metadata.setdefault("creationTimestamp",
                            datetime.now(timezone.utc).isoformat(timespec="seconds")
                            .replace("+00:00", "Z"))
        metadata["resourceVersion"] = str(int(time.time() * 1000))
        body["metadata"] = metadata
        body.setdefault("apiVersion", "v1")
        body.setdefault("kind", kind)
        with LOCK:
            found = find_object(kind, namespace, name)
            if replace and not found:
                return self.send_json(404, {"kind": "Status", "status": "Failure", "code": 404,
                                            "message": "not found: " + path})
            if not replace and found:
                return self.send_json(409, {"kind": "Status", "status": "Failure", "code": 409,
                                            "message": "already exists: " + path})
            if found:
                STATE[kind].remove(found)
            STATE.setdefault(kind, []).append(body)
        self.traffic(method, path, "kind=%s name=%s" % (kind, name))
        return self.send_json(200 if replace else 201, body)

    def do_POST(self):
        return self._write_object("POST", False)

    def do_PUT(self):
        return self._write_object("PUT", True)


class Server(QuietServer):
    """Use the quiet base so client-closed watches do not print tracebacks."""
    pass


def write_kubeconfig(path, port):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        "apiVersion: v1\n"
        "kind: Config\n"
        "current-context: %s\n"
        "clusters:\n"
        "- name: %s\n"
        "  cluster:\n"
        "    server: http://127.0.0.1:%d\n"
        "contexts:\n"
        "- name: %s\n"
        "  context:\n"
        "    cluster: %s\n"
        "    user: %s\n"
        "    namespace: default\n"
        "users:\n"
        "- name: %s\n"
        "  user:\n"
        "    token: %s\n" % (CONTEXT, CONTEXT, port, CONTEXT, CONTEXT, CONTEXT, CONTEXT, TOKEN),
        encoding="utf-8",
    )


def drift():
    """Change server-side state now and then so the 3s poll is observable."""
    while True:
        time.sleep(15)
        with LOCK:
            pods = STATE.get("Pod", [])
            if not pods:
                continue
            target = pods[0]
            target["status"]["phase"] = "Pending" if target["status"]["phase"] == "Running" else "Running"
            print("[state] %s -> %s (the UI picks this up on its next poll)" % (
                target["metadata"]["name"], target["status"]["phase"]), flush=True)


def self_test(port):
    """Exercise every endpoint Cairn asks for, including a write, then exit."""
    import urllib.request

    base = "http://127.0.0.1:%d" % port

    def request(path, method="GET", payload=None):
        data = json.dumps(payload).encode() if payload is not None else None
        req = urllib.request.Request(
            base + path,
            data=data,
            method=method,
            headers={"Content-Type": "application/merge-patch+json"} if data else {},
        )
        with urllib.request.urlopen(req, timeout=5) as response:
            return json.loads(response.read().decode())

    checks = ["/version", "/api", "/api/v1", "/apis"]
    checks += ["/apis/" + version for version in GROUP_RESOURCES]
    checks += sorted(PATHS)
    checks += [
        "/apis/metrics.k8s.io/v1beta1/nodes",
        "/apis/metrics.k8s.io/v1beta1/pods",
    ]
    # A real log request; the JSON self-test helper cannot parse text, so check
    # it separately below.
    ok = True
    for path in checks:
        try:
            document = request(path)
            count = len(document.get("items", []))
            print("  OK   %-64s items=%d" % (path, count))
        except Exception as error:  # noqa: BLE001 - this is a diagnostic tool
            print("  FAIL %-64s %s" % (path, error))
            ok = False

    try:
        pod_name = STATE["Pod"][0]["metadata"]["name"]
        namespace = STATE["Pod"][0]["metadata"].get("namespace", "default")
        log_path = "/api/v1/namespaces/%s/pods/%s/log?tailLines=3&container=app" % (
            namespace, pod_name)
        with urllib.request.urlopen(base + log_path, timeout=5) as response:
            text = response.read().decode("utf-8")
        good = "INFO" in text and "\n" in text
        print("  %s   GET    %-57s %d bytes" % (
            "OK  " if good else "FAIL", log_path, len(text)))
        ok = ok and good
    except Exception as error:  # noqa: BLE001
        print("  FAIL GET logs %s" % (error,))
        ok = False

    scale_path = "/apis/apps/v1/namespaces/payments/deployments/ledger/scale"
    try:
        result = request(scale_path, "PATCH", {"spec": {"replicas": 4}})
        good = result.get("spec", {}).get("replicas") == 4
        print("  %s   PATCH %-57s replicas=%s" % (
            "OK  " if good else "FAIL", scale_path, result.get("spec", {}).get("replicas")))
        ok = ok and good
        # restore so the launched app sees the original value
        request(scale_path, "PATCH", {"spec": {"replicas": 2}})
    except Exception as error:  # noqa: BLE001
        print("  FAIL PATCH %s %s" % (scale_path, error))
        ok = False

    # A create and an edit over the same paths the UI uses (POST collection,
    # PUT object). Clean up afterwards so the launched demo starts unmodified.
    configmaps = "/api/v1/namespaces/default/configmaps"
    manifest = {
        "apiVersion": "v1",
        "kind": "ConfigMap",
        "metadata": {"name": "cairn-self-test", "namespace": "default"},
        "data": {"created_by": "self-test"},
    }
    try:
        created = request(configmaps, "POST", manifest)
        good = created.get("metadata", {}).get("name") == "cairn-self-test"
        print("  %s   POST  %-57s name=%s" % (
            "OK  " if good else "FAIL", configmaps,
            created.get("metadata", {}).get("name")))
        ok = ok and good
        edited = dict(created)
        edited["data"] = {"created_by": "put"}
        replaced = request(configmaps + "/cairn-self-test", "PUT", edited)
        good = replaced.get("data", {}).get("created_by") == "put"
        print("  %s   PUT   %-57s data=%s" % (
            "OK  " if good else "FAIL", configmaps + "/cairn-self-test",
            replaced.get("data", {}).get("created_by")))
        ok = ok and good
        request(configmaps + "/cairn-self-test", "DELETE")
    except Exception as error:  # noqa: BLE001
        print("  FAIL POST/PUT %s" % (error,))
        ok = False

    print("self-test: %s (%d endpoints + logs + PATCH + POST + PUT)" % (
        "PASS" if ok else "FAIL", len(checks)))
    return 0 if ok else 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, default=16443)
    parser.add_argument("--kubeconfig", default=None, help="where to write the generated kubeconfig")
    parser.add_argument("--launch", default=None, help="path to Cairn.exe; exit when it closes")
    parser.add_argument("--no-drift", action="store_true", help="keep all objects static")
    parser.add_argument("--self-test", action="store_true", help="check every endpoint and exit")
    args = parser.parse_args()

    root = Path(__file__).resolve().parent.parent
    kubeconfig = Path(args.kubeconfig) if args.kubeconfig else root / "dist" / ".cairn-live" / "kubeconfig"
    write_kubeconfig(kubeconfig, args.port)

    server = Server(("127.0.0.1", args.port), Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()

    if args.self_test:
        code = self_test(args.port)
        server.shutdown()
        return code

    if not args.no_drift:
        threading.Thread(target=drift, daemon=True).start()

    print("=" * 78)
    print("Cairn live-mode API endpoint  (local HTTP stand-in, not a real cluster)")
    print("  API        http://127.0.0.1:%d" % args.port)
    print("  kubeconfig %s" % kubeconfig)
    print("  context    %s" % CONTEXT)
    print("  objects    %d across %d kinds" % (
        sum(len(v) for v in STATE.values()), len(STATE)))
    print("Every request from Cairn is logged below. CPU/memory samples drift with")
    print("a sine wave; one pod changes phase every 15s so the 3s poll is visible.")
    print("=" * 78, flush=True)

    if args.launch:
        env = os.environ.copy()
        env["KUBECONFIG"] = str(kubeconfig)
        env["CAIRN_CONNECT"] = CONTEXT
        env.setdefault("CAIRN_WINDOW", "1440x880")
        print("[launch] %s  (KUBECONFIG + CAIRN_CONNECT=%s)" % (args.launch, CONTEXT), flush=True)
        try:
            process = subprocess.Popen([args.launch], env=env)
            process.wait()
        except OSError as error:
            print("[launch] failed: %s" % error, file=sys.stderr)
        finally:
            server.shutdown()
        return

    try:
        while True:
            time.sleep(1)
    except KeyboardInterrupt:
        print("\n[stop] shutting down", flush=True)
        server.shutdown()


if __name__ == "__main__":
    sys.exit(main())
