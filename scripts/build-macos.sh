#!/usr/bin/env bash
# Build djaySync.app (SwiftUI app + Rust background agent) and a DMG.
#
#   scripts/build-macos.sh                 # universal (arm64 + x86_64), ad-hoc signed
#   ARCHS=arm64 scripts/build-macos.sh     # Apple silicon only
#
# Signing/notarisation (optional, only when credentials exist):
#   DEVELOPER_ID="Developer ID Application: Name (TEAMID)"
#   NOTARY_PROFILE=<keychain profile created with `xcrun notarytool store-credentials`>
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DIST="$ROOT/dist"
ARCHS="${ARCHS:-arm64 x86_64}"
VERSION="${VERSION:-$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)}"
BUILD="${BUILD:-$(git -C "$ROOT" rev-list --count HEAD 2>/dev/null || echo 1)}"

command -v xcrun >/dev/null || { echo "This script needs macOS with Xcode or the Command Line Tools." >&2; exit 1; }
rm -rf "$DIST/djaySync.app" "$DIST/dmg"
mkdir -p "$DIST"

echo "==> Rust agent ($ARCHS)"
agents=()
for a in $ARCHS; do
  case "$a" in
    arm64) t=aarch64-apple-darwin ;;
    x86_64) t=x86_64-apple-darwin ;;
    *) echo "unknown arch $a" >&2; exit 1 ;;
  esac
  rustup target add "$t" >/dev/null
  DJAYSYNC_VERSION="$VERSION" MACOSX_DEPLOYMENT_TARGET=14.0 cargo build --manifest-path "$ROOT/Cargo.toml" --locked --release -p djaysync-agent --target "$t"
  agents+=("$ROOT/target/$t/release/djaysync-agent")
done
lipo -create -output "$DIST/djaysync-agent" "${agents[@]}"

echo "==> Swift app ($ARCHS)"
arch_flags=()
for a in $ARCHS; do arch_flags+=(--arch "$a"); done
(cd "$ROOT/apps/macos" && swift build -c release "${arch_flags[@]}")
BIN_DIR="$(cd "$ROOT/apps/macos" && swift build -c release "${arch_flags[@]}" --show-bin-path)"

echo "==> Bundle"
APP="$DIST/djaySync.app"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources" "$APP/Contents/Library/LaunchAgents"
cp "$BIN_DIR/djaySync" "$APP/Contents/MacOS/djaySync"
cp "$DIST/djaysync-agent" "$APP/Contents/Resources/djaysync-agent"
cp "$ROOT/apps/macos/Resources/com.djaysync.agent.plist" "$APP/Contents/Library/LaunchAgents/"
sed -e "s/__VERSION__/$VERSION/" -e "s/__BUILD__/$BUILD/" "$ROOT/apps/macos/Resources/Info.plist" > "$APP/Contents/Info.plist"
ICONSET="$DIST/AppIcon.iconset"
rm -rf "$ICONSET" && mkdir -p "$ICONSET"
for s in 16 32 128 256 512; do
  sips -z $s $s "$ROOT/apps/macos/Resources/AppIcon-1024.png" --out "$ICONSET/icon_${s}x${s}.png" >/dev/null
  sips -z $((s*2)) $((s*2)) "$ROOT/apps/macos/Resources/AppIcon-1024.png" --out "$ICONSET/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/AppIcon.icns"
rm -rf "$ICONSET"
cp "$ROOT/THIRD_PARTY_NOTICES.md" "$APP/Contents/Resources/" 2>/dev/null || true

echo "==> Sign"
ENT="$ROOT/apps/macos/Resources/djaySync.entitlements"
if [ -n "${DEVELOPER_ID:-}" ]; then
  LABEL="signed"
  codesign --force --options runtime --timestamp --sign "$DEVELOPER_ID" "$APP/Contents/Resources/djaysync-agent"
  codesign --force --options runtime --timestamp --entitlements "$ENT" --sign "$DEVELOPER_ID" "$APP"
else
  LABEL="unsigned"
  echo "    DEVELOPER_ID not set: ad-hoc signature (development build; Gatekeeper will warn)."
  codesign --force --sign - "$APP/Contents/Resources/djaysync-agent"
  codesign --force --options runtime --entitlements "$ENT" --sign - "$APP"
fi
codesign --verify --strict --verbose=2 "$APP"

echo "==> DMG"
ARCH_LABEL="$(echo "$ARCHS" | tr ' ' '\n' | sort | tr '\n' '-' | sed 's/-$//')"
[ "$ARCH_LABEL" = "arm64-x86_64" ] && ARCH_LABEL="universal"
DMG="$DIST/djaySync-$VERSION-$ARCH_LABEL-$LABEL.dmg"
mkdir -p "$DIST/dmg" && cp -R "$APP" "$DIST/dmg/" && ln -s /Applications "$DIST/dmg/Applications"
hdiutil create -volname "djaySync" -srcfolder "$DIST/dmg" -ov -format UDZO "$DMG" >/dev/null
rm -rf "$DIST/dmg"
if [ -n "${DEVELOPER_ID:-}" ]; then codesign --force --timestamp --sign "$DEVELOPER_ID" "$DMG"; fi
if [ -n "${DEVELOPER_ID:-}" ] && [ -n "${NOTARY_PROFILE:-}" ]; then
  xcrun notarytool submit "$DMG" --keychain-profile "$NOTARY_PROFILE" --wait
  xcrun stapler staple "$DMG"
fi
# Zip of the app bundle, used by the in-app updater.
ZIP="$DIST/djaySync-$VERSION-macos-$ARCH_LABEL.zip"
rm -f "$ZIP"
ditto -c -k --keepParent "$APP" "$ZIP"
(cd "$DIST" && shasum -a 256 "$(basename "$DMG")" > "$(basename "$DMG").sha256")
echo "==> $DMG"
echo "==> $ZIP"
