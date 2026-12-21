# Architecture: turning the paper into a product

> Paper: *A Programming Paradigm for Spatiotemporal Composability*
> Implementation: `crates/cairn-core` (the runtime), `crates/cairn-app` (the first application)

## 1. Two dimensions, two mechanisms

The paper splits "dynamic composition" into two orthogonal dimensions and gives each one a
runtime mechanism:

| dimension | question | mechanism | code |
|---|---|---|---|
| time | When a component is removed, can its changes to the shared environment be **fully retracted**? | reversible effects: every transformation carries an inverse held by the runtime | `effect.rs` / `Context::effect` |
| space | Can **dependencies** between components be declared, discovered and responded to? | reactive coeffects: declare `inject`, and each context change is classified against the declaration as activating / deactivating / irrelevant | `fiber.rs` / `Runtime::notify` |

Both meet in one place: **the context**. Every effect and every coeffect is mediated by the
context, so the runtime sees everything. This is what the paper calls the context paradigm,
and it is why Cairn has no cleanup code.

### 1.1 Reversible effects (§3.1, Algorithm 1)

```rust
ctx.effect(|scope| {
    let subscription = store.subscribe(callback);
    scope.on_dispose(move || subscription.drop());
});
```

- Each inverse recorded inside the effect body is folded into a composite inverse by **knot
  composition** `(f₁,g₁)∘(f₂,g₂) = (f₁∘f₂, g₂∘g₁)`, so the restoration order is LIFO.
- The composite is pushed onto the context's accumulator and held by the runtime — not by the
  caller. A `Disposer` is only a handle for withdrawing early, and triggering it twice is
  harmless (an armed flag guarantees at most one execution).
- Disposing the context empties the accumulator. A parent's effect contains the
  instantiation of its children, so **cascading is structural** and no child traversal is
  needed.

Code: `crates/cairn-core/src/effect.rs`, `context.rs::effect/drain`.

### 1.2 Reactive coeffects (§3.2, Algorithms 2/3)

A component declares the keys it needs:

```rust
Component::builder("kube:catalog")
    .inject(["cluster"])
    .apply(|ctx, _| { /* read cluster, provide catalog */ })
```

The fiber's target view `target(γ,n)` is a summary of "which fiber currently provides each
declared key". Three things make it useful:

1. **Comparison by provider identity, not by value**: `FiberId` is monotonic and never reused,
   so when a provider is replaced — even by one with an equal value — its dependents are
   reloaded for certain.
2. **Change propagation**: `Runtime::notify` wakes only the fibers that declared that key and
   resolve to the same realm; the rest are undisturbed. A neutral change (the resolution did
   not change) causes no action at all.
3. **Teardown order**: on unload a fiber marks itself `Unloading` (it no longer provides),
   notifies its dependents, waits for them to finish retiring, and only then runs its own
   inverses — so a dependent still reads the very binding it was loaded with while it is
   retiring (Theorem 70). This is asserted in
   `dependents_tear_down_before_their_provider_and_still_read_it`.

### 1.3 Isolation and interception (§3.2.3)

`ctx.isolate(key)` derives a child context that overrides the realm mapping of a single key;
`ctx.intercept(key, meta)` overrides metadata. Restoration is implicit — dropping the child
context is enough, there is no inverse to run. Cairn uses this for "the same resource with
independent state in two panels". Multi-cluster does **not** use isolate: two clusters have no
shared `cluster` provider to override, so each is a root context of its own (see 1.5).
Isolation there is constructed, not overridden.

### 1.4 The declarative loader (§5.2)

`crates/cairn-core/src/loader.rs`:

- `Entry { id, component, config, disabled, children }` — the single source of truth;
- `Loader::render(&entries)` — reconcile by key: create, rebuild, unload (children before
  parents), keep what did not change;
- `Loader::hot_swap(path)` — transactional hot replacement: on failure it rebuilds from the
  previous configuration and never stops half-replaced (the in-process version of
  Algorithm 10).

The configuration Cairn starts with is two lines:

```rust
Entry::new("cluster", cluster_component(), ClusterConfig { source }),
Entry::new("catalog", catalog_component(), ()),
```

Each open panel adds one more `ui:pane` fiber.

### 1.5 Sessions: multi-cluster is multiple root contexts

A **session** (an item in `Cairn::sessions`) holds a root `Context`, a `Loader`, its entries,
its tabs, its detail drawer and its assistant. Exactly one session is mounted on the window at
a time; the others are **docked but alive** — their fibers, watches and stores were never
unloaded, they are simply waiting for you to switch back.

- **Switching**: swap the mounted workspace with the one in the target slot. No reconnect, no
  fiber rebuild, no lost tabs or drawers; the session you switched away from keeps syncing its
  own cluster.
- **Opening**: `+` builds a new root context from a kubeconfig context (or a simulated
  cluster); key spaces are not shared.
- **Closing**: retire that session's pane fibers, then unload cluster / catalog / extensions
  with an empty configuration, `loader.render(&[])`, so each runs its own inverses, and
  finally call `ctx.dispose()`. Everything returns to zero LIFO; nothing keeps polling in the
  background.

This is also why multi-cluster is not "two cluster components in one context": that would need
per-key namespacing, whereas splitting contexts per session makes isolation **constructive** —
two sessions simply have no mutable state in common. The cost is that switching swaps the
mounted objects; the benefit is that no panel, extension or AI session has to know that
multi-cluster exists.

Command-palette search across sessions: `palette_hits` walks each session's store in turn, a
hit carries its session title, and selecting one calls `switch_session` before opening the
object. On a tie the current session wins — typing a name should not drag the operator away
from the cluster they are looking at. No new shared state is introduced: the search only
**reads** each session's own store, and switching still goes through the swap path above.

### 1.6 Window preferences do not enter the context

"Which column is hidden" is not domain state: no object in the cluster changes because of it,
and no panel should declare a dependency on it. So it does not go into `Context`; like the
theme it belongs to the window, persisted in `%APPDATA%\cairn\ui.json` (or
`$XDG_CONFIG_HOME/cairn/ui.json`, overridable with `CAIRN_CONFIG_DIR`). Writing the file is
best-effort: if it cannot be read or written, the default columns are used and the workbench
opens anyway — a read-only user directory must not stop the IDE from starting.

That boundary is deliberate: putting pure UI preferences into the context would make "hide one
column" send a pointless wake-up to every fiber that injects the same key, and would turn an
architecture document about composability into a document that serves pixels.

## 2. What happens on one click in the interface

Opening the "Pods" panel:

1. `Cairn::open` creates a gpui entity (the view), then `mount_pane` calls `use_component` in
   the root context.
2. That pane fiber injects `["cluster", "catalog"]`. Both are present → the fiber becomes
   `Active` and installs a marker binding.
3. When the view renders it takes the store from `workspace.cluster()` and reads the version
   number to decide whether to rebuild its row cache.

Closing the panel:

1. `fiber.retire()` → state `Unloading` → notify dependents (there are none) → run the
   accumulated inverses → `Inactive`.
2. The view entity is dropped along with the tab and its binding disappears. No leak, no
   background thread.

Disabling the cluster component (the button in the Composition panel):

1. The loader marks the `cluster` entry `disabled` and reconciles → the cluster fiber unloads
   and withdraws the `cluster` binding;
2. `notify` wakes every fiber that declared `cluster` (catalog and all panels) → their target
   view becomes ⊥;
3. the dependents retire in turn, the lists in the interface become "not connected", and **the
   process is still running**;
4. re-enabling → the loader rebuilds the fiber → the binding reappears → dependents reload
   themselves and the data is back on screen.

This chain is the desktop-IDE equivalent of Koishi's "disable a plugin" in paper §5.3.

## 3. Why performance is structural

- **Virtualisation**: every long list goes through `uniform_list` with a fixed 30px row height
  and renders only the rows in the viewport. Scrolling 5000 pods costs the same as scrolling 5.
- **Invalidation by version number**: the store increments a version on each change; the window
  has a single 220 ms pump and does not repaint when the version is unchanged. There are no N
  subscribers waking each other.
- **No allocation on the render critical path**: the row cache (`Arc<Vec<Row>>`) is rebuilt only
  when the store version, the namespace or the filter text changes.
- **Not restarting costs nothing**: toggling a panel touches no global state, reconnects
  nothing, and re-reads no configuration.

## 3.5 Where the data comes from

`cairn-kube` has two data paths, and the interface has no idea which one it is looking at:

| | simulated cluster `mock.rs` | real cluster `client.rs` + `live.rs` |
|---|---|---|
| source | generated in-process, drifts every 1.2 s | kubeconfig → credential (certificate / token / `exec` plugin) → rustls (mTLS) → API server |
| sync | writes the store directly | one initial list per kind, then per-kind watch streams; `410 Gone` relists; refused/broken watches fall back to polling |
| types | 22 built in | built-ins plus CRDs discovered from `/api` and `/apis` (`intern`ed into `&'static str`) |
| writes | mutate the local snapshot (Apply/Create go through `store.upsert`) | DELETE / `/scale` merge-patch / `restartedAt` annotation / rollout undo PUT / `pods/log` GET / create POST / replace PUT |
| metrics | `tick()` drifts every 1.2 s, writing `metrics.*` and `metrics.containers.<name>` | metrics-server by default, or a provider component; folded onto objects after each sync round (totals plus per container); absent → the cards say why |
| Helm | the 7 revisions seeded into the mock | real `helm.sh/release.v1` Secrets |

Both paths are exposed through the same `ClusterHandle` (store + status + optional client), so
panels, Catalog and the Composition inspector distinguish them in not one line of code.

The live sync plane keeps watch cursors and fallback state local to each per-kind thread; no
global watcher registry enters the context. `ConnectionStatus.sync` reports the real data path
(`watch · 24 kinds`, `polling · 2 kinds`, or a mix), so a proxy that refuses a watch is never
shown as streaming. Shutdown sets one stop flag and joins every watcher: unload really does
return the connection to zero. The store keeps identity, kind, namespace and Pod relationship
indexes behind the same lock as the objects, so `get_by`, `list`, node rollups and owner lookups
no longer scan every object on every repaint.

Credentials are resolved once, before the first request, from whatever the kubeconfig declares:
a client certificate (relative paths resolved against the kubeconfig's own directory), a bearer
token, basic auth, an `auth-provider`'s stored token, or an `exec` plugin run as a child process
with `KUBERNETES_EXEC_INFO` and a 60 s deadline (`CAIRN_EXEC_TIMEOUT_SECS` overrides it within
5–600 s; a CLI started through a Scoop shim on Windows can need tens of seconds on a cold
start or while refreshing an SSO session). A plugin stopped at its deadline gets up to two
fresh attempts, because the first run usually warms the CLI's own caches; configuration
errors, non-zero exits and missing binaries are reported at once. When the plugin is killed
at the deadline, or when the connection closes while it is still running, the process is
stopped and the plugin's stderr tail is kept in the message so a pending browser or SSO
prompt is visible to the user. The plugin's token is cached with its
`expirationTimestamp` and re-fetched when it expires or when the server answers 401, which is
retried once. A 401 that survives the retry carries the mechanism that was used, so the next
step is visible: the message says `credentials: exec plugin \`aws\``, not `HTTP 401`.

`live::spawn` returns before any of that happens. Credential resolution, discovery and the first
snapshot run on the `cairn-live-cluster` thread; the component publishes the handle immediately
with status "connecting", and the status bar, the cluster pill and the empty-state screen all
render from `ConnectionStatus` (connected / connecting / failed, plus the last error). Doing that
work on the caller's thread — which is the UI thread when the chip is clicked — froze the window
for as long as the API server took, and for the full read timeout of every request when it never
answered at all.

The terminal does not delegate. `cairn-kube::terminal` upgrades `/pods/<pod>/exec` to a
WebSocket and speaks the `v4.channel.k8s.io` framing itself — stdin on 0, stdout on 1, stderr
on 2, a JSON status on 3, resize on 4 — over the same rustls configuration the HTTP client
uses, so the client certificate and the cluster CA apply unchanged. The remote side is a pty,
which is why full-screen programs work. The socket lives on its own thread behind two
channels; `Drop` closes it and joins, so closing the pane is the inverse of opening it. This
requires an API server that offers WebSocket exec (Kubernetes 1.30 and later); older clusters
answer the upgrade with an error, and the pane reports it rather than pretending. Port
forwarding and Helm writes still delegate to the local `kubectl` / `helm`, and DEMO refuses
outright rather than passing synthetic data off as success — its terminal is an explicitly
labelled simulated shell, since there is no pty to allocate.

A port forward is not a bare process lying around: each one is loaded as the
`cairn.net/port-forward@1` component through `use_component`, declares its dependency with
`inject(["cluster"])`, and the `on_dispose` registered through `ctx.effect` kills the child
process and joins the reader thread. Stop, closing the panel and disabling the cluster
component all converge on the same `fiber.retire()`: the runtime runs the inverses LIFO and the
local effects return to zero. Bytes already proxied to the cluster are an emission (§6.1), the
interface says "cannot be retracted", and it offers no fabricated rollback UI.

Metrics are a provider, not a hard-coded source. `cairn.metrics/provider@1` is a coeffect
published by an ordinary component; the built-in metrics-server poll writes it on every round,
and `cairn.prometheus/metrics@1` takes over when an endpoint is configured or discovered. The
external component injects `["cluster"]`, uses its own HTTP client with an optional bearer token,
and registers its inverse through `ctx.effect`: discovery stops, the `kubectl port-forward` child
is killed, the poll thread joins, and the claim is released only if it is still the current one.
That generation guard matters because reconciliation may apply a new fiber before the old one
disposes. Discovery is service-convention based — `prometheus-k8s`, `prometheus-operated`,
`prometheus-server`, or the Prometheus label — and the endpoint is verified with a real query
before the component claims it; until then metrics-server stays in charge. Metrics are an
overlay on objects, so `replace_kind` carries the existing overlay into each fresh snapshot;
otherwise a three-second sync would erase what the provider just wrote. With no provider
answering, the overview shows a labelled empty state instead of a chart pretending to be data,
and Settings keeps the discovery failure separate from the provider's own error because both can
be true at once. The demo endpoint offers no Prometheus service, so automatic mode reports that
and falls back rather than inventing a source.

Kubeconfig discovery is also extensible without changing the cluster fiber: Settings persists a
list of extra files, the process installs them into the reader before the window exists, and
`candidates()` reads them ahead of `KUBECONFIG`. Each `KubeContext` records the file it came
from, so a `kubectl`-backed transport can pass both `--kubeconfig` and `--context` — a context in
a file outside the default path would otherwise be invisible to the port-forward child.

Secrets are in `SYNC_KINDS` so the detail drawer can show a masked view and parse TLS PEM into
subject, issuer, SANs, serial and validity locally. Values stay masked until the operator asks
to decode them, and the AI context redacts their data on the way out. Detail values carry
copy buttons whose interaction ids are derived from the value, so they remain hit-testable
across repaints; the last-applied annotation is rendered as a dedicated, read-only section. The
drawer's width is a window preference too: dragging its left edge changes layout only, never the
object, the store or any component binding, and the width is restored on the next run.

## 4. Layering and replacement points

```
cairn-app   workbench, navigation, panel views   depends on cairn-ui, cairn-kube, cairn-ext, cairn-ai
cairn-ai    BYOK AI component + DSH child        depends on cairn-ext; no GPUI, no cairn-kube
cairn-ui    theme, tables, code/log views        depends on gpui-kit
cairn-kube  object model, store, cluster provider depends on cairn-core
cairn-ext   third-party component boundary       depends on cairn-core, changes none of its semantics
cairn-core  the context runtime                  no GUI dependency
```

An external component becomes an ordinary `Component` through the `cairn-ext` HostBridge, and
at runtime it is an ordinary fiber: the manifest declares `inject`, the bridge installs
schema'd bindings with `ctx.set`, registers the `on_unload` inverse with `ctx.effect`, and
`Loader::render` reconciles everything. The host's own `cairn.host/cluster-snapshot@1` is
published the same way, by an ordinary component that injects `["cluster"]`, so no privileged
extension point is introduced. The full specification is in [EXTENSIONS.md](EXTENSIONS.md).

The AI assistant is a **first-party extension**: its manifest and panel declaration follow the
same specification, but its code is compiled into the host (P1) and it only provides the
`cairn.ai/session` binding. The DSH child process is closed by the component's `on_dispose`, so
disabling the component is exactly "kill the child and withdraw the binding". The cluster
context and the write operations live on the host panel side; the component itself has no
`cluster` capability, so the model can only propose, never execute. Python and the DSH SDK ship
inside the distribution's `runtime/python`; `runtime.rs` only discovers them and checks the
`import`, it never downloads at runtime. A missing `runtime/` is a packaging defect: the
component reports it and asks for a reinstall rather than repairing itself over the network.
Details and boundaries are in [AI.md](AI.md).

Want to replace the Kubernetes domain layer? As long as the new crate provides the `cluster`
and `catalog` keys, not one line of the interface changes — that is the whole point of
coeffects. Want to replace the UI framework? `cairn-core` does not know GPUI exists.

## 5. Known theoretical limits

- **Mutual dependency** (§6.5): when A provides x and needs y while B provides y and needs x,
  neither can activate. The implementation caps dependency depth (48) and, past it, skips the
  drain and records a `Notice` instead of deadlocking.
- **The runtime does not verify that inverses are correct** (§5.1.1): `ctx.effect` only
  guarantees that the inverses the author supplied run in order. This matches the paper —
  evidence is the author's responsibility, and what the runtime provides is that the inverse
  runs, runs LIFO, and runs exactly once.
- **Crash consistency**: in-process components have no persistence, so process exit equals full
  unload. That boundary is deliberate.
- **Bytes already sent** (§6.1): POST / PUT / DELETE, the writes the `helm` CLI performs, and
  the traffic a port forward proxied are neither tracked nor rolled back. Cairn only guarantees
  that the local effects it installed (child processes, reader threads, bindings) are all
  withdrawn on unload; there is no compensating transaction for changes made to a real cluster.
