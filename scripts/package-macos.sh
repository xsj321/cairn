#!/usr/bin/env bash
# Assemble Cairn.app from a release binary, the Python payload and the
# extension directory, then wrap it in a drag-to-install DMG.
#
# Runs on macOS only: it uses codesign and hdiutil. Inputs come from the
# environment so the GitHub workflow and a local build share one definition.
set -euo pipefail

VERSION="${CAIRN_VERSION:?CAIRN_VERSION is required (for example 0.1.4)}"
BIN="${CAIRN_BIN:-target/release/cairn-app}"
RUNTIME="${CAIRN_RUNTIME:-build/runtime}"
EXTENSIONS="${CAIRN_EXTENSIONS:-build/extensions}"
OUT="${CAIRN_OUT:-dist/macos}"
BUNDLE_ID="${CAIRN_BUNDLE_ID:-io.github.youjia0721.cairn}"

for input in "$BIN" "$RUNTIME" "$EXTENSIONS" "installer/cairn.icns"; do
  if [ ! -e "$input" ]; then
    echo "package-macos: missing $input" >&2
    exit 1
  fi
done

APP="$OUT/Cairn.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"

cp "$BIN" "$APP/Contents/MacOS/Cairn"
chmod 755 "$APP/Contents/MacOS/Cairn"

# The executable resolves both directories relative to its own location, and
# Cairn also probes Contents/Resources for them; keeping the payload out of
# Contents/MacOS is what the bundle layout expects.
cp -R "$RUNTIME" "$APP/Contents/Resources/runtime"
cp -R "$EXTENSIONS" "$APP/Contents/Resources/extensions"
cp installer/cairn.icns "$APP/Contents/Resources/Cairn.icns"

# CFBundleVersion must be at most three dot-separated integers.
NUMERIC_VERSION="${VERSION%%-*}"
case "$NUMERIC_VERSION" in
  *.*.*) ;;
  *) NUMERIC_VERSION="$NUMERIC_VERSION.0.0" ;;
esac

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key>
  <string>Cairn</string>
  <key>CFBundleDisplayName</key>
  <string>Cairn</string>
  <key>CFBundleIdentifier</key>
  <string>${BUNDLE_ID}</string>
  <key>CFBundleExecutable</key>
  <string>Cairn</string>
  <key>CFBundleIconFile</key>
  <string>Cairn</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${VERSION}</string>
  <key>CFBundleVersion</key>
  <string>${NUMERIC_VERSION}</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>LSMinimumSystemVersion</key>
  <string>14.0</string>
  <key>LSApplicationCategoryType</key>
  <string>public.app-category.developer-tools</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSPrincipalClass</key>
  <string>NSApplication</string>
  <key>NSHumanReadableCopyright</key>
  <string>Copyright (C) 2026 Cairn contributors. Apache-2.0.</string>
</dict>
</plist>
PLIST

printf 'APPL????' > "$APP/Contents/PkgInfo"

# Ad-hoc signature. Apple Silicon refuses to execute unsigned arm64 code, and a
# broken bundle signature makes the app fail at launch rather than at download.
# This is not notarisation: Gatekeeper still warns until the quarantine bit is
# removed, which the release notes say explicitly.
codesign --force --deep --sign - "$APP"
codesign --verify --deep --strict "$APP"

# A bare .app in an archive is not how macOS apps are distributed. Stage the
# bundle beside a symlink to /Applications: once the DMG is mounted, Finder
# shows the app and the Applications shortcut, so dragging Cairn.app onto the
# shortcut is the whole install. The symlink must be absolute and live at the
# volume root; hdiutil copies it verbatim rather than dereferencing it.
STAGE="$OUT/.dmg-staging"
rm -rf "$STAGE"
mkdir -p "$STAGE"
cp -R "$APP" "$STAGE/"
ln -s /Applications "$STAGE/Applications"

DMG="$OUT/Cairn-$VERSION-macos-arm64.dmg"
rm -f "$DMG"
# UDZO is a compressed, read-only image — the standard format for downloadable
# macOS apps. hdiutil ships with macOS, so this adds no runner dependency;
# create-dmg would only buy a custom background, not a different install flow.
/usr/bin/hdiutil create -volname Cairn -srcfolder "$STAGE" \
  -ov -format UDZO "$DMG"
rm -rf "$STAGE"

echo "package-macos: wrote $APP"
echo "package-macos: wrote $DMG ($(du -h "$DMG" | cut -f1))"
