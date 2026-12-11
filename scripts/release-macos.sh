#!/bin/sh
set -eu

: "${MACOS_SIGNING_IDENTITY:?Set MACOS_SIGNING_IDENTITY to a Developer ID Application identity}"
: "${NOTARY_PROFILE:?Set NOTARY_PROFILE to an xcrun notarytool keychain profile}"

repo_root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
app_bundle="$repo_root/desktop/src-tauri/target/release/bundle/macos/Second Screen.app"
app_binary="$app_bundle/Contents/MacOS/second-screen-desktop"
helper_bundle="$app_bundle/Contents/Resources/Second Screen Host.app"
helper_binary="$helper_bundle/Contents/MacOS/pattern-host"
dmg_dir="$repo_root/desktop/src-tauri/target/release/bundle/dmg"
zip_path="$dmg_dir/Second Screen_0.1.0-notarize.zip"
dmg_path="$dmg_dir/Second Screen_0.1.0.dmg"

cargo metadata --locked --format-version 1 --manifest-path "$repo_root/host/Cargo.toml" >/dev/null
cargo metadata --locked --format-version 1 --manifest-path "$repo_root/desktop/src-tauri/Cargo.toml" >/dev/null
MACOSX_DEPLOYMENT_TARGET=12.3 cargo build --release --locked --manifest-path "$repo_root/host/Cargo.toml"
"$repo_root/scripts/package-macos-host.sh"
(cd "$repo_root/desktop" && npm run build:macos)

for binary in "$app_binary" "$helper_binary"; do
  architectures=$(lipo -archs "$binary")
  if [ "$architectures" != "arm64" ]; then
    echo "Expected an Apple Silicon arm64 binary at $binary; found: $architectures" >&2
    exit 1
  fi
done

for bundle in "$app_bundle" "$helper_bundle"; do
  minimum_system=$(/usr/libexec/PlistBuddy -c 'Print :LSMinimumSystemVersion' "$bundle/Contents/Info.plist")
  if [ "$minimum_system" != "12.3" ]; then
    echo "Expected $bundle to require macOS 12.3; found: $minimum_system" >&2
    exit 1
  fi
done

for binary in "$app_binary" "$helper_binary"; do
  minimum_macho_os=$(otool -l "$binary" | awk '/cmd LC_BUILD_VERSION/ { in_build_version = 1; next } in_build_version && /minos/ { print $2; exit }')
  if [ "$minimum_macho_os" != "12.3" ]; then
    echo "Expected $binary to target macOS 12.3; found: ${minimum_macho_os:-unknown}" >&2
    exit 1
  fi
done

codesign --verify --deep --strict "$app_bundle"
codesign -dv --verbose=4 "$app_bundle"
mkdir -p "$dmg_dir"
ditto -c -k --sequesterRsrc --keepParent "$app_bundle" "$zip_path"
xcrun notarytool submit "$zip_path" --keychain-profile "$NOTARY_PROFILE" --wait
xcrun stapler staple "$app_bundle"
xcrun stapler validate "$app_bundle"
rm -f "$zip_path"

rm -f "$dmg_path"
hdiutil create -volname "Second Screen" -srcfolder "$app_bundle" -ov -format UDZO "$dmg_path"
xcrun notarytool submit "$dmg_path" --keychain-profile "$NOTARY_PROFILE" --wait
xcrun stapler staple "$dmg_path"
xcrun stapler validate "$dmg_path"
spctl --assess --type execute --verbose=2 "$app_bundle"

echo "Notarized and stapled $app_bundle"
echo "Notarized and stapled $dmg_path"
