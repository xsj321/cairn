# AI assistant (BYOK, DSH SDK)

> Component: `cairn.ai.assistant` · version 0.1.0 · panel: Extend → **AI Assistant**
> Specification: `docs/EXTENSIONS.md` (manifest / keys / lifecycle / panels)
> Implementation: `crates/cairn-ai`, `crates/cairn-app/src/views/assistant.rs`

## 1. What it is

A **first-party, in-process** extension component, declared under the extension specification:

- manifest: `extensions/cairn.ai.assistant.json`
- provides: `cairn.ai/session@1`
- panel: `renderer: "cairn.chat"` (a generic chat renderer compiled into the host, not a
  vendor-specific branch)
- external effects: model requests (network, cannot be retracted); cluster writes (executed by
  the host after human confirmation, equally irreversible)

On the model side it uses the official **DeepSeek Harness (DSH) Python SDK**,
`deepseek-harness-sdk`. Cairn does not link a Python runtime into the GUI; it starts a child
process whose lifetime is managed by the fiber:

```
AI component (fiber) ── spawn / kill ──> python dsh_bridge.py ──SDK──> dsh
        │                                    │
        └── provides session state only      newline-delimited JSON events
                                                     ▲
host AI panel ── assembles K8s context / renders the conversation / runs an action after a second confirmation
```

The component **never touches the cluster**. The panel assembles the context from the store
(the selected object's YAML, a cluster summary, unhealthy pods, Warning events), and a Secret's
`data` / `stringData` plus its `kubectl.kubernetes.io/last-applied-configuration` annotation
are replaced with `<redacted>` before anything leaves the process. The model can only
**propose** an action; the host binds the proposal to the current cluster identity, target UID
and `metadata.resourceVersion` when it first appears, checks that the target still exists and
is of an allowed kind, then requires two separate clicks to confirm. A cluster switch or an
object update/replacement makes the card stale and the write is refused. This is the emission
boundary of paper §6.1: once written, it cannot be taken back, and the interface does not
pretend otherwise.

## 2. Runtime (bundled with Cairn)

The AI component's dependencies **ship inside the Cairn distribution**; the user installs no
Python, no pip and no DSH SDK:

```
Cairn.exe
runtime/
  python/
    python.exe              CPython 3.12.10 (official embeddable build)
    Lib/site-packages/      deepseek-harness-sdk 0.2.2rc2 + pydantic + DSH runtime
extensions/
  cairn.ai.assistant.json
```

- **Usable on first use**: the component loads lazily, so creating a workspace does not spawn
  Python. When the assistant is first opened or used, Cairn finds the interpreter at
  `runtime/python` next to `Cairn.exe`, verifies `import deepseek_harness`, and starts the DSH
  bridge if a key is present. No first-run download, no pip, no dependency on a system Python.
- The runtime path can be overridden explicitly: `CAIRN_PYTHON` points at another interpreter
  that has the SDK (for development). By default the bundled `runtime/python` always wins.
- If `runtime/python` is missing the panel shows **Runtime missing** and asks you to reinstall
  Cairn. The component **never downloads** dependencies; a missing runtime is a packaging
  defect, not an environment problem for the user to fix.
- **Ship `dist/` as a whole** (`Cairn.exe` + `runtime/` + `extensions/`). Copying only
  `Cairn.exe` leaves out the AI runtime and the panel declaration.
- To upgrade the SDK, replace `runtime/python/Lib/site-packages` and restart Cairn; the version
  is pinned at `0.2.2rc2` so an upstream release cannot quietly change the protocol.
- Unloading the AI component only stops the DSH process and withdraws bindings; `runtime/` is
  part of the distribution and is not deleted with the component.

**BYOK (either one)**:

- paste it into **Set key** at the top right of the panel, or
- set the `DEEPSEEK_API_KEY` environment variable before starting.

**API protocol**. DSH speaks four wire protocols, and the protocol decides both the URL suffix
and the auth header. Select it under **API protocol** in the panel:

| protocol | request | auth |
|---|---|---|
| Anthropic Messages | `<base URL>/v1/messages` | `x-api-key` |
| OpenAI Chat Completions | `<base URL>/chat/completions` | `Authorization: Bearer` |
| OpenAI Responses | `<base URL>/responses` | `Authorization: Bearer` |
| Gemini API | `<base URL>/models/<model>:streamGenerateContent` | `x-goog-api-key` |

The base URL shape therefore differs per protocol; Cairn normalizes it on save:

- **Anthropic**: the origin, e.g. `https://api.deepseek.com` (a trailing `/v1` is removed).
- **OpenAI Chat / Responses**: include the API root, e.g. `https://gateway.example/v1`
  (a missing `/v1` is appended).
- **Gemini**: include the version, e.g. `https://generativelanguage.googleapis.com/v1beta`.

The default protocol is Anthropic Messages against the DeepSeek endpoint. Pointing an Anthropic
client at an OpenAI gateway is exactly the `HTTP 401` this selector exists to prevent: the
gateway expects `Authorization: Bearer` at `/v1/responses`, not `x-api-key` at `/v1/messages`.

**Context window** and **max output tokens** are sent with the provider configuration (the
former caps context management, the latter becomes `max_tokens` / `max_completion_tokens` /
`max_output_tokens` for the selected protocol). Empty fields fall back to the protocol default.
The built-in `deepseek-official` route keeps DSH's own model catalog for the context window;
every custom endpoint uses the value from the panel.

The non-secret half of the configuration (protocol, base URL, model, limits) is persisted to
`%LOCALAPPDATA%\Cairn\ai\config.json` — or `<CAIRN_CONFIG_DIR>/ai.json` — so it survives a
restart **and an upgrade**: that directory is outside the install directory (`{app}`), and
neither the installer nor the uninstaller touches it. Saves are atomic and keep the previous
file as `config.json.bak`, which is read back if the primary is truncated. The API key is
**not** in either file; it stays in the Windows Credential Manager and is addressed by a fixed
target, so a new version finds it too.

Optional environment variables (they override the saved configuration):

| variable | effect |
|---|---|
| `DEEPSEEK_API_KEY` / `CAIRN_AI_API_KEY` | the BYOK key; a value entered in the panel takes precedence |
| `CAIRN_AI_PROTOCOL` | `anthropic-messages`, `openai-chat`, `openai-responses` or `gemini` |
| `CAIRN_AI_BASE_URL` (or `DEEPSEEK_BASE_URL` for Anthropic) | compatible endpoint |
| `CAIRN_AI_MODEL` | model id |
| `CAIRN_AI_CONTEXT_WINDOW` | context window in tokens |
| `CAIRN_AI_MAX_TOKENS` | maximum output tokens |
| `CAIRN_PYTHON` | development only: overrides the bundled runtime |
| `CAIRN_AI_ECHO=1` | **for interface verification only**: calls no model, returns a marked offline echo |

## 3. How to use it

1. Click the **AI icon** in the top bar (or Extend → AI Assistant). The panel opens as a
   resizable drawer on the right: drag its left edge to change the width (`300`–`720` logical
   px, remembered across restarts), and click the same AI icon or the collapse button in the
   panel header to close it. When the window is wide enough that the main workbench keeps at
   least `480` px, the drawer docks beside the page in the flex layout and the page narrows to
   fit; when it is narrower, the drawer floats over the right side instead, leaving `160` px of
   the page visible and keeping the page's own layout intact. The top bar sheds the server
   URL, brand wordmark and secondary tools in that order as the window gets narrower, so the
   cluster, namespace and AI controls stay reachable. On first use the runtime probe runs in
   the background, so the click returns immediately and the panel shows its starting state
   until the probe reports whether a key or the bundled runtime is missing.
   - On the slow path (a hung `python --version`) the probe is abandoned after 15 seconds and
     the runtime is reported as not ready instead of leaving the panel in its starting state.
2. Open a Pod / Deployment / any object in the resource list and the top of the panel shows
   `context: Pod payments/api-7f9c`; that object's YAML is sent with the question.
3. **`@` references**: typing `@` in the input opens a cluster resource picker, and typing
   further filters by name (`@ledger`, `@payments/ledger`, `@deployment`). Enter attaches the
   first match, or click to choose; attached resources appear as chips above the input and can
   be removed one by one. At most four can be attached at a time, and their respective YAML
   (Secret data redacted) replaces the "currently selected object" as the context.
4. Type a question and press Enter. With nothing selected and no `@` reference, the cluster
   summary, unhealthy pods and recent Warning events are attached. Model text streams in token
   by token, and the final action card appears when the reply ends.
5. An action in the reply is rendered as a **Proposed · delete Pod payments/api-7f9c** card:
   - the first click on **Review & apply** moves it into a pending state (the button becomes
     **Confirm write**).
   - the second click on **Confirm write** lets the host execute it; a live cluster gets a real
     `DELETE` or merge-patch, the simulator only changes its in-memory store and says so.
6. After a successful run the card is marked `applied` and a status-bar toast shows the result.
   When the API refuses, the card is marked `failed` and shows the server's error — it is never
   marked as success — and the card keeps a `Retry` so the target can be corrected and retried.

Allowed actions (everything else is refused):

| action | resources | notes |
|---|---|---|
| `delete` | Pod / Job / CronJob / Deployment / StatefulSet / DaemonSet / ReplicaSet / Service / Ingress / ConfigMap / Secret | deletes; cannot be retracted |
| `restart` | Deployment / StatefulSet / DaemonSet | patches `kubectl.kubernetes.io/restartedAt` |
| `scale` | Deployment / StatefulSet | patches the `/scale` subresource, 0–1000 |

## 4. Safety and boundaries (read this)

- **The runtime does not use the network.** Python and the DSH SDK are inside the
  distribution's `runtime/python`; opening the component contacts neither PyPI nor python.org.
  Only the model requests themselves leave the machine.
- **The key is stored in Windows Credential Manager.** A key entered in the panel is written
  with `CredWriteW` into the current user's credential store (DPAPI protected); `AiConfig` /
  `AiState` hold no plaintext, and nothing is written to a manifest, a project file or a log.
  Cairn reads it from the credential store exactly once, when it starts the supervised DSH
  child, and hands it to the SDK over the child's stdin; the child necessarily holds the key
  for the duration of the session, which is a precondition of calling the model, not Cairn's
  persistent storage. **Forget key** in the panel deletes the credential. The
  `DEEPSEEK_API_KEY` environment variable is still supported as an override.
- **The DSH child process is not a sandbox.** The SDK's minimal profile has fairly broad
  filesystem permissions; Cairn gives it a throwaway workspace at
  `%LOCALAPPDATA%\Cairn\ai\workspace` plus a separate `dsh-home` / `sessions`, but that is only
  an isolation default, not a security boundary. Do not drive it with untrusted prompts against
  a production environment.
- **A model request is an emission.** The attached context (including the YAML of the objects
  you selected) is sent to the configured endpoint; Secrets are redacted, but ConfigMaps, logs
  and events can still contain sensitive information. Judge before you send.
- **A cluster write is an emission.** The two clicks mean "confirmed"; they do not provide a
  rollback, and Cairn does not fabricate an undo button.
- **P1 limitation**: the component is in-process and fully trusted; it cannot load an external
  dll or WASM. A third party that wants to publish its own AI panel needs the P2 declarative
  view protocol or a separate-process loader.
- **Sessions are not persisted by Cairn.** DSH writes its own session logs to
  `%LOCALAPPDATA%\Cairn\ai\dsh-home`; quitting Cairn unloads the component and kills the child.
  There is no chat history UI across launches.
- **Session logs can contain context.** DSH's JSONL logs record the assembled request; if you
  paste a ConfigMap, a Secret (redacted), an event or a log into the prompt, it may land in that
  directory. Treat it as sensitive and clear `%LOCALAPPDATA%\Cairn\ai\dsh-home` periodically if
  necessary.

## 5. Not implemented yet

- **Concurrent requests**: only one prompt at a time; cancelling replaces the child process and
  keeps the DSH session id.
- **The model calling tools directly**: the model can only return structured action proposals,
  it cannot run `kubectl` itself.
- **Automatic application**: there is no "always allow" switch; every write needs two clicks.
- **Third-party custom chat UI**: `cairn.chat` is a host renderer, and P1 does not load GPUI
  code for extensions.

## 6. Verification

```sh
# unit tests + protocol + component lifecycle
cargo test -p cairn-ai -p cairn-ext --release

# the interface (no key needed, no model call)
CAIRN_AI_ECHO=1 CAIRN_AI_PROMPT="Why is this pod failing?" \
  CAIRN_PANE=ai ./dist/Cairn.exe

# the @ picker / slow streaming (150 ms per 12 characters)
CAIRN_AI_DRAFT="@ledger" CAIRN_PANE=ai ./dist/Cairn.exe
CAIRN_AI_ECHO=1 CAIRN_AI_ECHO_DELAY_MS=150 \
  CAIRN_AI_PROMPT="Explain the failure" CAIRN_PANE=ai ./dist/Cairn.exe
```

With `CAIRN_AI_ECHO=1` the panel state shows `echo (offline)` and the reply is explicitly
labelled `Offline echo`; it never passes itself off as real model output.
