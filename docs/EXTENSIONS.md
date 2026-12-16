# Cairn third-party component specification v1

> Applies to: `cairn-ext` 0.1 / ABI v1
> Basis: *A Programming Paradigm for Spatiotemporal Composability* §5.3, §6.1, §6.3, §6.4, §6.6

## 0. What this specification promises

The runtime, `cairn-core`, defines a component as `(dependency declarations, provided keys,
an effect function with inverses)`. Once your component is installed, it is **fully equal** to
the built-in `kube:cluster` and `kube:catalog`: it is the same kind of fiber, it activates and
retires by the same `inject` rules, it installs bindings through the same `ctx.set`, and it is
withdrawn LIFO by the same `retire()`. The host offers no privileged extension point, only
domain vocabulary. This is what paper §6.3 states:

> On the host side, the bridge is an ordinary fiber whose capabilities can be attenuated.

This specification **changes no semantics of `cairn-core`**. It adds only a boundary layer,
`cairn-ext`, which translates external declarations (manifests) and external values
(schema + bytes) into the `Component` and `HostBinding` the core already has.

## 1. Quick start

A component is two things: a JSON manifest, and code implementing `Extension`.

`extensions/acme.hello.json`:

```json
{
  "name": "acme.hello",
  "version": "1.0.0",
  "description": "Publishes a greeting built from the host's cluster snapshot.",
  "provides": [
    { "key": "acme.hello/greeting@1", "schema": "acme.hello/greeting.v1" }
  ],
  "injects": [
    { "key": "cairn.host/cluster-snapshot@1", "schema": "cairn.host/cluster-snapshot.v1" }
  ],
  "capabilities": ["cluster.read"],
  "external_effects": [],
  "entry": "acme.hello.provider"
}
```

```rust
use cairn_ext::{Extension, ExtensionHandle, HostApi, LoadOutcome, Provided, ExtError, ExtValue};
use cairn_ext::manifest::ExtensionManifest;
use serde_json::json;

pub struct Hello {
    manifest: ExtensionManifest,
}

impl Extension for Hello {
    fn manifest(&self) -> &ExtensionManifest { &self.manifest }

    fn on_load(&self, host: &HostApi) -> Result<LoadOutcome, ExtError> {
        let snapshot = host.get("cairn.host/cluster-snapshot@1")?;   // declared keys only
        let objects = snapshot.payload.get("objects").and_then(|v| v.as_u64()).unwrap_or(0);
        Ok(LoadOutcome {
            handle: 1,                                                // a handle you own
            provided: vec![Provided {
                key: "acme.hello/greeting@1".into(),
                value: ExtValue::new("acme.hello/greeting.v1",
                                     json!({ "message": "hello", "objects": objects })),
            }],
        })
    }

    fn on_unload(&self, handle: ExtensionHandle) {
        // Release whatever `handle` names: threads, connections, registrations.
        // Must be idempotent and must not raise.
    }
}
```

The host pairs `entry` with the implementation, produces an `Entry`, and hands it to
`Loader::render`. Nothing else is required: when a provider disappears its dependents retire,
when it returns they are reinstalled, and the process never restarts.

## 2. Manifest fields

| field | required | meaning |
|---|---|---|
| `name` | yes | Dot-separated lowercase identifier, at least two segments, e.g. `acme.hello`. Becomes the loader id `ext/<name>` |
| `version` | yes | `major.minor.patch`. Part of the `ConfigValue` fingerprint; a change triggers a rebuild |
| `description` | no | Text shown in the interface |
| `provides` | no | Keys this component installs, with their schemas |
| `injects` | no | Keys this component depends on, with expected schemas; equivalent to the core's `inject`, and simultaneously a capability request |
| `panels` | no | Panels contributed to the workbench; `id` / `title` / `icon` / `renderer` (§4.1) |
| `capabilities` | no | Extra capability labels for the orchestrator to review at load time |
| `external_effects` | no | Side effects that cross the system boundary and cannot be retracted automatically (§6.1) |
| `entry` | no | Implementation identifier; defaults to `name` |
| `disabled` | no | Administrative stop; `true` creates no fiber |

Validation happens **before anything runs**: name and version shape, key naming, schema
agreement with `@major`, duplicate `provides`, and self-dependency. A failure records one error
and affects neither the other components nor the host.

## 3. Key naming and versioning

The format is fixed: `<vendor.package>/<name>@<major>`, for example `acme.telemetry/metrics@2`.

- The namespace contains at least one dot and is entirely lowercase; the `name` segment allows
  lowercase letters, digits, `_` and `-`.
- **Un-namespaced short names are rejected** (`cluster`, `catalog` and `ui/pane` are reserved
  for the host).
- `@major` is the compatibility marker; the corresponding schema must end in `.v<major>`.
- A key that is registered stays resident for the life of the process (`Box::leak`), because
  the core's `Key = &'static str` cannot be reclaimed. This is the one "symbol registration"
  that P1 cannot fully retract. It is declared honestly rather than presented as reversible.

The need for namespaces follows directly from paper §6.6: nominal linking (by key name alone)
produces both **interface drift** — the same key with a different interface — and **key
collision** — two authors using one name for different things. This specification mitigates
both in engineering terms with namespaces, majors and schema checks, but the paper also notes
that a unified structural compatibility model remains an open problem. **Do not rely on the
runtime to make semantic compatibility judgements for you.**

## 4. Value protocol

Every value that crosses the boundary is `ExtValue { schema: String, payload: serde_json::Value }`.

- Do not pass Rust types, `Arc<dyn Any>`, `TypeId` or GPUI entities to the host. They have no
  stable C representation, and `downcast` across a dynamic library is not reliable.
- The host wraps an `ExtValue` in a concrete `HostBinding` and stores it in the core's store;
  the component side only ever sees `ExtValue`.
- The schema a consumer declares must be **byte-for-byte equal** to the one the provider
  supplies. The bridge refuses to activate rather than hand a wrong shape to a component.
- The ABI reserves byte buffers (`abi::HostVtableV1::get`), so switching to CBOR or a custom
  encoding later requires no change to manifests or to the lifecycle contract.

The host's own `cairn.host/cluster-snapshot@1` follows the same protocol: it is published by an
**ordinary component** in `cairn-app` (`inject(["cluster"])`). A third party needs no special
API to read the cluster snapshot.

### 4.1 Panel contributions (P1)

A component may declare workbench panels in its manifest:

```json
"panels": [
  { "id": "assistant", "title": "AI Assistant", "icon": "bot", "renderer": "cairn.chat" }
]
```

- `id` is unique within the component; `title` is the navigator and tab title; `icon` is a
  Lucide icon name and may be omitted.
- `renderer` names a **generic renderer already compiled into the host**, not a vendor. Today
  only `cairn.chat` exists; every extension that declares it gets the same chat panel. An
  unregistered renderer shows an explicit placeholder rather than pretending the panel exists.
- A panel is still declared by the manifest, still appears in the Extensions panel, and still
  starts and stops with `Entry::disabled`. The host has no branch for any particular extension
  name; `views::create` looks only at the renderer id.
- An enabled panel can be pinned to the workbench hotbar from the Extensions page. The pin is a
  window preference (`extension/panel`), not a fiber and not domain state: unpinning it does not
  disable or unload anything, and the navigator entry remains under Extend.
- **Declarative panels (recommended)**: replace `renderer` with `view`, pointing at a key whose
  schema is `cairn.view/panel.v1`. The host draws it with its own interpreter; a third party
  neither needs nor can supply GPUI code. `view` and `renderer` are mutually exclusive: one
  panel has exactly one surface.

```json
"panels": [
  { "id": "board", "title": "Component status", "icon": "blocks", "view": "acme.hello/board@1" }
]
```

```json
"provides": [
  { "key": "acme.hello/board@1", "schema": "cairn.view/panel.v1" }
]
```

The tree itself is a small set of nodes — `heading`, `text`, `badge`, `divider`, `column`, `row`,
`list`, `key_value`, `group` — each optionally carrying a `tone`
(`default`/`muted`/`faint`/`accent`/`success`/`warning`/`danger`/`info`) and a `gap`
(`none`/`sm`/`md`/`lg`). **Semantic tokens only: no pixels, no CSS, no markup language.** The
component says "this is a warning"; the host decides what a warning looks like in the current
theme. That is both why it looks consistent and why it is safe — no string in this tree is ever
evaluated as code.

`cairn_ext::view::parse` checks depth (8), node count (400) and single-text length (4096 bytes),
and the renderer only walks a validated tree. **There are no event handlers**: a panel is a pure
function of the currently bound value, so to change what is shown a component changes the value
it provides. Sending a click back across the boundary would need a reverse channel and a matching
capability model, and this version does not have one. A missing key, a schema major mismatch and
an invalid tree each produce a distinct message; a blank panel is never a state.
- **P1's limitation, stated plainly**: a `renderer` must still be compiled into the host. When
  you need a surface the host does not have, use `view`; do not expect the host to load view
  code on the fly.

A complete example is `extensions/cairn.ai.assistant.json` together with `crates/cairn-ai`: it
declares a panel, a BYOK capability and the "model requests cannot be retracted" external
effect, and its code is still an ordinary component (see `docs/AI.md`).

## 5. Lifecycle contract

| phase | triggered by | what you do |
|---|---|---|
| `on_load` | all `injects` have resolved to providers | return a `u64` handle and the `provided` list to install |
| `on_unload` | `retire()` / a config change / a provider disappearing / process exit | release everything the handle names |

Hard rules:

1. **Do not hold a `Context` and do not register bindings yourself.** Return `provided` and let
   the bridge install it with `ctx.set` — `set` is itself a reversible effect that withdraws and
   restores the overwritten binding on unload.
2. **Every resource must be retractable by `on_unload`**: threads, timers, file handles,
   subscriptions, global table entries. Paper §5.1.1 and `docs/ARCHITECTURE.md` §5 both state
   that the **correctness of the inverse is the author's responsibility**; the runtime only
   guarantees that it runs, LIFO, exactly once. Miss one thread and "unload means zero" fails.
3. `on_unload` must be **idempotent**, and must not panic, raise or block. It runs on the
   component's inverse stack.
4. Dependents retire before providers (paper Theorem 70): when a provider unloads it notifies
   first, while its binding is still installed, so your component can still read the value it
   was loaded with during its own retirement.
5. There are two failure paths. When `on_load` returns `Err` there is no handle yet, so the
   **component must release what it allocated before returning**. When the `provided` list fails
   validation (over-reach or schema mismatch), the bridge calls `on_unload(handle)` once and the
   core's `drain()` then clears every installed binding. Neither path leaves a half-loaded state.
6. A retired fiber never comes back: re-enabling creates a **new fiber** with a new handle.

## 6. Capabilities and safety

- Declaring `inject` is the capability request (§6.3). `HostApi::get` returns `ExtError::Denied`
  for an undeclared key and `Missing` for a declared one with no provider. A component never
  receives a `Context`, so it cannot route around this.
- `provides` is a capability grant: providing a key the manifest did not declare is treated by
  the bridge as over-reach and fails the load.
- `capabilities` and `external_effects` exist for review at load time. A write to an external
  system is an §6.1 **emission**: the runtime neither tracks nor retracts it. If a component
  needs recovery semantics it must declare and supply a **compensation** of its own, which takes
  part in the LIFO unload.
- **A host-compiled factory or a native module runs in-process with full trust.** A panic or UB
  in either can take the IDE down, and the language-level capability check does not stop
  malicious code (paper §6.3). Only the WASM loader has an execution boundary, and only because
  the module has no ambient authority to begin with. The bridge stays an ordinary fiber in all
  three cases; containment is a property of the loader, not a privilege the host grants or
  withholds at load time.

## 7. Dependencies and composition

- A component's `injects` become the core's `inject` directly, so the dependency graph,
  activation order, cascading retirement and provider-identity comparison (`FiberId` is
  monotonic, so an equal value from a new provider still counts as a new provider) are all the
  core's responsibility.
- A dependency cycle leaves the components involved permanently `Inactive` (§6.5). The runtime
  caps dependency depth at 48 and records a `Notice` instead of deadlocking. Avoid cycles in
  your manifest.
- When several providers share one key the latest installed wins; on unload the previously
  installed binding that is still alive is restored.
- Declarative configuration is reconciled by `Loader::render`, and `Loader::hot_swap` provides a
  transactional swap: a new version that fails to load rolls back to the running configuration
  rather than stopping half-replaced (the in-process version of Algorithm 10).

## 8. ABI and loaders

| | in-process | native | WASM |
|---|---|---|---|
| Code form | `Extension` trait, factory registered at compile time | `cdylib` exporting `cairn_extension_v1` | `.wasm` exporting the four functions below |
| Load | registry lookup by `entry` | `LoadLibraryExW` + `GetProcAddress` | wasmtime: compiled at scan time, one instance per activation |
| Unload | `on_unload` | inverses, then `on_unload`, then `FreeLibrary` | `cairn_on_unload` if exported, then the instance is dropped |
| Containment | none — it *is* the host | none — it has the host's authority | linear memory and the import list |
| Authenticity | not applicable | Authenticode, or a pinned SHA-256 | SHA-256 pin (no Authenticode for `.wasm`) |
| Contract | everything in this document | unchanged | unchanged |

`abi.rs` fixes `HostVtableV1`, `ExtensionExportsV1`, `ABI_VERSION = 1`, the entry symbol
`cairn_extension_v1` and the status codes. The native loader in
`crates/cairn-ext/src/native.rs` is their first real caller, which turned four previously
implicit rules into explicit ones:

- **Size query.** `get` and `on_load` are called with `out_cap == 0` first. The callee returns the
  number of bytes it needs and must write nothing and perform no observable side effect. The host
  then calls again with exactly that capacity; a second short buffer is an error, not a retry loop.
- **Borrowed inputs.** `manifest_ptr` and key pointers are valid for the duration of the call
  only, and are not NUL terminated. Copy what you keep.
- **Inverses before unload.** Every callback registered through `track` runs, newest first,
  before `on_unload`, and the library is unloaded only after `on_unload` returns — so a callback
  never points into unmapped memory.
- **No unwinding.** A panic must be caught inside the module. Unwinding across `extern "C"` is
  undefined behaviour; Rust aborts instead.

A working component lives in `crates/cairn-ext-sample`. Build it with
`cargo build -p cairn-ext-sample`, then place the resulting DLL next to a manifest that names it:

```json
{
  "name": "acme.native",
  "version": "1.0.0",
  "module": "cairn_ext_sample.dll",
  "injects": [{"key": "cairn.host/cluster-snapshot@1", "schema": "cairn.host/cluster-snapshot.v1"}],
  "provides": [{"key": "acme.native/greeting@1", "schema": "acme.native/greeting.v1"}]
}
```

## 9. Layout

```
Cairn.exe
extensions/
  acme.hello.json          # host-compiled factory named by `entry`
  acme.native/             # one directory per dynamic component
    manifest.json          # `module` names a file next to this manifest
    module.dll
  acme.wasm-hello/
    manifest.json
    component.wasm
```

At startup Cairn checks `extensions/` next to the executable, then the macOS bundle's
`Contents/Resources/extensions/`, then `extensions/` in the working directory. The first
directory that contains at least one manifest wins; directories are not merged. If none has a
manifest, the bundled examples are used so a fresh checkout still shows the mechanism. Manifests
are sorted by path; a bad one is reported and skipped without affecting the rest. See §12 for
the exact per-platform paths, trust setup and when a restart is required.

`module` is a relative path inside the component's own directory. Absolute paths, drive letters,
`..` segments and symlinks that resolve outside the directory are rejected at load time, before
any code runs. The extension of the file selects the loader: `.dll` native, `.wasm` sandboxed. A
manifest sets either `module` or `entry`, never both, because a manifest names exactly one source
of implementation.

### The WASM ABI

A WASM component keeps the manifest, the keys, the schemas and the lifecycle, and replaces
pointers with offsets into its own linear memory:

| export | signature | meaning |
|---|---|---|
| `memory` | linear memory | the only address space the module has |
| `cairn_abi_version` | `() -> i32` | must equal `ABI_VERSION` (1) |
| `cairn_alloc` | `(len: i32) -> i32` | reserve `len` bytes, return the offset; `0` means refusal |
| `cairn_on_load` | `(manifest_ptr, manifest_len, out_ptr, out_cap: i32) -> i32` | two-pass, as above |
| `cairn_on_unload` | `(handle: i32)` | optional; runs before the instance is dropped |

| import | signature | meaning |
|---|---|---|
| `cairn.host_get` | `(key_ptr, key_len, out_ptr, out_cap) -> i32` | read a declared key, same size-query protocol |
| `cairn.host_log` | `(level, ptr, len)` | one diagnostic line |

Two imports, both already capability-checked by `HostApi`. There is **no WASI**, no clock, no
randomness and no threads in the linker: a module that imports `wasi_snapshot_preview1` does not
fail a policy check, it fails to instantiate because there is no such function to give it.

Per activation the loader creates a fresh `Store`, so two fibers of the same component never
share memory, and unloading is `drop` — there is nothing to leak, including after a bad load. Two
budgets bound the damage: 64 MiB of linear memory, and `FUEL_PER_CALL` (200M instructions,
roughly 0.4 s) per host→guest call, so a `loop (br 0)` traps instead of hanging the UI thread. It
is a budget, not a scheduler: a component that needs more fails, it is not resumed.

Because `cairn_on_load` is called twice, whatever it reports must be deterministic across the two
calls; defer real side effects to the pass with a non-zero `out_cap`. `examples/wasm-component` is
a dependency-free implementation of all of this, and `crates/cairn-ext/tests/wasm_loader.rs`
loads it, reads a declared key, is refused an undeclared one, and checks that a WASI importer and
an endless loop both fail.

### Trust policy

`extensions/trust.json` decides which modules may run at all:

```json
{
  "allow_unsigned": false,
  "publishers": ["Acme Software Ltd"],
  "sha256": ["3f0c…"]
}
```

- **No file means strict.** A module must carry an Authenticode signature whose chain the OS
  trusts (`.dll` only), or a pinned SHA-256.
- `sha256` pins exact bytes. It is the only mechanism available for `.wasm`, because WebAssembly
  has neither Authenticode nor an OS-level publisher identity. A pin says "this file, not another
  one" and must be updated whenever the component is.
- `publishers` narrows "any trusted signer" to a set of certificate display names. It is a
  convenience, not a boundary: display names are not unique. Pin hashes when that matters.
- `allow_unsigned: true` accepts anything in this directory. That is a decision the user makes
  deliberately; the Extensions panel keeps showing `unsigned (allowed by trust.json)` afterwards
  so it does not become invisible.
- A **malformed** `trust.json` is a scan error and the strict policy is used. A typo can only
  make loading more restrictive, never less.
- The check runs **before** `LoadLibraryExW` and before compilation. Authenticode is verified
  with `WinVerifyTrust` against the local chain cache (`WTD_CACHE_ONLY_URL_RETRIEVAL`), so an
  offline machine cannot turn a component load into a network timeout. A PE that is only
  catalog-signed — several inbox Windows binaries are — reads as unsigned, because the question
  asked is about the file, and a component signed the normal way is embedded.
- A leading UTF-8 byte-order mark is ignored in both `trust.json` and manifests. Notepad and
  Windows PowerShell's `Out-File` add one by default, and the file is meant to be hand-edited;
  rejecting it would turn a correct policy into the strict fallback and make a readable file look
  like an untrusted component.

The policy belongs to the directory, not to the process: it governs the manifests beside it. That
is what makes "I trust this folder" expressible without a global switch that would apply to every
component a user ever installs.

## 10. What is not guaranteed (read this)

1. **Native code is not isolated.** A `.dll` runs in-process with the host's own trust (paper
   §6.3). The ABI decides what the host *hands over*; it cannot stop arbitrary machine code from
   opening a file or a socket. Do not describe the native loader as a sandbox.
2. **Containment is not authenticity.** A pinned hash or a valid signature says where the bytes
   came from; it says nothing about what they compute. A correctly signed component can still
   return wrong values for the keys it provides, and a buggy one can burn its whole instruction
   budget on every call. Only the WASM loader bounds what a *malicious* module can reach.
3. **Inverse correctness is not verified** (§5.1.1), and emitted external side effects are not
   retracted (§6.1).
4. **Semantic interface compatibility is not solved** (§6.6 lists it as an open problem). Only
   namespaces, majors and schema checks are performed.
5. **Third parties do not supply GPUI code.** A panel either declares a `renderer` (a generic
   renderer already compiled into the host; currently `cairn.chat`) or provides a declarative
   tree through `view`, which the host interpreter renders. There is no path that loads view
   code, and no controlled view-factory registration — the latter would turn the host into a host
   for a plugin runtime rather than a front end that renders data by schema.
6. **Resident key strings are not reclaimed.** See §3.

## 11. Pre-submission checklist

- [ ] `name` is dot-separated lowercase; `version` is `x.y.z`
- [ ] Every key matches `<vendor.pkg>/<name>@<major>`, and every schema ends in `.v<major>`
- [ ] `provides` and `injects` do not intersect and contain no duplicates
- [ ] `on_load` reads declared keys only, through `HostApi::get`
- [ ] Every key in `provided` is declared in the manifest with a matching schema
- [ ] `on_unload` is idempotent, cannot panic, and releases all resources
- [ ] `panels[].id` values are unique and `renderer` names a registered generic renderer
- [ ] Every cross-boundary side effect is listed in `external_effects` with a compensation note
- [ ] Disable/enable through `Loader::render` and a failed `hot_swap` rollback are each verified once

## 12. Installation, trust setup and reload semantics

This section records the operational contract around a component: where files go, how a third
party satisfies the trust policy, and when Cairn rescans them.

### 12.1 Where Cairn looks

| platform / package | directory scanned first |
|---|---|
| Windows installer (per-user, default) | `%LOCALAPPDATA%\Programs\Cairn\extensions\` |
| Windows portable | `<directory containing Cairn.exe>\extensions\` |
| macOS app bundle | `Cairn.app/Contents/Resources/extensions/` |
| source checkout / fallback | `<current working directory>/extensions/` |

The probe order in `ExtensionSet::load_default_with` is: executable-adjacent `extensions/`,
macOS `Contents/Resources/extensions/`, then working-directory `extensions/`. The **first
directory with at least one manifest wins**; Cairn does not merge several extension roots. A
`trust.json` belongs to the selected directory and governs every module in it. There is no
extension-specific environment variable and no separate per-user `%APPDATA%\Cairn\extensions`
root today: the installer's per-user directory under `%LOCALAPPDATA%\Programs\Cairn` is the
writable installation location.

### 12.2 Delivering a third-party component

1. Compile the implementation yourself for the target:
   - **Windows:** a `.dll` (`cdylib`) exporting the ABI v1 symbol `cairn_extension_v1`, or a
     `.wasm` module.
   - **macOS:** `.wasm` only; the native `.dll` loader is Windows-only.
2. Write `manifest.json` (or a flat `<name>.json` for a host-compiled in-process `entry`) and
   put a dynamic component in its own directory:
   `extensions/<component>/manifest.json` + the named `.dll` / `.wasm` file.
3. Copy that directory into the active extensions directory from §12.1.
4. Satisfy `trust.json` beside it:
   - `.wasm`: compute the file's SHA-256 and add it to `sha256` (or deliberately set
     `allow_unsigned: true`).
   - `.dll`: embed an Authenticode signature the OS trusts (optionally restricted by
     `publishers`), or pin its SHA-256 in `sha256`, or deliberately set
     `allow_unsigned: true`.
   - There is one policy per extensions directory, not one per component; list every pinned
     digest in the same `trust.json`. A missing file is strict, a malformed file is reported and
     also falls back to strict. Rebuilding a module changes its digest, so update the pin.
5. Start Cairn (or restart it if it was already running; see §12.3).

**No host rebuild is needed** for an ABI-v1 `.dll` or `.wasm` component that uses the existing
loaders and declarative or registered panels. An in-process `entry` names a factory compiled
into Cairn itself (`default_factories` / `cairn_ai::builtin_specs`), so adding one requires
rebuilding the host. Adding a new generic `renderer` or arbitrary GPUI view code likewise
requires a host change; third-party UI is limited to declarative `view` panels.

### 12.3 Reload and restart behavior

| event | behavior |
|---|---|
| Files and `trust.json` are in place before launch | Scanned on startup; no extra restart needed. |
| Add, replace or remove a manifest/module/`trust.json` while Cairn is running | **No filesystem watcher or Rescan button exists.** Restart Cairn to rescan and re-read the policy. |
| Open a new cluster session after changing files | A new session builds a new `Workspace` and scans the extensions directory again for that session; existing sessions keep their already-loaded set. Prefer a full restart when installing or upgrading. |
| Disable or enable an already-discovered extension in the Extensions page | Live reconciliation through `Loader::render`: the fiber is retired/rebuilt in the running process, without restarting Cairn. This does not rescan the disk. |
| Edit a loaded manifest/module on disk | Not observed until restart; the running fiber keeps its loaded bytes and manifest. |
| Change `trust.json` on disk | Not observed until restart / a fresh scan. |
| `Loader::hot_swap` | Transactional runtime API for swapping an already-built configuration with rollback; it is not wired to a filesystem watcher, so it is not disk hot-reload. |

The "process never restarts" guarantees elsewhere in this document describe fiber/provider
reconciliation after a component is already known to the runtime; they do **not** mean that new
files dropped into `extensions/` are picked up automatically while Cairn is running.
