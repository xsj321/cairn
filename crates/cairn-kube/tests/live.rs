//! The live client, exercised against a real HTTP server.
//!
//! The server is a few dozen lines of `std::net` that answers the API paths the
//! sync loop asks for. That covers the parts that actually break in practice —
//! path construction, JSON decoding, snapshot replacement, error reporting —
//! without needing a cluster in CI.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;

use cairn_kube::client::KubeClient;
use cairn_kube::kubeconfig::KubeContext;
use cairn_kube::live;
use cairn_kube::store::Store;

/// Serve one response per path, `Connection: close`, for `requests` requests.
fn serve(routes: HashMap<String, String>, requests: usize) -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let routes = Arc::new(routes);
    let handle = thread::spawn(move || {
        for stream in listener.incoming().take(requests) {
            let Ok(mut stream) = stream else { continue };
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut request_line = String::new();
            if reader.read_line(&mut request_line).is_err() {
                continue;
            }
            // Drain headers.
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                    break;
                }
            }
            let path = request_line.split_whitespace().nth(1).unwrap_or("/");
            let path = path.split('?').next().unwrap_or(path).to_string();
            let (status, body) = match routes.get(&path) {
                Some(body) => ("200 OK", body.clone()),
                None => (
                    "404 Not Found",
                    format!(r#"{{"kind":"Status","message":"no route for {path}"}}"#),
                ),
            };
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });
    (format!("http://{addr}"), handle)
}

fn context_for(server: String) -> KubeContext {
    KubeContext {
        name: "test".into(),
        cluster: "test".into(),
        server,
        user: "tester".into(),
        namespace: "default".into(),
        token: Some("secret-token".into()),
        ca_path: None,
        ca_data: None,
        cert_path: None,
        cert_data: None,
        key_path: None,
        key_data: None,
        insecure: false,
        username: None,
        password: None,
        exec: None,
        auth_provider: None,
        file: None,
        base_dir: PathBuf::from("."),
    }
}

fn pod(name: &str, namespace: &str) -> String {
    format!(
        r#"{{"apiVersion":"v1","kind":"Pod","metadata":{{"name":"{name}","namespace":"{namespace}","uid":"uid-{name}","creationTimestamp":"2026-11-01T10:00:00Z","labels":{{"app":"{name}"}}}},"spec":{{"nodeName":"worker-1","containers":[{{"name":"app","image":"ghcr.io/cairn/{name}:1"}}]}},"status":{{"phase":"Running","containerStatuses":[{{"name":"app","ready":true,"restartCount":1,"state":{{"running":{{}}}}}}]}}}}"#
    )
}

#[test]
fn a_response_larger_than_ten_megabytes_is_read() {
    // ureq's `into_string` stops at 10 MiB; a real cluster's Pod list can
    // exceed that. The client must not turn a reachable cluster into a red
    // "transport: response too big" status because of it.
    let blob = "x".repeat(11 * 1024 * 1024);
    let body = format!(
        r#"{{"apiVersion":"v1","kind":"PodList","metadata":{{}},"items":[{{"metadata":{{"name":"large","namespace":"default","uid":"uid-large","labels":{{"blob":"{blob}"}}}}}}]}}"#
    );
    let mut routes = HashMap::new();
    routes.insert("/api/v1/pods".to_string(), body);
    let (server, join) = serve(routes, 1);
    let client = KubeClient::from_context(&context_for(server)).expect("client");
    let value = client.get("/api/v1/pods").expect("large body is parsed");
    assert_eq!(value["items"][0]["metadata"]["name"], "large");
    join.join().expect("server");
}

#[test]
fn the_client_lists_a_collection() {
    let mut routes = HashMap::new();
    routes.insert(
        "/api/v1/pods".to_string(),
        format!(
            r#"{{"kind":"PodList","items":[{},{}]}}"#,
            pod("ledger", "payments"),
            pod("gateway", "platform")
        ),
    );
    let (server, _handle) = serve(routes, 1);
    let client = KubeClient::from_context(&context_for(server)).expect("client");
    let items = client.list("/api/v1/pods").expect("list");
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["metadata"]["name"], "ledger");
}

#[test]
fn a_sync_pass_fills_the_store_and_replaces_stale_objects() {
    let mut routes = HashMap::new();
    routes.insert(
        "/api/v1/pods".to_string(),
        format!(
            r#"{{"kind":"PodList","items":[{}]}}"#,
            pod("ledger", "payments")
        ),
    );
    routes.insert(
        "/api/v1/nodes".to_string(),
        r#"{"kind":"NodeList","items":[{"apiVersion":"v1","kind":"Node","metadata":{"name":"worker-1","uid":"node-1","creationTimestamp":"2026-10-01T00:00:00Z"},"status":{"conditions":[{"type":"Ready","status":"True"}],"capacity":{"cpu_millis":16000,"memory_mib":65536}}}]}"#.to_string(),
    );
    routes.insert(
        "/apis/apps/v1/deployments".to_string(),
        r#"{"kind":"DeploymentList","items":[]}"#.to_string(),
    );
    routes.insert(
        "/api/v1/namespaces".to_string(),
        r#"{"kind":"NamespaceList","items":[]}"#.to_string(),
    );
    routes.insert(
        "/api/v1/services".to_string(),
        r#"{"kind":"ServiceList","items":[]}"#.to_string(),
    );

    // Every kind the sync loop asks for needs an answer, otherwise the pass
    // reports an error; the two kinds above are the ones we assert on.
    for kind in cairn_kube::api::SYNC_KINDS {
        if let Some(api) = cairn_kube::api::api_for(kind) {
            routes
                .entry(api.path(None))
                .or_insert_with(|| r#"{"items":[]}"#.to_string());
        }
    }

    let (server, _handle) = serve(routes, cairn_kube::api::SYNC_KINDS.len());
    let client = KubeClient::from_context(&context_for(server)).expect("client");

    let store = Store::new();
    // Two pre-existing pods: the pass must remove the one the server no longer
    // reports, which is what makes a snapshot sync correct.
    store.replace_kind(
        "Pod",
        vec![cairn_kube::object::Resource::parse(
            "Pod",
            serde_json::from_str(&pod("stale", "default")).unwrap(),
        )
        .unwrap()],
    );

    let (synced, error) = live::sync_once(&client, &store);
    assert_eq!(error, None, "the pass must be clean");
    assert!(synced >= 2, "pods and nodes, got {synced}");

    let pods = store.list("Pod", None);
    assert_eq!(pods.len(), 1, "the stale pod is gone");
    assert_eq!(pods[0].name, "ledger");
    assert_eq!(store.list("Node", None).len(), 1);
    assert_eq!(
        store.get_by("Node", None, "worker-1").unwrap().status(),
        "Ready"
    );
}

#[test]
fn a_missing_route_is_reported_not_panicked() {
    let routes = HashMap::new();
    let (server, _handle) = serve(routes, 1);
    let client = KubeClient::from_context(&context_for(server)).expect("client");
    let error = client.list("/api/v1/pods").unwrap_err();
    let text = error.to_string();
    assert!(text.contains("404"), "{text}");
    assert!(text.contains("no route"), "{text}");
}

#[test]
fn an_empty_server_is_a_configuration_error() {
    let mut context = context_for("http://127.0.0.1:1".into());
    context.server = String::new();
    assert!(KubeClient::from_context(&context).is_err());
}

#[test]
fn discovery_finds_custom_resources_and_skips_subresources() {
    let mut routes = HashMap::new();
    routes.insert("/api".to_string(), r#"{"versions":["v1"]}"#.to_string());
    routes.insert(
        "/api/v1".to_string(),
        r#"{"groupVersion":"v1","resources":[
            {"name":"pods","singularName":"pod","namespaced":true,"kind":"Pod","verbs":["get","list","watch"]},
            {"name":"pods/log","singularName":"","namespaced":true,"kind":"Pod","verbs":["get"]},
            {"name":"bindings","singularName":"binding","namespaced":true,"kind":"Binding","verbs":["create"]}
        ]}"#
        .to_string(),
    );
    routes.insert(
        "/apis".to_string(),
        r#"{"groups":[{"name":"example.com","preferredVersion":{"groupVersion":"example.com/v1","version":"v1"}}]}"#
            .to_string(),
    );
    routes.insert(
        "/apis/example.com/v1".to_string(),
        r#"{"groupVersion":"example.com/v1","resources":[
            {"name":"widgets","singularName":"widget","namespaced":true,"kind":"Widget","verbs":["get","list","watch"]},
            {"name":"widgets/status","singularName":"","namespaced":true,"kind":"Widget","verbs":["get","patch"]}
        ]}"#
        .to_string(),
    );

    let (server, _handle) = serve(routes, 8);
    let client = KubeClient::from_context(&context_for(server)).expect("client");
    let found = cairn_kube::client::discover(&client).expect("discovery");

    let kinds: Vec<&str> = found.iter().map(|d| d.kind.as_str()).collect();
    assert!(kinds.contains(&"Pod"), "{kinds:?}");
    assert!(kinds.contains(&"Widget"), "{kinds:?}");
    assert!(!kinds.contains(&"Binding"), "no list verb, not a collection");
    let widgets = found.iter().find(|d| d.kind == "Widget").unwrap();
    assert_eq!(widgets.prefix, "apis/example.com/v1");
    assert_eq!(widgets.plural, "widgets");
    assert!(widgets.namespaced);
}


#[test]
fn metrics_are_folded_onto_the_objects_they_belong_to() {
    let store = Store::new();
    store.replace_kind(
        "Pod",
        vec![cairn_kube::object::Resource::parse(
            "Pod",
            serde_json::from_str(&pod("ledger", "payments")).unwrap(),
        )
        .unwrap()],
    );

    let samples = vec![
        cairn_kube::metrics::MetricSample {
            kind: "Pod",
            namespace: Some("payments".into()),
            name: "ledger".into(),
            cpu_millis: 137,
            memory_mib: 412,
            rx_bps: Some(12_000),
            tx_bps: Some(3_000),
            containers: vec![cairn_kube::metrics::ContainerMetric {
                name: "app".into(),
                cpu_millis: 137,
                memory_mib: 412,
            }],
        },
        // A sample for an object we do not have must be ignored, not invented.
        cairn_kube::metrics::MetricSample {
            kind: "Pod",
            namespace: Some("payments".into()),
            name: "ghost".into(),
            cpu_millis: 1,
            memory_mib: 1,
            rx_bps: None,
            tx_bps: None,
            containers: vec![],
        },
    ];

    let applied = store.apply_metrics(&samples);
    assert_eq!(applied, 1);
    let pod_object = store.get_by("Pod", Some("payments"), "ledger").unwrap();
    assert_eq!(
        cairn_kube::object::jint(&pod_object.raw, "metrics.network_rx_bps"),
        Some(12_000)
    );
    assert_eq!(
        cairn_kube::object::jint(&pod_object.raw, "metrics.network_tx_bps"),
        Some(3_000)
    );
    assert_eq!(cairn_kube::object::jint(&pod_object.raw, "metrics.cpu_millis"), Some(137));
    assert_eq!(cairn_kube::object::jint(&pod_object.raw, "metrics.memory_mib"), Some(412));
    assert_eq!(
        cairn_kube::object::jint(&pod_object.raw, "metrics.containers.app.cpu_millis"),
        Some(137)
    );
    assert!(store.get_by("Pod", Some("payments"), "ghost").is_none());
}

#[test]
fn a_provider_metric_survives_the_next_object_snapshot() {
    let store = Store::new();
    let with_metrics = serde_json::json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": {"name": "ledger-0", "namespace": "payments", "uid": "uid-ledger-0"},
        "spec": {},
        "metrics": {"cpu_millis": 42, "memory_mib": 7}
    });
    let fresh = serde_json::json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": {"name": "ledger-0", "namespace": "payments", "uid": "uid-ledger-0"},
        "spec": {}
    });
    store.replace_kind(
        "Pod",
        vec![cairn_kube::object::Resource::parse("Pod", with_metrics).expect("pod")],
    );
    // The API never returns the overlay, so a snapshot must not erase it.
    store.replace_kind(
        "Pod",
        vec![cairn_kube::object::Resource::parse("Pod", fresh).expect("pod")],
    );
    let resource = store.get_by("Pod", Some("payments"), "ledger-0").expect("pod");
    assert_eq!(
        cairn_kube::object::jint(&resource.raw, "metrics.cpu_millis"),
        Some(42)
    );
    assert_eq!(
        cairn_kube::object::jint(&resource.raw, "metrics.memory_mib"),
        Some(7)
    );
}

#[test]
fn watch_events_reach_the_callback_before_the_stream_closes() {
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex, mpsc};

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let (delivered_tx, delivered_rx) = mpsc::channel::<()>();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let mut reader = BufReader::new(stream.try_clone().expect("clone"));
        let mut request_line = String::new();
        reader.read_line(&mut request_line).expect("request");
        loop {
            let mut header = String::new();
            if reader.read_line(&mut header).unwrap_or(0) == 0 || header.trim().is_empty() {
                break;
            }
        }
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n",
            )
            .expect("headers");
        let first = format!(
            "{{\"type\":\"ADDED\",\"object\":{}}}\n",
            pod("streamed", "default")
        );
        let chunk = format!("{:x}\r\n{}\r\n", first.len(), first);
        stream.write_all(chunk.as_bytes()).expect("first chunk");
        stream.flush().expect("flush");
        // If the client waits for EOF before delivering events, this times out
        // and the watch callback is proven not to be streaming.
        let delivered_while_open = delivered_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .is_ok();
        let second =
            "{\"type\":\"BOOKMARK\",\"object\":{\"metadata\":{\"resourceVersion\":\"77\"}}}\n";
        let tail = format!("{:x}\r\n{}\r\n0\r\n\r\n", second.len(), second);
        stream.write_all(tail.as_bytes()).expect("tail");
        stream.flush().expect("flush tail");
        delivered_while_open
    });

    let client = KubeClient::from_context(&context_for(format!("http://{addr}"))).expect("client");
    let stop = AtomicBool::new(false);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_in_callback = seen.clone();
    client
        .watch(
            "/api/v1/namespaces/default/pods",
            "0",
            8,
            &stop,
            move |event| {
                seen_in_callback.lock().unwrap().push((
                    event.resource_version.clone(),
                    event.object["metadata"]["name"].as_str().map(str::to_string),
                ));
                let _ = delivered_tx.send(());
                Ok(())
            },
        )
        .expect("watch");
    assert!(
        server.join().expect("server"),
        "watch must deliver each frame while the connection is still open"
    );
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].1.as_deref(), Some("streamed"));
    assert_eq!(seen[1].0.as_deref(), Some("77"));
}
