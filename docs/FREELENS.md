# Cairn and Freelens: a feature and design comparison

> Cairn `0.1.4-beta.8` · Freelens `2.1.0` · 2026-12-04
>
> This is a design review, not a parity checklist. The question is which of Freelens'
> decisions are worth borrowing **without** giving up the properties Cairn exists to
> demonstrate (the paper's reversible effects, declarative coeffects and component
> equality). Each recommendation says how it maps onto that model.

## 1. Short verdict

Freelens is a mature, Electron/React Kubernetes IDE with the ergonomics of a daily
driver: an interactive terminal everywhere, workload-level logs, per-cluster settings,
several metrics providers, a typed extension API and a catalog. Cairn is a smaller
Rust/gpui workbench built around a stricter component model; it already matches the
basic browsing/editing/Helm/port-forward loop, and it is ahead on sandboxed extensions
and a built-in multi-protocol AI assistant.

The gap is not "more resource kinds". It is the **investigation loop**: get into a
container, see all the logs that belong to a workload, understand why a pod cannot
start, and do it with the cluster's own settings. That is where Freelens spends its
complexity, and where Cairn currently stops at "one command at a time" and "one pod's
logs".

## 2. Feature matrix

Legend: ✅ first-class · 🟡 partial / delegated · ❌ absent · — not applicable.

| Area | Cairn | Freelens 2.1 | Note |
|---|---|---|---|
| kubeconfig discovery | ✅ `KUBECONFIG`, `~/.kube/config`, extra files named in Settings | ✅ files, folders, watch | No folder manager or change watcher yet. |
| Multiple clusters | ✅ sessions + hotbar, independent tabs | ✅ clusters + hotbar | Both keep per-cluster UI state. |
| Cluster identity (icon label/colour) | ❌ | ✅ | Freelens 2.1 lets a cluster carry a 4-character label and a colour. |
| Namespace filtering | ✅ all / one | ✅ filter, multi-select | Cairn's filter is a single `Option<String>`. |
| Resource browsing + CRDs | ✅ dynamic discovery | ✅ | Equivalent for the common path. |
| Column model | ✅ hide columns, fit to width + Pod Ports, Ingress Class, Node Kernel | ✅ resize/hide + more kind-specific columns | The three Freelens 2.1 columns are in; resizing is still absent. |
| Search / command palette | ✅ palette searches objects across sessions | ✅ | Cairn's cross-session object search is a genuine advantage. |
| YAML edit / Apply | ✅ real `PUT`, honest DEMO, last-applied section | ✅ | A diff against the live object is still absent. |
| Create from YAML | ✅ | ✅ form or YAML | Cairn is YAML-only by design. |
| Delete / scale / restart / rollback | ✅ | ✅ | Cairn also has CronJob suspend and run-now. |
| Logs | 🟡 single pod, follow/pause/previous/filter/container | ✅ + combined workload logs + default-container annotation | Freelens 2.1 opens one tab for all pods of a Deployment/StatefulSet/DaemonSet/Job/ReplicaSet, interleaved by time. |
| Exec / terminal | 🟡 real PTY over WebSocket (Kubernetes 1.30+); no SPDY fallback, no node shell or ephemeral debug | ✅ interactive PTY, shell/attach, node shell, ephemeral debug | Was the largest gap; the stream exists now, the variants do not. |
| Port forwarding | 🟡 local `kubectl port-forward` child process | ✅ native proxy/UI | Cairn manages it as a fiber with a real inverse, which is the right lifecycle. |
| Helm | 🟡 releases from Secrets; install/upgrade/rollback/uninstall via local `helm` | ✅ releases read from the API; bundled `helm` writes | Cairn fails honestly when `helm` is missing. |
| Metrics | 🟡 metrics-server, a configured endpoint, or service-convention discovery | ✅ Prometheus Operator, GKE Managed Prometheus, auto-detect | Cairn now finds an in-cluster Prometheus service and forwards it with kubectl; CR-based discovery and GKE managed endpoints are still absent. |
| Events | ✅ cluster and per object | ✅ | Equivalent. |
| Pod debug / node shell | ❌ | ✅ | `kubectl debug` ephemeral containers, configurable default image. |
| Secret certificate details | ✅ PEM subject, issuer, SANs, serial, validity | ✅ 2.1 | Expired and not-yet-valid certificates are flagged. |
| Copy values / last applied / managed fields | 🟡 copy + last applied | ✅ 2.1 | Managed fields are not shown; that needs a different annotation path. |
| Object relationship map | ❌ | 🟡 extension | Cairn's Composition inspector shows runtime fibers, not Kubernetes ownership. |
| RBAC access review | ❌ | ❌ | Neither has a full "can this subject do X" matrix; Lens puts it behind a paid plan. |
| Themes / accent / zoom | 🟡 dark and light | ✅ 8 file-based themes, accent colour, 67–200% zoom | Low risk, visible polish. |
| Per-cluster settings | ❌ | ✅ | Shell, node-shell image, metrics provider, proxy, kubectl path, icon. |
| HTTP/SOCKS proxy | ❌ | ✅ | Per cluster and global; also exported to terminals. |
| Extension API | 🟡 manifest panels + declarative `cairn.view`; WASM/native modules | ✅ typed React API: pages, detail items, menus, status bar, columns, stores, terminal/log tabs, catalog | Freelens is far more expressive; Cairn is far safer. |
| Extension distribution | 🟡 local manifests only | ✅ catalog + installer, npm/URL/tgz/dir, integrity check | Cairn has the loader and trust policy, not the discovery/distribution layer. |
| Extension trust | ✅ WASM sandbox, SHA-256 pins, Authenticode for DLLs | 🟡 full Node/Electron trust, Electron `safeStorage` for extension credentials | Cairn's boundary is stronger; Freelens' ecosystem is larger. |
| Watch vs polling | 🟡 polling snapshots | ✅ watches + indexes | Cairn documents polling as a deliberate simplification; it becomes the limit on large clusters. |
| Offline demo cluster | ✅ deterministic simulator | ❌ | Cairn can demonstrate and test without a cluster. |
| Built-in AI | ✅ BYOK, four wire protocols, context attachment, gated actions | 🟡 extension | Cairn's is a first-party component; Freelens relies on an extension. |
| Telemetry / account | ✅ none | ✅ none required | Both are local-first. |

## 3. Design lessons worth borrowing

### 3.1 A terminal is a workspace, not a command box

Freelens treats the terminal as a first-class dock tab: pod shell, attach to a process,
node shell through a privileged pod, and `Debug…` which adds an ephemeral container and
opens a terminal on it. It also lets the shell be configured (PowerShell, WSL, `/bin/sh`)
and keeps tabs alive while navigating.

Cairn now has the byte stream: the terminal upgrades `/pods/<pod>/exec` to WebSocket
(`v4.channel.k8s.io`) and runs a VT emulator with resize on channel 4, so `top`, `vim` and an
interactive shell work on Kubernetes 1.30+. Still missing from the list below: a reader-side
SPDY fallback for older API servers, a real xterm-class emulator with selection/copy, and the
node-shell / `Debug…` variants that reuse this surface with another target.

What to borrow:

- A real byte stream: `POST .../pods/<pod>/exec` upgraded over WebSocket
  (`v4.channel.k8s.io`, first byte = channel 0/1/2/3) with SPDY as a fallback for older
  clusters; resize events on channel 4.
- A terminal emulator surface (xterm-class) with scrollback, selection and copy.
- Node shell and `Debug…` as the same surface with a different target; the debug image
  belongs in per-cluster settings.
- Lifecycle: one terminal = one fiber. Opening installs the stream; closing or retiring
  the fiber sends the close frame, kills the socket and joins the reader. This is exactly
  the paper's effect/inverse shape, and it makes "close the tab" a real inverse rather
  than a best-effort kill.
- If `kubectl` is the only available transport, keep it as a fallback, not the design.

### 3.2 Logs should answer "what is this workload doing", not "what did this pod print"

Freelens 2.1 opens one log tab for all pods of a workload, interleaved by time and
coloured per pod; it follows the `kubectl.kubernetes.io/default-container` annotation and
adds download/copy. Cairn's log pane is a good single-pod viewer (follow, pause, previous
container, level counts, filter) but stops there.

What to borrow:

- A `LogSource` that can be a pod, a container, or a workload (selector → pods).
- Merge by timestamp, with a bounded per-pod buffer and a visible "N pods, M lines"
  header; keep the existing filter/level machinery.
- Resolve the default container from the annotation, and offer it first in the chip row.
- Download/export and copy-selection; they are small and used constantly.
- Keep the existing honesty: `pods/log` failure is shown, never fabricated.

### 3.3 Per-cluster settings belong to the cluster component

Freelens gives each cluster a General settings pane: display name, icon label/colour,
default namespace, terminal shell, node-shell image, metrics provider, proxy, kubectl
path. Cairn has one global Settings page and a namespace filter.

What to borrow, mapped to Cairn:

- A `ClusterPreferences` value owned by the cluster component's `Entry.config`, not a
  global singleton: `{label, color, default_namespace, shell, node_shell_image, proxy,
  metrics_provider}`.
- Changing it is an in-place `Entry.config` update; the loader re-renders the affected
  panes without rebuilding the list (the paper's declarative coordination rule).
- Persist it per kubeconfig context, next to the AI config, and keep it out of the
  cluster.
- Start with label/colour/default namespace/shell; proxy and metrics provider follow the
  transport work.

### 3.4 Metrics are a provider, not a hard-coded API

Freelens supports several metric providers and auto-detects them: Prometheus Operator,
GKE Managed Prometheus, and the older Lens Metrics stack. Cairn now has the provider seam:
`cairn.metrics/provider@1` is a coeffect published by an ordinary component, with
metrics-server as the built-in source and `cairn.prometheus/metrics@1` as the first external
one. The Prometheus component reuses the kubeconfig's cluster handle, queries the HTTP API
with an optional bearer token, and publishes pod samples plus node sums; a generation guard
makes handover between providers safe, and the store keeps the metrics overlay across object
snapshots. Configuring an endpoint in Settings retires the built-in poller in place, without
rebuilding the cluster fiber.

Cairn now closes part of that gap with service-convention discovery: it lists Services,
recognises `prometheus-k8s`, `prometheus-operated`, `prometheus-server`, and the
`app.kubernetes.io/name=prometheus` label, then starts a `kubectl port-forward` child owned by
the provider fiber and verifies the endpoint with a real query before taking over. Failure is
reported in Settings and leaves metrics-server in charge. Still different: no
`monitoring.coreos.com` introspection, no GKE Managed Prometheus, no recording rules, and the
forward requires `kubectl` on the machine.
- The provider is a component: loading it installs the client; retiring it cancels
  in-flight queries. That is a clean demonstration of coeffect/provider identity.

### 3.5 Kubeconfig is a managed source

Freelens adds kubeconfig files and folders, watches them, and has fixed real-world
parsing cases (UTF-16 with BOM, colons in file names, custom paths). Cairn reads
`KUBECONFIG` and `~/.kube/config` at startup and refreshes contexts only through Settings.

What to borrow:

- "Add kubeconfig file / folder" in Settings; store the list in preferences.
- Watch the files; when one changes, re-discover and reconcile the context list in place.
- Keep Cairn's existing strengths: exec plugins, relative path resolution, per-field error
  reporting, partial reads.
- Add the UTF-16/BOM path; PowerShell 5.1 writes it by default on Windows.

### 3.6 Do not make a CLI the only transport

Freelens bundles `kubectl` and `helm`, downloads a `kubectl` matching the cluster's minor
version, and runs its own Kubernetes proxy. Cairn shells out to whatever is on `PATH` for
exec, port-forward and Helm writes, and says so when the binary is missing. That honesty
is good; the dependency is not.

What to borrow:

- Native exec and port-forward over the existing rustls connection (WebSocket first,
  SPDY fallback). This also unlocks the real terminal.
- A Helm path that either implements template + three-way merge or bundles a verified
  `helm`; do not leave the user to discover a missing CLI at the moment they need it.
- Show the resolved tool and version in Settings; a version mismatch is a diagnostic, not
  a silent failure.

### 3.7 Extension platform: typed slots, distribution, and a boundary

Freelens v2 has a typed, frozen extension contract with many contribution points:
cluster/global pages, sidebar items, top bar/status bar, object detail panels, object menu
actions, workload overview sections, preference tabs, catalog categories, command-palette
commands, terminal/log tabs, stores and a per-extension credential store. It also has an
installer (npm, URL, tgz, directory) with integrity checks and a catalog.

Cairn has a manifest with `panels` and a declarative `cairn.view` renderer, plus native
and WASM modules. It is a stronger security model and a much smaller surface.

What to borrow, without copying arbitrary React injection:

- Add **declarative contribution slots** to the manifest:
  `detailSections` (a view tree rendered inside the object drawer), `rowActions` (a
  command plus a confirmation policy), `statusItems`, `paletteCommands`, and
  `logSources`. Each is data; the host owns layout, theming and execution.
- Add a catalog/installer with a signed index, version pinning and the existing
  `trust.json` policy; install/uninstall must be a reversible effect (files, entry,
  bindings, cache).
- Keep the boundary: no `eval`, no host pointers, no arbitrary DOM; WASM stays the
  default for third-party code.
- Copy the **contract discipline** (versioned, frozen, tested by porting real extensions),
  not the Electron privilege model.

### 3.8 Scale with watches and indexes

Freelens 2.1 added indexes for pods by workload/node/namespace/PVC and replaced store
scans in list and lookup paths. Cairn now does the same for the relationships it uses:

- A watch per kind starts from the list's `resourceVersion`. `410 Gone` relists before
  watching again; a watch that is refused or breaks repeatedly falls back to polling for
  that kind, and the status bar reports the real mix.
- Each watch connection is bounded, and the watcher threads are joined when the cluster
  component unloads. No watcher state is a global singleton.
- The store indexes objects by identity, kind, namespace, owner and node. `get_by`, `list`,
  counts and the node's pod rollup no longer scan the whole snapshot.
- A PVC-specific relationship index is not implemented yet; namespace and identity cover
  the current UI paths. This remains a scalability fix rather than a visible feature.

### 3.9 Small ergonomics compound

Freelens 2.1 added copy buttons on detail values, Last Applied Configuration, managed
fields, secret certificate parsing, Pod Ports/Ingress Class/Node Kernel Version columns,
the default-container annotation, theme files with accent/zoom, and "close tabs to the
left".

Cairn has taken the cheap subset: copy buttons on every detail value, the last-applied
YAML section, Pod Ports / Ingress Class / Node Kernel columns, and X.509 parsing for TLS
Secrets (`x509-parser`, subject, issuer, SANs, serial and validity, flagged when expired or
not yet valid). Still on this list: the default-container annotation, theme files/accent
and managed fields. Copy ids are derived from the value so GPUI hit-testing stays stable
across repaints.

### 3.10 Access review is an opening, not a gap to copy

Neither Freelens nor Cairn answers "can this ServiceAccount delete this object?" inline;
Lens sells a Security Center for part of it. Cairn already has the authenticated client
and the object context, and `SelfSubjectAccessReview` / `SubjectAccessReview` are cheap.

What to borrow from the idea, not the product:

- A "Can I…?" section on every detail drawer: delete, patch, scale, exec, get logs, for
  the current identity and, optionally, a chosen subject.
- Show the API server's own answer and reason; never infer RBAC from role YAML.
- This is a differentiator that fits the paper's honesty rule: the UI reports what the
  cluster actually permits.

## 4. What not to copy

- **Full-trust extensions.** Freelens extensions are Node/Electron code with the user's
  privileges. Cairn's WASM boundary and pinned hashes are a deliberate advantage; do not
  trade them for ecosystem size.
- **Arbitrary UI injection.** Freelens lets an extension render React at named extension
  points. Cairn's declarative views are less expressive but keep layout, theming and
  lifecycle under the host; extend the slots, not the injection surface.
- **Global observable stores.** MobX singletons and host globals are the opposite of
  context-mediated state. Keep dependencies in `inject` and provider identity.
- **Account, telemetry, paid cloud.** Freelens is local-first; Cairn should stay that way.
- **`kubectl` as the architecture.** Shelling out is a useful fallback and a good
  diagnostic, not the transport.
- **Clone the whole preferences surface.** Copy the per-cluster settings that change
  behaviour; skip cosmetic settings that add state without solving a problem.

## 5. Suggested order

No dates; this is an order of value per unit of risk.

**P0 — close the investigation loop**

1. Interactive terminal over WebSocket/SPDY, with node shell and `Debug…`; keep
   `kubectl` as fallback.
2. Workload-level combined logs, default container, download/copy.
3. Per-cluster settings: label/colour, default namespace, shell, node-shell image.
4. ~~Metrics provider abstraction + a Prometheus component.~~ **Done**, minus discovery.
5. ~~Copy buttons, last-applied YAML, secret certificate view, Pod Ports/Ingress Class
   columns.~~ **Done**.

**P1 — make it scale and extend**

6. Watch-based sync + relationship indexes (keep polling fallback).
7. Kubeconfig file/folder manager with change watching.
8. Manifest contribution slots (detail sections, row actions, status items, palette
   commands) and an extension catalog/installer with a signed index.
9. Access review ("Can I…?") on the detail drawer.
10. Theme files, accent colour, zoom.

**P2 — differentiation**

11. Kubernetes object relationship map (owner refs, Service→Pod, Ingress→Service,
    PVC→Pod), separate from the Composition inspector.
12. Helm chart catalog and values editing with schema validation.
13. Multi-window or split panes.
14. Auto-update with signature verification.

## 6. Sources

- Freelens 2.1.0 release notes (2026-11-21):
  <https://github.com/freelensapp/freelens/releases/tag/v2.1.0>
- Freelens README and documentation:
  <https://github.com/freelensapp/freelens> · <https://freelens.app>
- Freelens extension API reference (v2), capabilities and limitations:
  <https://freelensapp.github.io/docs/extensions/reference>
- Cairn scope and boundaries: `README.md` §"Scope and boundaries"; implementation:
  `crates/cairn-app`, `crates/cairn-kube`, `crates/cairn-ext`.
