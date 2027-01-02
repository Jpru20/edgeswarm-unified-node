#!/bin/bash
# Compare against the sealed bundle. Signing can change Mach-O bytes, so
# comparing to the raw Cargo outputs would reject a legitimate build.
set -euo pipefail
app="${1:?app_bundle_required}"
canonical="${2:?sealed_bundle_required}"
root="$(cd "$(dirname "$0")/.." && pwd -P)"
reject() { echo "ERROR=macos_payload_$1" >&2; exit 1; }

for bundle in "$app" "$canonical"; do
  for folder in '' Contents Contents/MacOS Contents/MacOS/runtime Contents/MacOS/runtime/current; do
    [[ -d "$bundle/$folder" && ! -L "${bundle}${folder:+/$folder}" ]] || reject invalid_bundle_path
  done
done
plist="$app/Contents/Info.plist"
[[ -f "$plist" && ! -L "$plist" ]] || reject invalid_info_plist
version="$(awk -F'"' '/^version = "/ {print $2; exit}' "$root/src-tauri/Cargo.toml")"
[[ "$version" == 1.9.2 ]] || reject version
[[ "$(plutil -extract CFBundleShortVersionString raw -o - "$plist")" == "$version" ]] || reject version
[[ "$(plutil -extract CFBundleIdentifier raw -o - "$plist")" == com.edgeswarm.node ]] || reject identifier
[[ "$(plutil -extract CFBundleExecutable raw -o - "$plist")" == edgeswarm-unified-node ]] || reject executable
codesign --verify --deep --strict "$app"
for name in edgeswarm-unified-node edgeswarm-node-setup edgeswarm-node-headless edgeswarm-node-supervisor-macos \
            edgeswarm-credential-broker-macos runtime/current/llama-server; do
  file="$app/Contents/MacOS/$name"
  ref="$canonical/Contents/MacOS/$name"
  for path in "$file" "$ref"; do
    [[ -f "$path" && -x "$path" && ! -L "$path" ]] || reject "invalid_${name##*/}"
  done
  [[ "$(lipo -archs "$file")" == arm64 ]] || reject "architecture_${name##*/}"
  codesign --verify --strict "$file"
  cmp -s "$file" "$ref" || reject "mismatch_${name##*/}"
  echo "PAYLOAD_ARM64=${name##*/} SHA256=$(shasum -a 256 "$file" | awk '{print $1}')"
done
macos="$app/Contents/MacOS"
runtime="$macos/runtime/current"
# Keep the five application executables and the complete 26-file runtime.
# Only signatures are allowed to change when the pinned input is sealed.
[[ -z "$(find "$macos" -type l -print)" ]] || reject symlink
[[ "$(find "$macos" -type f | wc -l)" -eq 31 ]] || reject executable_inventory
[[ "$(find "$runtime" -type f | wc -l)" -eq 26 ]] || reject runtime_inventory
while read -r hash name; do
  [[ "$name" == llama-server ]] && continue
  file="$runtime/$name"
  [[ -f "$file" && ! -L "$file" && "$name" == *.dylib ]] || reject runtime_file
  [[ "$(lipo -archs "$file")" == arm64 ]] || reject runtime_architecture
  codesign --verify --strict "$file"
done < "$root/scripts/macos-arm64-runtime.sha256"
echo "MACOS_ARM64_EXECUTABLES=5 RUNTIME_FILES=26"
if [[ "$app" != "$canonical" ]]; then
  diff -qr "$app/Contents" "$canonical/Contents" >/dev/null || reject bundle_contents_mismatch
fi
echo "MACOS_SEALED_PAYLOAD=PASS VERSION=$version"
