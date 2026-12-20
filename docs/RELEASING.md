# Releasing Cairn

This is the procedure, not a description of one release. It exists because the
build directory can reach tens of gigabytes and because an artifact that lives
only on one machine is not a release.

## What is source and what is cache

- `crates/`, `dist/runtime/`, `extensions/`, `installer/` are source. Back them up.
- `target/` is a cache. Deleting it costs build time, never data.
- `dist/release/` is a convenience copy of published installers. GitHub Releases
  is the copy that matters; a file here that is not on GitHub is the only copy
  and therefore a risk.
- `dist/Cairn.exe` is the local working binary, not a release.

## Before a release

1. Bump the version in `Cargo.toml` (`[workspace.package].version`) and keep
   `scripts/build-release.ps1` reading it from there.
2. `cargo test --workspace` must pass. Do not publish a build whose tests failed.
3. Build with `powershell -ExecutionPolicy Bypass -File scripts\build-release.ps1`.
   The script sets `CARGO_INCREMENTAL=0` for the build (see below).
4. Smoke-test the binary you are about to ship, not an older `dist/Cairn.exe`.

## After changing the toolchain or profile flags

Run once per such change, for both profiles:

```powershell
cargo clean -p cairn-app
cargo clean -p cairn-app --release
```

`cargo clean -p` only cleans the default (dev) profile; without the second
command the release copies — the ones an installer is built from — stay behind.
Measured here: 2.3 GiB for dev and another 269 MiB for release.

Cargo writes each unit's output under `target/<profile>/build/<package>/<hash>/out`
and hardlinks the newest one to the final artifact. The hash changes when the
toolchain, the profile overrides or build-script inputs change, and the old
directory is not collected. `clean -p cairn-app` drops this package's copies
without touching the dependency cache. On a machine that has switched between
GNU and MSVC, LTO and no LTO, or different shader paths, this can be several
gigabytes.

If the whole tree has grown far beyond that, `cargo clean` reclaims everything
and the next build is cold; it is the honest option when the cause is unknown.

## Release-only machines

Set `CARGO_INCREMENTAL=0`. Incremental state only helps repeated development
builds; on a build box it accumulates in `target/debug/incremental` and is never
read. `scripts/build-release.ps1` sets it, and the macOS workflow sets it for
the runner.

## Publishing

- Windows: build, then attach `dist/release/Cairn-<version>-windows-x64-setup.exe`,
  `Cairn-<version>-windows-x64-portable.zip` and `SHA256SUMS.txt` to the GitHub
  release. `make_latest` only for a stable version.
- macOS: push a `v<version>-macos.N` tag for a standalone prerelease, or run the
  `macOS` workflow with `release_tag=v<version>` and `prerelease=false` to attach
  the arm64 DMG and its checksum to an existing stable release. The workflow
  builds on `macos-15`, ad-hoc signs, wraps the bundle in a drag-to-install DMG,
  verifies the image, and uploads the DMG.
  Notarisation still needs an Apple Developer account and is not part of this.
- A build produced by CI alone is not verified: say so in the notes, as the
  macOS release notes do.
- Never hand out an artifact that exists only on this machine. If it is worth
  keeping, publish it; if it is not, delete it.

## Nightly builds

The `nightly` workflow (`.github/workflows/nightly.yml`) builds the Windows x64
distribution every day at 03:00 Asia/Shanghai (19:00 UTC) from the latest
`main`, and can also be dispatched by hand. It runs the release build on a
hosted runner, stages the bundled AI runtime with
`scripts/package-windows.ps1`, and publishes the portable zip, the installer
and `SHA256SUMS.txt` as a **prerelease** under the moving `nightly` tag. Each
run replaces the assets of that tag, so the tag always names the newest
nightly; the previous assets are not kept. The notes record the commit the
build came from, and the same files are kept as a workflow artifact for 14
days.

A nightly is built by CI alone and is not smoke-tested by a person. It is not a
release: do not treat it as a stable version or point users at it instead of a
numbered release. To check a change before it is merged, dispatch the workflow
on the branch; to test packaging without waiting for 03:00, dispatch it by
hand.

The build step ends with `Cairn.exe --version`; if it fails, the workflow prints
the exit code and whether `icuuc.dll` and `icu.dll` exist in `System32`. A
non-zero exit with no output usually means the Windows loader rejected an
import before `main` ran, which is how the missing `icuuc.dll` forwarder on the
hosted runner showed up (see `vendor/gpui-pre-windows/README.md`).

## Pruning `dist/release`

After the versions to be removed are published:

```powershell
powershell -ExecutionPolicy Bypass -File scripts\prune-releases.ps1 -WhatIf
powershell -ExecutionPolicy Bypass -File scripts\prune-releases.ps1
```

**Local retention is exactly one release: the newest.** Any previous version,
stable or beta, is deleted after the new one is published. The script groups
both flat `Cairn-<version>-...` files and `v<version>/` directories, keeps the
newest version by file time and removes the rest. `-PruneOld` on
`scripts/build-release.ps1` runs the same step after packaging. A version
directory carries its own `SHA256SUMS.txt`; the root checksum is rebuilt for
any remaining flat files or removed with them.

## Beta policy

A beta build has exactly two acceptable states:

1. **Published** as a prerelease, with its installers attached; or
2. **Retired**: no installers kept, and the retirement recorded. A tag may stay
   as a history marker; it must not be the only thing that ever existed.

A beta is never kept only in someone's `dist/` directory, and never handed out
from there. Pending-verification builds use prerelease numbering, never the
stable number.

`v0.1.4-beta.1` through `v0.1.4-beta.8` are **retired**. They were built during
0.1.4 development, never published (the repository has the tags but no releases
and no assets), and their installers were deleted on 2026-12-06. Do not
distribute them; build a new version instead.

`v0.1.4-beta.9` is **published** as a prerelease (2026-12-07): Windows x64 setup,
portable zip and `SHA256SUMS.txt`. `v0.1.5-beta.1` through `v0.1.5-beta.10` were
published the same way, on the 0.1.5 line.

`v0.1.5` is the stable release for that line and carries Windows x64 plus the
macOS arm64 zip; the macOS workflow uploaded the arm64 asset to the existing
release. `v0.1.6-beta.1` through `v0.1.6-beta.5` are published prereleases on
the next line. Their tags and the published assets are the copies that matter.

`v0.1.6` is the stable release for the 0.1.6 line (2026-12-20): Windows x64
setup, portable zip and `SHA256SUMS.txt`, plus the macOS arm64 DMG and
`SHA256SUMS-macos.txt` uploaded by the macOS workflow.

## Checklist

- [ ] version bumped, tests pass
- [ ] `cargo clean -p cairn-app` if the toolchain or profile changed
- [ ] release build succeeds
- [ ] smoke-tested the exact binary being shipped
- [ ] assets attached to a GitHub release (or the build retired)
- [ ] `SHA256SUMS` matches the uploaded files
- [ ] `prune-releases.ps1 -WhatIf` reviewed, then pruned to the newest only
