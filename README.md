# Cairn

**A Kubernetes IDE built out of components — not screens.**

Cairn is a native desktop application for Windows and Apple Silicon macOS, written in Rust and
drawn directly on the GPU with
[GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui), with interface components
from [GPUI Kit](https://github.com/longbridge/gpui-kit). There is no Electron, no Chromium, no
webview and no JavaScript runtime in the interface: the window is a single native process, and
the UI is compiled rather than interpreted.

**English** | [简体中文](README.zh-CN.md)

![Overview: cluster health, resource table, detail drawer, live fiber count](docs/screens/overview.png)

Cairn does the work a Kubernetes IDE is expected to do — browse every resource, read logs,
edit YAML, forward ports, manage Helm releases, run commands in a pod. What makes it
different is *how it is assembled*, and that difference is visible in daily use:

| | |
|---|---|
| **Composable by construction** | Every panel, terminal and port-forward is a component fiber with a declared dependency and a reversible teardown. Disable the cluster component and the whole interface retires itself in order; enable it and everything comes back — without restarting the process. |
| **Low latency by architecture** | Native Rust + GPU rendering, virtualised lists, repaint gated on a version number, and cluster I/O kept off the UI thread. The interface stays responsive while a cluster is slow or unreachable. |
| **A BYOK AI that can see your cluster** | Bring your own key, pick one of four API protocols, attach real objects with `@`, and let the assistant propose `delete` / `restart` / `scale` as actions you confirm. Replies support mouse text selection and copy, and every fenced code block has its own Copy button. The key never leaves Windows Credential Manager. |

---

## 1. Composable by construction

Most IDEs are a fixed set of screens with features welded on. Cairn is a runtime that loads
components, and the interface is what those components happen to produce.

- **Every panel is a fiber.** Opening a panel registers an effect with its inverse; closing it
  walks the inverses back in LIFO order. There is no cleanup code per panel and no residue
  afterwards — the status bar's fiber count goes back to where it started.
- **Dependencies are declared, not wired.** A panel says it needs `cluster` or `catalog`. The
  runtime decides when it activates and when it retires. Turn the cluster component off in
  **Composition** and every dependent panel retires in the same instant; turn it back on and
  they reload themselves. The process never restarts.
- **Third-party components are first-class.** A component is a manifest plus code, with keys
  like `vendor.package/name@major` and values that cross the boundary as schema + JSON. It is
  not a privileged plugin API: at runtime it is an ordinary fiber, equal in standing to the
  built-in cluster component.
- **Two loaders, two trust levels.** Native `.dll` components run in-process and must carry an
  Authenticode signature the OS trusts (or a pinned SHA-256). `.wasm` components get a real
  execution boundary: two capability-checked imports, no WASI, 64 MiB of memory and an
  instruction budget, so `loop (br 0)` traps instead of hanging the window.
- **Components can ship UI without shipping code.** A manifest panel can point at a declarative
  JSON view — headings, key/value pairs, lists, badges — which the host renders with its own
  theme. Third-party panels match the rest of the app because they speak tokens, not pixels.

This is not an internal metaphor. `crates/cairn-core` is a small runtime with no knowledge of
Kubernetes or GPUI, and `crates/cairn-app` is its first real application. Adding a subsystem
does not require touching the runtime.

**Try it in thirty seconds:** open **Extend → Extensions**, disable `acme.hello`, and watch the
dependent component retire in the same pass; or open **Composition** and disable the cluster.

| | |
|---|---|
| ![Composition inspector](docs/screens/composition.png) | ![Extensions](docs/screens/extensions.png) |
| Composition: state, declared dependencies, resolved provider, live event stream | Extensions: enable/disable per component, cascade included |

## 2. Low latency that comes from the architecture

Speed here is structural rather than tuned:

- **No browser engine.** The window is laid out and painted by GPUI on Direct3D 11. There is no
  DOM, no CSS cascade, no IPC hop between a renderer process and a UI process.
- **Lists render what you can see.** Every long list is virtualised at a fixed row height, so
  scrolling 5,000 pods costs the same as scrolling 5.
- **Repaints are gated, not broadcast.** The store carries a version number; the window has one
  220 ms pump and does not repaint when the version has not changed. Row caches are rebuilt only
  when the version, namespace or filter actually changes.
- **Cluster I/O never blocks the window.** Credential resolution, API discovery and the first
  snapshot run on a worker thread. Connecting to a slow or unreachable API server leaves the
  interface usable, and the failure is reported with the credential that was used instead of a
  bare `401`.
- **Switching contexts costs nothing.** Each cluster session is its own root context with its own
  fibers, tabs and drawer. Switching sessions does not reconnect and does not lose state.

The long version, including invalidation and the store's data paths, is in
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md#3-why-performance-is-structural).

## 3. A BYOK AI that can see your cluster

**Extend → AI Assistant** is a first-party component, wired through the same extension
specification as everything else — disabling it retires the component and closes its child
process.

- **Bring your own key.** The key is stored in Windows Credential Manager (DPAPI), read once
  when the managed subprocess starts, and never written to project files, configuration or logs.
- **Four protocols, chosen not guessed.** Anthropic Messages, OpenAI Chat Completions, OpenAI
  Responses and Gemini API. The selection sets the endpoint, the request shape and the auth
  header. Base URLs are normalised per protocol, and context window / max output tokens are
  configurable per model.
- **It can read the object you mean.** Type `@` to attach a resource by name, namespace or kind;
  the attached YAML travels with the question, with Secrets redacted. With nothing attached,
  Cairn sends a cluster summary, unhealthy pods and Warning events.
- **Streaming, with the work shown.** Reasoning streams into a separate muted block, the answer
  renders as Markdown (headings, lists, tables, code, inline emphasis), and a failed request
  shows the HTTP status and message from your gateway instead of an empty bubble.
- **Questions are part of the conversation.** When the runtime calls `ask_user_question`, the
  dock shows its options and a free-text field; the turn stays parked until you answer.
- **A composer that wraps and a mention index that accepts spaces.** The prompt field grows with
  long text (`Shift+Enter` adds a line); `@` search matches the `Kind name` and
  `namespace/name` forms, so `@Pod ledger` keeps the picker open instead of stopping at the
  space. Reasoning arrives from both raw and packed `reasoning-chunks` records.
- **Actions are proposals, not surprises.** The model may only propose `delete`, `restart` or
  `scale`, rendered as cards and as a persistent banner above the composer. The first click arms,
  the second executes. Writes against a live cluster are real API calls, and the interface
  states plainly that they cannot be undone.
- **A dock you can size, in the language you type.** Drag its left edge to resize; the width is
  remembered. Text fields register an IME handler, so Chinese (and other IME) input composes and
  commits instead of dropping characters.
- **Runtime included.** `runtime/python` ships CPython 3.12 and the DSH SDK, so there is no pip
  install, no separate Python and no download at first use.

Configuration (protocol, endpoint, model, limits) persists in
`%LOCALAPPDATA%\Cairn\ai\config.json` and survives upgrades; the key does not live there.

| | |
|---|---|
| ![AI dock](docs/screens/ai-dock.png) | ![BYOK settings](docs/screens/ai-byok.png) |
| Copilot-style dock: the workbench narrows instead of being covered | BYOK: protocol, endpoint, model and limits |

Setup, action allow-list and security boundaries: [docs/AI.md](docs/AI.md).

---

## What you get

**Clusters**

- Kubeconfig the way `kubectl` reads it: client certificates, bearer tokens, basic auth,
  `auth-provider`, and `exec` plugins (`aws eks get-token`, `gke-gcloud-auth-plugin`,
  `kubelogin`, `oidc-login`), with tokens refreshed when they expire. Extra files can be
  added in Settings, and they are read before `KUBECONFIG` and `~/.kube/config`.
- A plugin installed through Scoop also works when Cairn inherited Windows RedirectionGuard:
  if the Scoop shim cannot traverse its `current` junction, Cairn resolves the junction and
  runs the shim's target directly.
- API discovery, so CRDs appear in the Catalog next to built-in types and can be listed and
  synced.
- Per-kind Kubernetes watches with `resourceVersion` cursors, `410 Gone` relist and an honest
  polling fallback for servers or proxies that cannot sustain a watch. The store indexes objects
  by identity, kind, namespace, owner and node, so list and relationship queries do not scan the
  whole snapshot on every repaint.
- Multi-cluster hotbar: each session is a root context with its own fibers, tabs, drawer and AI
  conversation. Switching is one click and does not reconnect. Extension panels can be pinned
  to the same bar and opened from any section.
- A one-step **DEMO / LIVE** switch. The chip always says which one you are looking at; Cairn
  never presents simulated data as real.

**Browse and act**

- The object drawer's title has a copy button for the resource name, next to the close control.
  Pod drawers also carry a newest-first list of related events with its own scrollbar. The YAML
  editor is a code editor with live highlighting, line numbers, `Ctrl+F` search and native
  clipboard operations. Delete and rollback buttons show an in-progress state and wait for the
  store to reflect the result; a completed delete closes the drawer.
- Pod logs open on the newest line. The filter highlights every match in place, with the rest of the
  line left readable. The tab strip has left/right arrows that light up only when the open tabs
  overflow; they scroll the strip a page at a time.
- Pods, Services and EndpointSlices show their listening ports in both the table and the drawer.
  Forward in the drawer header or beside a port opens an inline local-port prompt there; starting
  it registers a session forward owned by the workspace, shows active forwards under the object,
  and opens the local URL in the browser once the listener is ready. Each tunnel is a component
  fiber that reports ready/retrying state, reconnects with bounded backoff and stops the child
  from the fiber's inverse. The Port forwards page under Network lists every session forward with
  Open and Stop; simulated clusters refuse to start one, and a missing `kubectl` is shown instead
  of looking like a dead button.
- Resource tables have meaningful per-kind columns, sorting, filtering, namespace scoping and
  per-kind preferences that survive restarts. Default columns size to their content while manual
  widths stay pinned; dragging one divider changes only that column, and overflowing columns are
  dropped from the right. Rows support checkbox/Ctrl/Shift multi-select, copy, batch delete and
  restart, plus a hover `…`/right-click context menu. Batch delete and restart require a second
  confirmation tied to the exact selection and report failures instead of dropping them. Opening
  a row shows the detail drawer as an overlay starting at half the content area and drag-resizable
  from 50% to 100%, so the table behind it never gets squeezed. The namespace filter is searchable
  and multi-select.
- Expanded metric charts keep an independent time range per metric (30m/1h/3h/8h/12h), query
  Prometheus history for that interval when a Prometheus provider is active, and fall back to
  live in-memory samples without one. Container CPU/memory cards expand with the same chart and
  query container-specific history. Request, limit and capacity thresholds are dashed in the
  same colour as their legend entries.
  Drawer text joins one selection document so it can be selected and copied with Ctrl/Cmd+C,
  and Pod CPU/memory sparkline controls sit at the right edge of their rows.
- Background cluster setup fans discovery and the first sync across workers and retries a failed
  initial connection five times with backoff. Other kubeconfig contexts appear as sessions but
  create their workspace, cluster worker and AI handle only when first switched to; the AI Python
  probe and DSH bridge likewise start when the assistant is first used. Context aliases,
  collapsible left rail, a themed custom title bar and automatic or manual UI scale (75%–200%)
  are stored in the window preferences.
- Pod and Node tables and drawers show CPU in millicores (always suffixed `m`, never an unlabelled
  core fraction), memory in MiB/GiB, and network receive/transmit rates from Prometheus. Drawer
  charts mark requests and limits for pods, and capacity, total requests and total limits for
  nodes. Each CPU, memory and network row has an expand control that opens a line chart over the
  last 30m, 1h, 3h, 8h or 12h (default 1h), refreshed every 30 seconds from a per-object history
  retained for 12 hours. Several charts may be open at once. Pod charts overlay requests and
  limits; node charts overlay the sum of their pods' requests and limits plus node capacity. Prometheus rate queries use a one-minute window. Missing measurements show
  `—` instead of a fake zero.
- Detail drawer with metadata, labels, containers, conditions, rollout, routing, events and
  highlighted YAML. **Edit then Apply** issues a real `PUT` on LIVE. Values copy in one click,
  and the last configuration sent by `kubectl apply` appears as a separate section when present.
  Drag its left edge to resize; the width is remembered across restarts.
- Per-container cards for pods: state, restarts, image, ports, mounts, probes, requests/limits,
  live CPU and memory with a sparkline.
- Dedicated views for the kinds people actually open: Job/CronJob, Service, Ingress, RBAC,
  ConfigMap, Secret (masked, decoded locally on request; TLS PEM is parsed into subject, issuer,
  SANs, serial and validity, with expired certificates flagged), PVC/PV, HPA, Node.
- Usage from `metrics.k8s.io` by default, or from Prometheus: an endpoint set in Settings, or
  automatic discovery of a `prometheus-k8s` / `prometheus-operated` / `prometheus-server`
  service that Cairn forwards locally with `kubectl`. When nothing answers, the cards say so
  instead of drawing a reassuring empty chart.
- Writes that mean something: delete (asks twice), scale via the `/scale` subresource, restart
  via a `restartedAt` annotation, and Deployment rollback from the ReplicaSet history — the same
  whole-template replacement as `kubectl rollout undo`.
- **Create** any object from a YAML template (`Ctrl+K → New resource`).

**Investigate**

- **Logs** through `pods/log` with container selection, Previous, severity colouring, filtering,
  follow/pause and line counts.
- **Terminal** inside a pod: a real pty over the Kubernetes WebSocket channel protocol
  (`v4.channel.k8s.io`), with a VT emulator, true-colour output, scrollback and live window-size
  negotiation, so `vim`, `top` and `less` behave. A failed turn or a closed shell reports why.
![Terminal: a real pty, ANSI colours and a resized grid](docs/screens/terminal.png)

- **Port forwarding**, each forward mounted as a component fiber that kills its child process on
  teardown — stopping, closing the panel and disabling the cluster converge on the same retire.
- **Metrics** from metrics-server, folded onto the objects so tables, node bars and the overview
  read one source. No metrics-server means the card says so instead of drawing a fake zero line.
- **Events** per object, and a command palette (`Ctrl+K`) that searches commands, kinds, and the
  real names, namespaces and labels of objects across every open session.

**Ship**

- **Helm** releases read straight from `helm.sh/release.v1` Secrets, newest revision per release,
  full history, and install / upgrade / rollback / uninstall through the local `helm` CLI on LIVE.

**See the machinery**

- **Catalog** of everything the cluster serves, with object counts.
- **Composition** inspector: fiber state, declared dependencies, resolved provider, installed
  bindings and a live event stream.

## Install

### Windows installer (recommended)

Download the **Windows x64 setup** asset from
[Releases](https://github.com/youjia0721/cairn/releases/latest) and run it.

- Installs per user into `%LOCALAPPDATA%\Programs\Cairn` — no administrator rights, no UAC.
- Start-menu shortcut, optional desktop shortcut, uninstaller in *Apps & features*.
- About 250 MB installed; the bundled CPython runtime for the AI panel is most of it.
- Requirements: **Windows 10 or 11, x64**. Rust, Python and `kubectl` are not required to start.
  Cairn ships its own Python and reaches for `kubectl` / `helm` only for exec, port-forward and
  Helm writes, saying so plainly when they are missing.

### macOS (Apple Silicon)

Download `Cairn-0.1.6-macos-arm64.dmg`, open it, and drag `Cairn.app` onto the
**Applications** shortcut in the mounted window. Requires **macOS 14 or newer** on
Apple Silicon (the bundled DSH runtime declares `macosx_14_0_arm64`).

This build is ad-hoc signed but **not notarised**, so Gatekeeper blocks a plain double-click on
first launch. Either right-click the app and choose **Open**, or clear the attribute once:

```sh
xattr -dr com.apple.quarantine /Applications/Cairn.app
```

macOS bundles come from the `macOS` GitHub workflow, which compiles, packages and ad-hoc signs
on an Apple runner. `kubectl` and `helm` are still needed for exec, port forwarding and Helm
writes, exactly as on Windows.

### Portable

Unzip the Windows x64 portable zip asset anywhere and run `Cairn.exe`. Keep `runtime/` and
`extensions/` beside it — they are resolved relative to the executable.

### From source

```bash
git clone https://github.com/youjia0721/cairn.git && cd cairn
./scripts/run.sh
```

Release builds need `fxc.exe` from the Windows SDK because GPUI precompiles its shaders at build
time; `scripts/build-release.ps1` locates it and explains what to install if it cannot. This
checkout targets `x86_64-pc-windows-gnu` (see `.cargo/config.toml`); with Visual Studio Build
Tools, drop that target section and pin the toolchain back to `stable`.

The release procedure — including why `target/` can grow to tens of gigabytes, when to run
`cargo clean -p cairn-app`, and how published installers are pruned — is in
[docs/RELEASING.md](docs/RELEASING.md).

### First run

Cairn connects to the `current-context` in your kubeconfig at startup, like `kubectl`. With no
context it starts **disconnected** and says why, rather than inventing a cluster. To explore the
interface without one, ask for the simulated cluster explicitly:

```bash
CAIRN_CONNECT=demo ./dist/Cairn.exe
```

`CAIRN_CONNECT=<context>` and `CAIRN_CONNECT=auto` also work, and `KUBECONFIG` lets you point at
a separate file. A context that does not exist produces a message, never a silent fake success.

### If the window does not open

`failed to open window: … Creating DirectX renderer` means the GPU layer refused to start —
typical on a VM, a Remote Desktop session, or the Microsoft Basic Display Adapter.

```bash
Cairn.exe --diagnose
```

prints the renderer facts without opening a window (session type, screen size, whether
`d3d11.dll` / `dxgi.dll` / `dcomp.dll` load, whether shaders were embedded at build time). The
same report and the full error chain go to `%APPDATA%\cairn\startup.log`.

## Honest limits

Cairn would rather say "not implemented" than fake a result:

- **The terminal needs Kubernetes 1.30 or newer.** Exec speaks the WebSocket channel protocol
  directly instead of shelling out to `kubectl`, which is what makes a real pty possible — but
  API servers before 1.30 expose exec only over SPDY. Cairn reports that refusal rather than
  quietly falling back to a line-oriented command runner. Since 1.35 the upgrade also needs
  `create` on `pods/exec`, in addition to `get`.
- **Watch, with an honest polling fallback.** Each kind streams a `resourceVersion` watch and
  applies frames as they arrive; a server or proxy that cannot sustain the watch after repeated
  failures triggers a final relist and switches that kind to 3-second polling, and the status
  line reports which path is active.
- **Prometheus discovery is service-based.** Cairn lists Services and recognises the naming and
  label conventions the Operator and common charts use; it does not read `monitoring.coreos.com`
  resources, discover GKE Managed Prometheus, or use recording rules. The discovered service is
  reached through a `kubectl port-forward` child, so automatic mode needs `kubectl` on `PATH`
  and `create` on `services/portforward`; without either, the failure is shown in Settings and
  metrics-server stays in charge.
- **Delegated transports.** Port forwarding and Helm writes call the local `kubectl` / `helm`;
  Cairn implements neither SPDY multiplexing nor Helm's chart rendering. Both are disabled on
  DEMO rather than simulated.
- **Native components are not sandboxed, and are Windows-only.** `.dll` components run with
  the host's trust — only a process boundary would change that — and the native loader does not
  exist on macOS yet. `.wasm` components load on both platforms with the same SHA-256 pinning,
  and nothing in the shipped bundle depends on a native module.
- **`insecure-skip-tls-verify` is not supported.** Cairn fails with a message asking for a CA.

All of these sit inside the component boundary: adding them does not require changing
`cairn-core`. A feature-by-feature comparison with Freelens 2.1, including which of its designs
are worth borrowing, is in [docs/FREELENS.md](docs/FREELENS.md).

## Tests

```bash
cargo test --workspace --exclude cairn-ext-sample
```

241 tests across the workspace, all passing: the runtime's composability theorems (LIFO
teardown, Theorem 70 ordering, reconciliation fixpoint, hot-swap rollback), the Kubernetes
client against a local HTTP server (list parsing, CRD discovery, metrics folding, credential and
401 paths), the component boundary (key naming, schema validation, capability denial, native and
WASM loaders, trust policy), the AI sidecar protocol, and the UI's pure functions.

## Documentation

| | |
|---|---|
| [AGENTS.md](AGENTS.md) | Binding engineering contract: axioms, anti-patterns, self-check list |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | How the paper becomes a product; layering and replacement points |
| [docs/EXTENSIONS.md](docs/EXTENSIONS.md) | Third-party component specification v1, including the WASM ABI |
| [docs/AI.md](docs/AI.md) | AI setup, protocols, action allow-list, security boundaries |
| [docs/FREELENS.md](docs/FREELENS.md) | Comparison with Freelens 2.1 and the roadmap it suggests |

Repository layout:

```
crates/
  cairn-core/   the runtime: context, effects, coeffects, fiber state machine, declarative loader
  cairn-kube/   the Kubernetes domain: object model, store, simulated cluster, kubeconfig
  cairn-ext/    the component boundary: manifest, key namespaces, value protocol, loaders
  cairn-ai/     the BYOK AI component: DSH subprocess, chat state, action proposals
  cairn-ui/     theme and widget library (table, tabs, code view, log view, text box), built on GPUI Kit
  cairn-app/    the IDE itself: workbench, navigation, panels, inspector
```

Dependencies point one way: `cairn-core` knows neither GPUI nor Kubernetes, `cairn-ui` knows no
Kubernetes, and `cairn-ai` knows no GPUI.

## License

[Apache License 2.0](./LICENSE). Redistributing or publishing a modified version requires
keeping the `LICENSE` file at the root.
