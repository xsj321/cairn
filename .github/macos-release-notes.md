## Cairn for macOS (Apple Silicon)

The macOS build: the same application as the Windows release, assembled as a `.app` bundle
with the Python payload and the DSH runtime inside it.

### What this build is

- **Apple Silicon only**, macOS **14 or newer**. The DSH runtime wheel it bundles declares
  `macosx_14_0_arm64`, which sets the floor.
- **Ad-hoc signed, not notarised.** Apple Silicon refuses to execute unsigned code, so the
  bundle is signed locally on the runner — but not with an Apple Developer ID. Gatekeeper
  therefore blocks an ordinary double-click on first launch.
- **Built by CI on a macOS 15 runner.** Compilation, packaging, ad-hoc signing, `codesign
  --verify --deep --strict`, the icon, the runtime import, the drag-to-install DMG and its
  `hdiutil verify` all happen in the workflow. It has not been launched on a physical Mac yet;
  the Windows build is the one exercised here.

### Installing it

Open the DMG and drag `Cairn.app` onto the **Applications** shortcut in the mounted window, then
eject the image. Either right-click the installed app and choose **Open**, or clear the
quarantine flag once:

```sh
xattr -dr com.apple.quarantine /Applications/Cairn.app
open /Applications/Cairn.app
```

If macOS reports that the app is damaged, that is the unsigned-bundle path being blocked, not
a broken download. Check the SHA-256 first, then use the command above.

### What works

- The whole workbench: clusters, resource tables, detail drawer, YAML apply, create, delete,
  scale, restart, rollout undo, logs, Catalog, command palette, multi-cluster sessions and the
  Composition inspector.
- Real clusters through the same kubeconfig path as Windows, including `exec` credential
  plugins (they need the vendor CLI on `PATH`).
- **AI assistant backed by the macOS Keychain.** The key is a generic-password item under
  `Cairn/AI/deepseek-api-key`; no key touches the disk. All four protocols, model limits,
  `@` references and streamed replies work. Configuration lives in
  `~/Library/Application Support/Cairn/ai/` and survives upgrades.
- **Declarative and WASM components**, with the same SHA-256 pinning used on Windows.

### What does not work yet

- **Native `.dylib` components.** The native loader is still Windows-only. `.wasm` is
  unaffected, and nothing in the shipped bundle uses a native module.
- **Notarisation and automatic updates.** Both need an Apple Developer account.
- **`Cmd` shortcuts and a full application menu.** The bindings are still `Ctrl+K` / `Ctrl+B`.

### Verification

- `cargo build --release` completes on `macos-15` (arm64, macOS 15.8).
- The packaging step writes `Info.plist`, embeds the icon, ad-hoc signs the bundle and runs
  `codesign --verify --deep --strict` before building the DMG.
- The workflow imports `deepseek_harness` from the bundled runtime and checks the extension
  directory and trust policy inside the finished bundle.
- The DMG is verified with `hdiutil verify`, then mounted read-only to confirm that `Cairn.app`
  and the `/Applications` shortcut sit at the volume root.
- The SHA-256 of the uploaded DMG is in `SHA256SUMS-macos.txt`.

### Downloads

| file | what |
|---|---|
| `Cairn-0.1.5-macos-arm64.dmg` | drag-to-install image; open and drag `Cairn.app` to `/Applications` |
| `SHA256SUMS-macos.txt` | checksum |
