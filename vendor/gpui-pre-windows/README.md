# gpui-pre-windows 0.3.14 (Cairn patch)

This directory is a copy of the crates.io crate `gpui-pre-windows` 0.3.14, the
Windows backend of GPUI that `gpui-kit` 0.11 depends on. It is pinned through
`[patch.crates-io]` in the workspace manifest so Cairn builds its own copy.

## Why the patch exists

The upstream `src/destination_list.rs` called `Globalization::u_strlen` to
measure the description of a removed shell link. With `windows` 0.62 that symbol
is imported from `icuuc.dll`, a deprecated ICU forwarder that is not present on
every supported Windows installation. The import is resolved by the loader
before `main` runs, so the executable fails to start with
`STATUS_ENTRYPOINT_NOT_FOUND` (0xC0000139) and prints nothing at all. The
GitHub-hosted `windows-2025` runner used by the nightly workflow exhibits this:
`Cairn.exe --version` exits non-zero without output while the same binary works
on a desktop with `icuuc.dll` installed.

## The change

`IShellLinkW::GetDescription` writes a NUL-terminated UTF-16 string into the
caller's buffer. The patch measures its length with `Iterator::position` on the
buffer instead of calling `u_strlen`. The observable behaviour is identical; the
binary simply no longer imports `icuuc.dll`.

The only other `Globalization` symbol used by the crate,
`GetUserDefaultLocaleName`, lives in `kernel32.dll` and is unaffected.

## Updating or removing

Drop this patch once `gpui-pre-windows` no longer imports `icuuc.dll`: delete
this directory, the `[patch.crates-io]` entry in `Cargo.toml`, and refresh
`Cargo.lock`. To rebase the patch onto a newer upstream release, re-copy the
crate and re-apply the one-line change in `src/destination_list.rs`.

Licence: Apache-2.0 (see `LICENSE-APACHE`).
