# AGENTS.md — binding constraints on AI agents in this repository

> **Who this applies to**: any AI agent (and any human contributor) that reads, modifies,
> generates, refactors, debugs or releases code in this repository. This is a project-level
> specification, not a suggestion.
>
> **Highest binding constraint**: the ideas of *A Programming Paradigm for Spatiotemporal
> Composability*, the paper this project implements (the paper itself is not distributed with
> the repository; see §6), are not to be violated **for any reason**. Implementing a feature,
> fixing a bug, meeting a deadline, simplifying code, copying what a competitor does, or
> temporarily working around a test are none of them reasons.
>
> **Equally binding**: the language convention in §0 — every written artefact in this
> repository is English only.

---

## 0. Language convention (mandatory, in force since 2026-12-02)

**Every written artefact in this repository is English only.** No Chinese in
anything committed, pushed, or published.

Applies to:

- **Commit messages** — subject, body and trailers. Conventional Commits
  (`feat:`, `fix(release):`, `docs:`, `release:` ...). Subject in imperative
  mood, no trailing period, 72 characters max. The body explains *why*, not
  *what*; the diff already shows the what.
- Annotated tag messages, release titles, release notes.
- Branch names, PR and issue titles/bodies, review comments.
- All documentation: `README.md`, `docs/*.md`, `AGENTS.md`, `CLAUDE.md`,
  `.cursorrules`, `.github/*.md`, `CHANGELOG`, and comments inside
  `installer/*.iss` and `scripts/*`.
- Code comments, doc comments, `//!` module docs, `TODO` / `FIXME` notes.
- Test names, fixture descriptions, example data — use placeholders such as
  `example-cluster` or `user@example.com`, never Chinese sample values.
- Log lines, error messages, and any string a developer reads.

Explicit exceptions — do not "correct" these:

- `README.zh-CN.md` is the translation of `README.md` and stays Chinese. It is
  a mirror, never the source: edit English first, then translate.
- End-user UI strings follow the product's own localisation plan and are not
  governed by this rule. If the UI is localised, the strings live in i18n
  resources; do not hardcode either language in view code.
- Quoted external material (a Chinese error message from a vendor tool, a user
  report) may appear verbatim inside a code block or quotation, with English
  explanation around it.

Legacy Chinese text is debt, not precedent:

- Never add a new Chinese paragraph, section, or file.
- When a document is substantially rewritten, convert the whole file to
  English in that same change.
- Do not run a mass translation sweep as a drive-by change — it buries the
  real edits in the diff.

A commit that violates this convention is rejected even when the code is
correct.

---

## 0.5 Priority and conflict handling

1. The chain of authority, highest first: the paper itself → the module documentation in
   `crates/cairn-core/src/lib.rs` → `docs/ARCHITECTURE.md` → `docs/EXTENSIONS.md` →
   `README.md` → the existing code. When code conflicts with the paper or the documents,
   **the paper and the semantics of `cairn-core` win**, and the conflict is reported as it is.
2. The paper's core ideas are **load-bearing walls**, not replaceable implementation details.
   Changing the semantics of `cairn-core` (LIFO withdrawal, provider identity, context
   mediation, declarative reconciliation) in order to accommodate a feature is forbidden.
3. When a requirement genuinely cannot be met without violating the paper:
   - **do not route around it silently, and do not describe a compromise as "implemented as
     the paper says"**;
   - name the axiom that is in conflict, propose an alternative that complies, and wait for
     the user's confirmation;
   - if the user explicitly asks for an exception, register it under "Known deviations" in
     this file and bound its impact.
4. Exceptions do not spread: one deviation is never a precedent for the next.

---

## 1. Five axioms that may not be violated

### 1.1 Context mediation (§3.3, context paradigm)

Every change to the shared environment, and every interaction between components, goes
**through `Context` and nothing else**. The runtime has to see the whole picture of state and
dependencies, or the metatheory of spatiotemporal composability no longer holds.

- A new runtime entity (connection, poller, subscription, panel, cache, registration) must be
  an instance of a `Component` (a fiber) reconciled by `Loader::render`, not a bare resource
  scattered in global scope.
- Do not add `static mut`, a mutable global singleton, or a background thread that is not
  bound to a fiber's lifetime to share state.
- In-process components must not form implicit dependencies by holding references to each
  other, passing callbacks, or hardcoding a call order.

### 1.2 Load leaves a trace, unload returns to zero (§3.1, reversible effects)

Every transformation a load applies to the context **must register its inverse at the same
time**; the runtime holds the inverse, runs it **LIFO** through knot composition, and runs it
idempotently (at most once). After unload the environment is what it was before the load.

- Write `ctx.effect(|scope| { ...; scope.on_dispose(...) })`; a `cleanup()` /
  `deactivate()` scattered around the caller is not a substitute.
- `set` carries its own withdraw and restores the previous binding; any additional effect
  (thread, connection, registration, file handle, `FreeLibrary`, dropping a WASM instance)
  must be registered explicitly with `on_dispose`.
- A retired fiber never comes back; re-enabling produces a fresh `FiberId`.
- **Correctness is the component author's responsibility**: the inverse has to actually undo
  everything. The runtime guarantees only that it runs, that it runs LIFO, and that it runs
  once. "It looked fine at runtime" is not evidence.

### 1.3 Dependencies are declarative, reactive, and identified by provider (§3.2, reactive coeffects)

- Dependencies are declared with `.inject([...])` only — never looked up by hand at runtime,
  never guaranteed by startup order.
- A change is classified by the declaration as activation, deactivation, or neutral; a
  neutral change must cause no action at all.
- Reconnection is keyed on **provider identity** (`FiberId` is monotonic and never reused),
  not on value equality.
- Teardown order is not interchangeable: mark `Unloading` and notify dependents first, run
  the provider's inverses only after the dependents have finished retiring, so a dependent can
  still read the binding it was loaded with (Theorem 70).
- Dependency cycles are forbidden (§6.5 leaves them permanently inactive).

### 1.4 Components are equal; no feature gets a privileged channel (§5.3, §6.3)

- A new feature is preferably an **ordinary component**, equal in standing to `kube:cluster`,
  `kube:catalog` and `ui:pane`; the host has no fixed extension points and third-party
  components get no special API.
- The host's own capabilities (for example `cairn.host/cluster-snapshot@1`) are published by
  an ordinary component too, over the same schema'd value protocol third parties use.
- `inject` is the capability request: reviewed at load time, and an undeclared key cannot be
  read.
- Keys carry a namespace and a version (`<vendor.pkg>/<name>@<major>`), and only **schema plus
  bytes** crosses the boundary — never a Rust type, `dyn Any` or `TypeId`
  (`docs/EXTENSIONS.md`).

### 1.5 Declarative reconciliation and transactionality (§5.2, Algorithm 10)

- `Entry` is the single source of truth; `Loader::render` touches only the nodes that changed
  by `id` + `fingerprint`, keeps the unchanged ones, and works **children before parents**.
- Toggling a switch or changing configuration may only **modify the existing `Entry`'s
  `config` or `disabled` in place**. Rebuilding the whole configuration list produces new
  `Component` identities, so every component is judged new and everything restarts — which
  destroys the very promise of touching only what changed.
- A hot swap is transactional: on failure it rolls back to the previous configuration and
  never stops in a half-loaded or half-replaced state.

---

## 2. Boundaries have to be honest (§6.1, emission)

The paper draws the system boundary explicitly: bytes already written and requests already
sent are emissions, with effect `idΓ`, **not tracked and not rolled back** — only withholding
or compensation can approximate a retraction.

- For write operations against a real cluster (`DELETE`, `merge-patch`, `/scale`), do not
  claim reversibility and do not fake a rollback UI.
- Do not pass mocks or synthetic data off as a real implementation (`DEMO` and `LIVE` must be
  visually distinct); when `kubectl` is missing, when there is no metrics-server, or when a
  connection fails, report it — do not pretend it worked.
- Process exit equals full unload; this project has no persistence, so do not describe
  temporary state as a durable capability.

---

## 3. Explicit anti-patterns (treat as a violation on sight)

| anti-pattern | why it violates |
|---|---|
| Writing a new feature as a global function plus global state "for simplicity", with no Component | bypasses context mediation; the runtime cannot see it |
| Starting a background thread or timer with no handle that `on_dispose` can stop | the environment is not back to zero after unload |
| Hand-written, scattered `cleanup` / `deactivate` hooks instead of `ctx.effect` | the inverse is not held by the runtime, so LIFO and idempotence are not guaranteed |
| `Rc::clone`-ing another component inside a component and calling its methods directly | implicit dependency; `notify` cannot cascade |
| Adding a hardcoded privileged rendering channel in `views::create` for a third-party or extension feature, bypassing components and the value protocol | creates a fixed host extension point (exactly what paper §1.2.1 criticises); built-in `TabKind` dispatch is not an instance of this |
| Rebuilding `configured_entries()` when enabling or disabling | component identity changes → everything restarts |
| Passing `Arc<dyn Any>`, `TypeId` or concrete Rust types across the extension boundary | breaks ABI stability and language independence (§6.4/§6.6) |
| Changing the withdrawal or notification semantics of `cairn-core` to suit a layer above | violates a load-bearing wall directly |
| Making `cairn-core` depend on GPUI, or teaching `cairn-ui` about Kubernetes | breaks the one-way layering |
| Introducing a dependency cycle, an unversioned key, or loading without reviewing capabilities | §6.5 / §6.6 / §6.3 |

---

## 4. Self-check list for every change

Before committing or reporting "done" to the user, check each item:

1. **Did you add a runtime entity?** → Is it a Component/fiber? Is it declared with `inject`?
   Which exact `on_dispose` line holds its inverse?
2. **What happens when you disable it from the Composition panel?** → Do all dependents retire
   at the same time (`pending`/`inactive` rather than an error)? Does re-enabling produce a
   new fiber? Did the process never restart?
3. **Is anything left behind?** → Are threads, subscriptions, bindings, registrations and
   global state all withdrawn? Is the failure path (an error midway through loading) also
   clean?
4. **Did you rebuild the whole Entry list?** → Confirm only `config` / `disabled` were changed
   in place.
5. **Does it involve extensions?** → Are manifest validation, key/schema versioning,
   capability declarations, the value protocol and the `hot_swap` rollback all covered (the
   nine items of the pre-submission checklist in `docs/EXTENSIONS.md` §11)?
6. **Are the boundaries stated?** → Irreversible emissions, mock/demo data, unimplemented
   capabilities: are they labelled as such in the docs and in the reply, rather than glossed
   over?
7. **Tests**: `cargo test --workspace --release` (a first dev-profile build on this machine
   hangs in `windows-registry`, so verification here always uses `--release -j 4`). A new
   mechanism needs a composability test, not just a happy path.
8. **Language**: is every newly written or edited word English — commit message, docs,
   comments, release notes, test names? Chinese is allowed only in `README.zh-CN.md` and in
   quoted external material. (§0)

---

## 5. Known deviations (registered honestly; must not spread)

- The dynamic CRD registry in `crates/cairn-kube/src/api.rs` is **process-global**, not
  context-bound. That is a historical fact of the existing code; tests have to live in a
  separate binary or be merged into one test to avoid clearing each other in parallel. New
  code must not add this kind of mutable global state, and a change to that module must
  evaluate migrating it to a context-bound design.
- Third-party components come in three shapes: in-process factories, native `cdylib`
  modules (`crates/cairn-ext/src/native.rs`) and WebAssembly modules
  (`crates/cairn-ext/src/wasm.rs`). The manifest, value protocol and lifecycle contract
  are identical across all three — a loader change that would require altering them is a
  design error, not a shortcut.
  - Only the **WASM** loader is a boundary: no WASI, two capability-checked imports, a
    fresh instance per activation, 64 MiB of linear memory, and an instruction budget per
    host→guest call. Do not weaken any of those budgets to make a component "just work";
    a component that cannot fit is a component that needs a different shape.
  - The **native** loader is **still in-process and fully trusted**. Do not describe it as
    a sandbox, and do not let the existence of the WASM loader imply it is one.
  - Authenticity is a third, separate property (`crates/cairn-ext/src/trust.rs`). A `.dll`
    needs an Authenticode chain the OS trusts or a pinned SHA-256; a `.wasm` can only be
    pinned, since WebAssembly has no OS-level signature. `extensions/trust.json` is
    per-directory policy, and no file means strict. Do not weaken the default to
    `allow_unsigned` because a component "just needs to work" — the exception is the
    user's decision to record, and the panel must keep showing it afterwards.
  - Never check a signature after the code is loaded. `WinVerifyTrust` runs before
    `LoadLibraryExW`; a check that happens later is a log line, not a gate.
  - `.wasm` used to be rejected with an explicit error and that error was the honest
    answer at the time; it is not a precedent for rejecting a format silently.
- Third-party UI is data. A panel either names a host renderer (`cairn.chat`) or a `view`
  key carrying a `cairn.view/panel.v1` tree, which the host interprets
  (`crates/cairn-app/src/views/declarative.rs`). There is no view-factory registration and
  no path that loads third-party view code — that would make the host a plugin runtime
  instead of a renderer of schemas.
  - Nodes carry semantic tokens (`tone`, `gap`), never pixels, colours, or markup. Adding
    a node type or renaming a tag is a schema-major change; renaming silently breaks every
    component already published.
  - The tree is untrusted input: `cairn_ext::view::parse` bounds depth, node count and text
    length, and the renderer walks only a validated tree. Do not raise those limits to make
    one panel "work".
  - No event handlers exist. A panel is a function of what is bound in the context; making
    it interactive needs a reverse channel with its own capability story, which is not in
    this build. Do not fake it by polling host state from the renderer.
- `Loader::hot_swap` is currently called only from `cairn-core/tests/composability.rs` and
  from `cairn-ext` tests; it is not wired to a UI entry point.
- The AI assistant (`cairn-ai`) is a **first-party P1 component**: it has its own manifest,
  goes through `Loader::render`, and is withdrawn when disabled, but its code is compiled
  into the host and it talks to its host panel through a concrete `cairn.ai/session`
  binding. That violates the third-party rule of passing only schema plus bytes across a
  boundary, and it may not be reused as a custom-UI channel by third parties; a third-party
  AI panel needs the P2 declarative view protocol. This is not a reason to open a similar
  shortcut for anything else.
- DSH runs as a supervised child process, and `on_dispose` kills and joins it; it is not a
  sandbox, only process isolation. Do not describe "a child process" as a security boundary.
- The AI API key may only be stored in Windows Credential Manager (`CredWriteW`, DPAPI
  protected). It must not be written to `AiConfig`, a configuration file, a log, a manifest
  or test data; it is read once when DSH starts and handed to the child over stdin. The
  `secure` input field and **Forget stored key** in the UI are the implementation of this
  constraint.
- The AI's Python and DSH SDK runtime **ship with the distribution** (`runtime/python`), and
  activating the component installs nothing over the network; a missing `runtime/` is a
  packaging defect that must be reported with a prompt to reinstall Cairn, never a fallback
  to a runtime download. Unloading the AI component only kills the DSH process and withdraws
  bindings; it does not delete the `runtime/` inside the distribution.

---

## 6. Release numbering (in force since 2026-12-03)

A build that exists so someone else can check a bug fix is a **pre-release**, not a
release:

- version `X.Y.Z-beta.N` in `Cargo.toml` and `installer/cairn.iss`, tag `vX.Y.Z-beta.N`,
  GitHub release with `prerelease: true`;
- the notes say plainly what is unverified and what to report back;
- only after the reporter confirms the fix does the same content get a final `X.Y.Z` —
  a fresh tag, a non-prerelease entry, and a note saying what was confirmed on which
  machine.

A final number is a claim that this is the version people should run, and it is made by
the person who verified it, not by the person who wrote the patch. Feature releases are
exempt: their scope is the release itself, not a single fix awaiting confirmation.

## 6.5 Contribution workflow (multi-contributor, in force since 2026-12-17)

The repository is a shared GitHub project. Every change, including documentation, CI and
AI-authored changes, ships through the same workflow. Do not commit or push directly to
`main`.

1. **Track the work in an issue.** Search existing issues first. Claim the issue (assign
   yourself or comment) before starting; if none exists, open one describing the problem or
   feature. Do not bundle unrelated changes in one issue or PR.
2. **Security vulnerabilities stay private.** Report and track them in a GitHub draft
   security advisory / private vulnerability report, not a public issue. Put no exploit steps,
   credentials, Secret values or reproduction against a real cluster in public text. Fix on a
   branch/PR that omits sensitive detail, and publish an advisory after the fix ships when
   appropriate.
3. **Branch from latest `origin/main`.** Use a short-lived branch named
   `fix/<issue>-<slug>`, `feat/<slug>`, `docs/<slug>`, or `ci/<slug>`. Never force-push a
   shared branch and never rewrite protected history. Preserve other contributors' work.
4. **Keep commits reviewable.** Follow §0 for English Conventional Commits. The subject is
   imperative and at most 72 characters; the body explains why and records trade-offs, issue
   links and verification. Add regression tests with every bug fix. If behaviour or promises
   change, update the affected docs in the same PR so they do not drift.
5. **Verify before opening the PR.** Run
   `cargo test --workspace --exclude cairn-ext-sample` (and the ext sample when it is
   touched). UI changes need a real window smoke check. Never weaken an axiom or a test to
   make a branch green; report unverified areas honestly, especially §6.1 emissions.
6. **Open a focused PR.** Link the issue with `Closes #N` (or reference the advisory). The
   description states the root cause, the chosen implementation and alternatives rejected,
   tests/smoke evidence, and any DEMO/LIVE or irreversible-action impact. Request review from
   a maintainer other than yourself. One logical change per PR; split follow-ups instead of
   hiding them in a large diff.
7. **Wait for review and CI.** Required checks must pass and at least one other maintainer
   must approve. Address review comments in new commits on the branch; do not self-approve or
   bypass branch protection. Merge only after approval (squash or merge per repository
   setting) and delete the branch.
8. **Releases are separate.** A merged PR does not publish a release. Tags and GitHub
   releases follow §6 and `docs/RELEASING.md` from a clean `main` after tests pass.

Maintainers keep `main` protected: pull request required, at least one approval, required
status checks, and no force pushes or direct pushes. AI agents follow this workflow exactly
like human contributors and report any step that could not be completed (for example, no
second reviewer was available) rather than silently bypassing it.

---

## 7. Where the authoritative material lives

| content | path |
|---|---|
| The paper | `A Programming Paradigm for Spatiotemporal Composability.pdf` (local copy only; not in the repository) |
| Theory-to-runtime map | module documentation in `crates/cairn-core/src/lib.rs` |
| Mechanisms, paths, theoretical limits | `docs/ARCHITECTURE.md` |
| Third-party component specification | `docs/EXTENSIONS.md` |
| Product description and boundaries | `README.md` |
| Reversible effects / reactive coeffects / loader | `crates/cairn-core/src/{effect,context,fiber,runtime,loader}.rs` |

**In one sentence**: everything is a component; a load leaves a trace, an unload returns to
zero, and dependencies reconnect on their own as the context changes.
