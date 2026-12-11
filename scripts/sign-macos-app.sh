#!/bin/sh
set -eu

repo_root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
app_bundle="$repo_root/desktop/src-tauri/target/release/bundle/macos/Second Screen.app"
helper_bundle="$app_bundle/Contents/Resources/Second Screen Host.app"
dmg_dir="$repo_root/desktop/src-tauri/target/release/bundle/dmg"
if [ -n "${MACOS_SIGNING_IDENTITY:-}" ]; then
  dmg_path="$dmg_dir/Second Screen_0.1.0.dmg"
else
  dmg_path="$dmg_dir/Second Screen_0.1.0-local.dmg"
fi

if [ ! -d "$app_bundle" ]; then
  echo "Missing $app_bundle; build the Tauri app first" >&2
  exit 1
fi

# Tauri may leave an old resource seal after copying bundled resources. Sign
# the embedded helper first, then sign the outer app so its nested-code seal is
# built from the final helper.
if [ -d "$helper_bundle" ]; then
  if [ -n "${MACOS_SIGNING_IDENTITY:-}" ]; then
    codesign --force --options runtime --timestamp --sign "$MACOS_SIGNING_IDENTITY" "$helper_bundle"
  else
    codesign --force --deep --sign - "$helper_bundle"
  fi
fi
if [ -n "${MACOS_SIGNING_IDENTITY:-}" ]; then
  codesign --force --options runtime --timestamp --sign "$MACOS_SIGNING_IDENTITY" "$app_bundle"
else
  # The development build gets a fresh ad-hoc identity for local TCC testing.
  codesign --force --sign - "$app_bundle"
fi
codesign --verify --deep --strict "$app_bundle"
mkdir -p "$dmg_dir"
hdiutil create -volname "Second Screen" -srcfolder "$app_bundle" -ov -format UDZO "$dmg_path"

if [ -n "${MACOS_SIGNING_IDENTITY:-}" ]; then
  echo "Signed and verified $app_bundle with the configured Developer ID identity"
  echo "Created release candidate $dmg_path; submit it for notarization before distribution"
else
  echo "Signed and verified $app_bundle with an ad-hoc development signature"
  echo "Created local-only package $dmg_path"
fi
