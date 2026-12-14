//! The object store: one map of live objects, versioned for cheap change
//! detection, with the relationship indexes the UI asks for on every frame.
//!
//! The indexes live behind the same lock as the objects. A watch event therefore
//! cannot leave a UID in `by_node` after its object has gone, and a full relist
//! cannot publish a new snapshot before its indexes are ready.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::RwLock;

use crate::object::{Resource, Summary, jint, jstr, kind_info};

type UidSet = HashSet<String>;
type Identity = (String, String, String);

fn identity(resource: &Resource) -> Identity {
    (
        resource.kind.to_string(),
        resource.namespace.clone().unwrap_or_default(),
        resource.name.clone(),
    )
}

#[derive(Default)]
struct Index {
    by_identity: HashMap<Identity, String>,
    by_kind: HashMap<String, UidSet>,
    by_kind_namespace: HashMap<(String, String), UidSet>,
    pods_by_owner: HashMap<String, UidSet>,
    pods_by_node: HashMap<String, UidSet>,
}

impl Index {
    fn insert(&mut self, resource: &Resource) {
        let uid = resource.uid.clone();
        self.by_identity.insert(identity(resource), uid.clone());
        self.by_kind
            .entry(resource.kind.to_string())
            .or_default()
            .insert(uid.clone());
        if let Some(namespace) = &resource.namespace {
            self.by_kind_namespace
                .entry((resource.kind.to_string(), namespace.clone()))
                .or_default()
                .insert(uid.clone());
        }
        if resource.kind == "Pod" {
            if let Some(owner) = jstr(&resource.raw, "metadata.ownerReferences.0.uid") {
                self.pods_by_owner
                    .entry(owner.to_string())
                    .or_default()
                    .insert(uid.clone());
            }
            if let Some(node) = jstr(&resource.raw, "spec.nodeName") {
                self.pods_by_node
                    .entry(node.to_string())
                    .or_default()
                    .insert(uid);
            }
        }
    }

    fn remove(&mut self, resource: &Resource) {
        let uid = &resource.uid;
        self.by_identity.remove(&identity(resource));
        if let Some(uids) = self.by_kind.get_mut(resource.kind) {
            uids.remove(uid);
            if uids.is_empty() {
                self.by_kind.remove(resource.kind);
            }
        }
        if let Some(namespace) = &resource.namespace {
            let key = (resource.kind.to_string(), namespace.clone());
            if let Some(uids) = self.by_kind_namespace.get_mut(&key) {
                uids.remove(uid);
                if uids.is_empty() {
                    self.by_kind_namespace.remove(&key);
                }
            }
        }
        if resource.kind == "Pod" {
            if let Some(owner) = jstr(&resource.raw, "metadata.ownerReferences.0.uid") {
                if let Some(uids) = self.pods_by_owner.get_mut(owner) {
                    uids.remove(uid);
                    if uids.is_empty() {
                        self.pods_by_owner.remove(owner);
                    }
                }
            }
            if let Some(node) = jstr(&resource.raw, "spec.nodeName") {
                if let Some(uids) = self.pods_by_node.get_mut(node) {
                    uids.remove(uid);
                    if uids.is_empty() {
                        self.pods_by_node.remove(node);
                    }
                }
            }
        }
    }

    fn uids(&self, kind: &str, namespace: Option<&str>) -> Option<&UidSet> {
        match namespace {
            Some(namespace) => self
                .by_kind_namespace
                .get(&(kind.to_string(), namespace.to_string())),
            None => self.by_kind.get(kind),
        }
    }
}

#[derive(Default)]
struct State {
    resources: HashMap<String, Resource>,
    index: Index,
}

#[derive(Default)]
pub struct Store {
    state: RwLock<State>,
    version: AtomicU64,
}

impl Store {
    pub fn new() -> Arc<Store> {
        Arc::new(Store::default())
    }

    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }

    fn bump(&self) -> u64 {
        self.version.fetch_add(1, Ordering::AcqRel) + 1
    }

    fn insert_locked(state: &mut State, mut resource: Resource) {
        if let Some(previous) = state.resources.get(&resource.uid) {
            state.index.remove(previous);
        }
        // Metrics arrive from a different API and can land between two watch
        // events. Keep the overlay so an object update does not blank the chart.
        if resource.raw.get("metrics").is_none() {
            if let Some(metrics) = state
                .resources
                .get(&resource.uid)
                .and_then(|previous| previous.raw.get("metrics"))
                .cloned()
            {
                if let Some(object) = std::sync::Arc::make_mut(&mut resource.raw).as_object_mut() {
                    object.insert("metrics".into(), metrics);
                }
            }
        }
        state.index.insert(&resource);
        state.resources.insert(resource.uid.clone(), resource);
    }

    pub fn upsert(&self, resource: Resource) -> bool {
        let same = self
            .state
            .read()
            .resources
            .get(&resource.uid)
            .map(|existing| Arc::ptr_eq(&existing.raw, &resource.raw))
            .unwrap_or(false);
        if same {
            return false;
        }
        let mut state = self.state.write();
        Self::insert_locked(&mut state, resource);
        self.bump();
        true
    }

    pub fn upsert_many(&self, resources: impl IntoIterator<Item = Resource>) -> usize {
        let mut changed = 0;
        {
            let mut state = self.state.write();
            for resource in resources {
                Self::insert_locked(&mut state, resource);
                changed += 1;
            }
        }
        if changed > 0 {
            self.bump();
        }
        changed
    }

    /// Fold usage numbers onto the objects they belong to.
    ///
    /// Metrics arrive separately from objects (a different API, a different
    /// cadence), so they are merged here instead of replacing anything. The
    /// identity index is the one metrics use: kind + namespace + name.
    pub fn apply_metrics(&self, samples: &[crate::metrics::MetricSample]) -> usize {
        let mut applied = 0;
        let mut state = self.state.write();
        if state.resources.is_empty() || samples.is_empty() {
            return 0;
        }

        for sample in samples {
            let key = (
                sample.kind.to_string(),
                sample.namespace.clone().unwrap_or_default(),
                sample.name.clone(),
            );
            let Some(uid) = state.index.by_identity.get(&key).cloned() else {
                continue;
            };
            let Some(resource) = state.resources.get(&uid).cloned() else {
                continue;
            };
            let mut value = resource.raw.as_ref().clone();
            let containers: serde_json::Map<String, serde_json::Value> = sample
                .containers
                .iter()
                .map(|container| {
                    (
                        container.name.clone(),
                        serde_json::json!({
                            "cpu_millis": container.cpu_millis,
                            "memory_mib": container.memory_mib,
                        }),
                    )
                })
                .collect();
            let mut metrics = serde_json::json!({
                "cpu_millis": sample.cpu_millis,
                "memory_mib": sample.memory_mib,
                "containers": containers,
            });
            if let Some(rx) = sample.rx_bps {
                metrics["network_rx_bps"] = serde_json::json!(rx);
            }
            if let Some(tx) = sample.tx_bps {
                metrics["network_tx_bps"] = serde_json::json!(tx);
            }
            value["metrics"] = metrics;
            if let Some(parsed) = crate::object::Resource::parse(resource.kind, value) {
                // The identity and relationships are unchanged; only the
                // metrics overlay inside the raw object moved.
                state.resources.insert(uid, parsed);
                applied += 1;
            }
        }
        if applied > 0 {
            self.bump();
        }
        applied
    }

    /// Replace every object of one kind with a fresh snapshot, in one version
    /// bump, and report how many objects the snapshot had.
    pub fn replace_kind(&self, kind: &'static str, items: Vec<Resource>) -> usize {
        let count = items.len();
        {
            let mut state = self.state.write();
            // Read the provider overlay before removing the old objects: the
            // API never returns `metrics`, so losing it here would blank the
            // charts on every relist.
            let mut overlays: HashMap<String, serde_json::Value> = HashMap::new();
            if let Some(uids) = state.index.by_kind.get(kind).cloned() {
                for uid in uids {
                    if let Some(resource) = state.resources.remove(&uid) {
                        if let Some(metrics) = resource.raw.get("metrics").cloned() {
                            overlays.insert(uid, metrics);
                        }
                        state.index.remove(&resource);
                    }
                }
            }
            for mut resource in items {
                if resource.raw.get("metrics").is_none() {
                    if let Some(metrics) = overlays.remove(&resource.uid) {
                        if let Some(object) =
                            std::sync::Arc::make_mut(&mut resource.raw).as_object_mut()
                        {
                            object.insert("metrics".into(), metrics);
                        }
                    }
                }
                Self::insert_locked(&mut state, resource);
            }
        }
        self.bump();
        count
    }

    pub fn remove(&self, uid: &str) -> bool {
        let removed = {
            let mut state = self.state.write();
            state
                .resources
                .remove(uid)
                .map(|resource| {
                    state.index.remove(&resource);
                })
                .is_some()
        };
        if removed {
            self.bump();
        }
        removed
    }

    pub fn clear(&self) {
        let mut state = self.state.write();
        state.resources.clear();
        state.index = Index::default();
        self.bump();
    }

    pub fn get(&self, uid: &str) -> Option<Resource> {
        self.state.read().resources.get(uid).cloned()
    }

    pub fn get_by(&self, kind: &str, namespace: Option<&str>, name: &str) -> Option<Resource> {
        let state = self.state.read();
        let key = (
            kind.to_string(),
            namespace.unwrap_or_default().to_string(),
            name.to_string(),
        );
        state
            .index
            .by_identity
            .get(&key)
            .and_then(|uid| state.resources.get(uid))
            .cloned()
    }

    /// All objects of a kind, sorted by name, optionally filtered by namespace.
    pub fn list(&self, kind: &str, namespace: Option<&str>) -> Vec<Resource> {
        let state = self.state.read();
        let Some(uids) = state.index.uids(kind, namespace) else {
            return Vec::new();
        };
        let mut items: Vec<Resource> = uids
            .iter()
            .filter_map(|uid| state.resources.get(uid).cloned())
            .collect();
        items.sort_by(|a, b| a.name.cmp(&b.name));
        items
    }

    pub fn list_all(&self) -> Vec<Resource> {
        self.state.read().resources.values().cloned().collect()
    }

    pub fn count(&self, kind: &str) -> usize {
        self.state
            .read()
            .index
            .by_kind
            .get(kind)
            .map(UidSet::len)
            .unwrap_or(0)
    }

    pub fn namespaces(&self) -> Vec<String> {
        let state = self.state.read();
        let mut v: Vec<String> = state
            .index
            .by_kind
            .get("Namespace")
            .into_iter()
            .flat_map(|uids| uids.iter())
            .filter_map(|uid| state.resources.get(uid).map(|r| r.name.clone()))
            .collect();
        v.sort();
        v
    }

    /// Pods owned by one controller UID. Used by rollout and workload views.
    pub fn pods_by_owner(&self, owner_uid: &str) -> Vec<Resource> {
        let state = self.state.read();
        state
            .index
            .pods_by_owner
            .get(owner_uid)
            .into_iter()
            .flat_map(|uids| uids.iter())
            .filter_map(|uid| state.resources.get(uid).cloned())
            .collect()
    }

    /// Pods scheduled onto one node. Used by node detail charts and capacity.
    pub fn pods_by_node(&self, node: &str) -> Vec<Resource> {
        let state = self.state.read();
        state
            .index
            .pods_by_node
            .get(node)
            .into_iter()
            .flat_map(|uids| uids.iter())
            .filter_map(|uid| state.resources.get(uid).cloned())
            .collect()
    }

    pub fn summary(&self) -> Summary {
        let state = self.state.read();
        let mut summary = Summary::default();
        let mut pods_running = 0;
        for r in state.resources.values() {
            match r.kind {
                "Node" => {
                    summary.nodes_total += 1;
                    if r.status() == "Ready" {
                        summary.nodes_ready += 1;
                    }
                    summary.cpu_capacity += crate::object::node_cpu_capacity_millis(&r.raw);
                    summary.mem_capacity += crate::object::node_memory_capacity_mib(&r.raw);
                    summary.cpu_used += jint(&r.raw, "metrics.cpu_millis").unwrap_or(0);
                    summary.mem_used += jint(&r.raw, "metrics.memory_mib").unwrap_or(0);
                }
                "Pod" => {
                    summary.pods_total += 1;
                    let status = r.status();
                    if status == "Running" {
                        pods_running += 1;
                    }
                    if r.severity() == 2 {
                        summary.pods_failing += 1;
                    }
                }
                "Deployment" => {
                    summary.deployments += 1;
                    let ready = jint(&r.raw, "status.readyReplicas").unwrap_or(0);
                    let desired = jint(&r.raw, "spec.replicas").unwrap_or(0);
                    if ready < desired {
                        summary.deployments_unavailable += 1;
                    }
                }
                "Namespace" => summary.namespaces += 1,
                _ => {}
            }
        }
        summary.pods_running = pods_running;
        summary
    }

    /// Kinds present in the store, in the order of the built-in catalog.
    pub fn kinds_present(&self) -> Vec<&'static str> {
        let state = self.state.read();
        let mut kinds: Vec<&'static str> = Vec::new();
        for resource in state.resources.values() {
            if !kinds.contains(&resource.kind) {
                kinds.push(resource.kind);
            }
        }
        kinds.sort_by_key(|k| kind_info(k).map(|i| i.category as u8).unwrap_or(9));
        kinds
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pod(uid: &str, name: &str, namespace: &str, owner: &str, node: &str) -> Resource {
        Resource::parse(
            "Pod",
            json!({
                "apiVersion": "v1",
                "kind": "Pod",
                "metadata": {
                    "name": name,
                    "namespace": namespace,
                    "uid": uid,
                    "ownerReferences": [{"uid": owner}]
                },
                "spec": {"nodeName": node}
            }),
        )
        .unwrap()
    }

    #[test]
    fn identity_and_kind_queries_use_indexes() {
        let store = Store::new();
        store.upsert(pod("pod-1", "api-0", "payments", "rs-1", "node-a"));
        store.upsert(pod("pod-2", "api-1", "platform", "rs-1", "node-b"));

        assert_eq!(store.get_by("Pod", Some("payments"), "api-0").unwrap().uid, "pod-1");
        assert!(store.get_by("Pod", Some("other"), "api-0").is_none());
        assert_eq!(store.list("Pod", Some("payments")).len(), 1);
        assert_eq!(store.count("Pod"), 2);
    }

    #[test]
    fn pod_relationships_follow_upserts_and_deletes() {
        let store = Store::new();
        let first = pod("pod-1", "api-0", "payments", "rs-1", "node-a");
        let second = pod("pod-2", "api-1", "payments", "rs-1", "node-a");
        store.upsert(first.clone());
        store.upsert(second);

        assert_eq!(store.pods_by_owner("rs-1").len(), 2);
        assert_eq!(store.pods_by_node("node-a").len(), 2);

        store.remove("pod-1");
        assert_eq!(store.pods_by_owner("rs-1").len(), 1);
        assert_eq!(store.pods_by_node("node-a").len(), 1);

        // An update that moves a pod must withdraw it from the old node.
        store.upsert(pod("pod-2", "api-1", "payments", "rs-1", "node-b"));
        assert_eq!(store.pods_by_node("node-a").len(), 0);
        assert_eq!(store.pods_by_node("node-b").len(), 1);
    }

    #[test]
    fn full_relist_rebuilds_only_that_kinds_index() {
        let store = Store::new();
        store.upsert(pod("pod-1", "api-0", "payments", "rs-1", "node-a"));
        let service = Resource::parse(
            "Service",
            json!({
                "apiVersion": "v1",
                "kind": "Service",
                "metadata": {"name": "api", "namespace": "payments", "uid": "svc-1"}
            }),
        )
        .unwrap();
        store.upsert(service);

        store.replace_kind("Pod", vec![pod("pod-3", "api-2", "payments", "rs-2", "node-c")]);
        assert_eq!(store.count("Pod"), 1);
        assert_eq!(store.count("Service"), 1);
        assert_eq!(store.pods_by_owner("rs-1").len(), 0);
        assert_eq!(store.pods_by_node("node-c").len(), 1);
    }
}
