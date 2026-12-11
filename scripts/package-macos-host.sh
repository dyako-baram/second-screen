#!/bin/sh
set -eu

repo_root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
host_binary="$repo_root/host/target/release/pattern-host"
helper_bundle="$repo_root/host/target/release/Second Screen Host.app"
helper_contents="$helper_bundle/Contents"

if [ ! -f "$host_binary" ]; then
  echo "Missing $host_binary; build it with cargo build --release --manifest-path host/Cargo.toml" >&2
  exit 1
fi

minimum_macho_os=$(otool -l "$host_binary" | awk '/cmd LC_BUILD_VERSION/ { in_build_version = 1; next } in_build_version && /minos/ { print $2; exit }')
if [ "$minimum_macho_os" != "12.3" ]; then
  echo "Expected $host_binary to target macOS 12.3; found: ${minimum_macho_os:-unknown}. Rebuild with MACOSX_DEPLOYMENT_TARGET=12.3." >&2
  exit 1
fi

mkdir -p "$helper_contents/MacOS"
cp "$host_binary" "$helper_contents/MacOS/pattern-host"
chmod 755 "$helper_contents/MacOS/pattern-host"
cat > "$helper_contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDisplayName</key>
  <string>Second Screen Host</string>
  <key>CFBundleExecutable</key>
  <string>pattern-host</string>
  <key>CFBundleIdentifier</key>
  <string>dev.secondscreen.host</string>
  <key>CFBundleName</key>
  <string>Second Screen Host</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>0.1.0</string>
  <key>CFBundleVersion</key>
  <string>0.1.0</string>
  <key>LSMinimumSystemVersion</key>
  <string>12.3</string>
  <key>LSUIElement</key>
  <true/>
  <key>NSLocalNetworkUsageDescription</key>
  <string>Discover and connect to your paired Android tablet over your local network. Video and input stay on this network.</string>
  <key>NSBonjourServices</key>
  <array>
    <string>_secondscreen._tcp</string>
  </array>
</dict>
</plist>
PLIST
printf 'APPL????' > "$helper_contents/PkgInfo"
if [ -n "${MACOS_SIGNING_IDENTITY:-}" ]; then
  codesign --force --options runtime --timestamp --sign "$MACOS_SIGNING_IDENTITY" "$helper_bundle"
else
  codesign --force --deep --sign - "$helper_bundle"
fi

echo "Created $helper_bundle"
