#!/bin/bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

CONFIG="${1:-$ROOT/.env.release.local}"
TARGET="${2:-}"
EXPECTED_SOURCE_REF="${3:?verified_macos_source_ref_required}"

if [[ "$(uname -sm)" != 'Darwin arm64' || "$(rustc --print host-tuple)" != aarch64-apple-darwin ]]; then
  echo "ERROR=native_apple_silicon_required" >&2
  exit 1
fi

# The normal three-argument invocation still builds and signs in one pass.
# A detached build can pause at the sealed archive. Only the foreground
# terminal can finish that exact archive with the existing Tauri signer.
PHASE="${4:-complete}"
case "$PHASE" in
  complete) ;;
  prepare|finish) [[ -n "$TARGET" ]] || exit 1 ;;
  *) echo "ERROR=unknown_macos_build_phase" >&2; exit 1 ;;
esac
HEAD="$(git rev-parse HEAD)"
ORIGIN="$(git rev-parse --verify "$EXPECTED_SOURCE_REF^{commit}")"

if [ "$HEAD" != "$ORIGIN" ]; then
  echo "ERROR=release_source_not_at_expected_ref expected=$EXPECTED_SOURCE_REF actual=$HEAD" >&2
  exit 1
fi


if [[ "$PHASE" != finish ]]; then
  if [ -n "$(git status --porcelain --untracked-files=no)" ]; then
    echo "ERROR=release_worktree_not_clean" >&2
    exit 1
  fi

  if [[ ! -f "$CONFIG" ]]; then
    echo "ERROR=release_config_missing" >&2
    exit 1
  fi
  set -a
  . "$CONFIG"
  set +a
fi
INTERACTIVE_SIGNING="${SWARM_MAC_INTERACTIVE_SIGNING:-0}"
if [[ "$PHASE" != complete ]]; then INTERACTIVE_SIGNING=1; fi
if [[ "$INTERACTIVE_SIGNING" == 1 ]]; then
  unset TAURI_SIGNING_PRIVATE_KEY TAURI_SIGNING_PRIVATE_KEY_PATH TAURI_SIGNING_PRIVATE_KEY_PASSWORD
  UPDATER_KEY_PATH="$HOME/.tauri/edgeswarm-updater-v2.key"
  if [[ "$PHASE" != prepare && (! -s "$UPDATER_KEY_PATH" || ! -r "$UPDATER_KEY_PATH") ]]; then
    echo "ERROR=macos_updater_key_missing" >&2
    exit 1
  fi
fi

if [[ "$PHASE" != finish ]]; then
URL="${EDGESWARM_DEFAULT_SUPABASE_URL:-}"
KEY="${EDGESWARM_DEFAULT_SUPABASE_ANON_KEY:-}"

if [[ "$URL" != https://* ]]; then
  echo "ERROR=release_supabase_url_invalid" >&2
  exit 1
fi

if [ "${#KEY}" -lt 50 ]; then
  echo "ERROR=release_supabase_anon_key_invalid" >&2
  exit 1
fi

unset SUPABASE_URL
unset SUPABASE_ANON_KEY
unset EDGESWARM_SUPABASE_URL
unset EDGESWARM_SUPABASE_ANON_KEY

if [ -z "$TARGET" ]; then
  SHORT="$(git rev-parse --short=7 HEAD)"
  STAMP="$(date +%Y%m%d-%H%M%S)"
  TARGET="$HOME/edgeswarm-macos-release-build-$SHORT-$STAMP"
fi

export CARGO_TARGET_DIR="$TARGET"

if [[ "$PHASE" == prepare ]]; then
  EDGESWARM_MACOS_LLAMA_RUNTIME_DIR="${5:?verified_runtime_dir_required}"
fi
echo "RELEASE_CONFIG_VALID=PASS"
echo "SOURCE_COMMIT=$HEAD"
echo "TARGET_DIR=$TARGET"

# MACOS_BACKGROUND_HELPERS_V1
cargo build --locked \
  --manifest-path "$ROOT/src-tauri/Cargo.toml" \
  --release \
  --no-default-features \
  --features release-helper-common,release-helper-macos \
  --bin edgeswarm-node-headless \
  --bin edgeswarm-node-supervisor-macos \
  --bin edgeswarm-credential-broker-macos

echo "MACOS_BACKGROUND_HELPERS_BUILT=PASS"
cargo build --locked --manifest-path "$ROOT/src-tauri/Cargo.toml" --release \
  --no-default-features --features dev-tools --bin desktop-artifact-check

# Generate macOS icon.icns and the shared native icon sizes from the source mark
# after the clean-source gate, before the existing signed app packaging step.
npm run tauri icon -- src/assets/swarm-logo.png
if [ "$INTERACTIVE_SIGNING" = 1 ]; then
  npm run tauri build -- --bundles app --config '{"bundle":{"createUpdaterArtifacts":false}}'
else
  npm run tauri build -- --bundles app
fi

APP="$TARGET/release/bundle/macos/Swarm.app"
APP_EXE="$APP/Contents/MacOS/edgeswarm-unified-node"
RAW_EXE="$TARGET/release/edgeswarm-unified-node"

RAW_HEADLESS="$TARGET/release/edgeswarm-node-headless"
RAW_SUPERVISOR="$TARGET/release/edgeswarm-node-supervisor-macos"
RAW_BROKER="$TARGET/release/edgeswarm-credential-broker-macos"

APP_HEADLESS="$APP/Contents/MacOS/edgeswarm-node-headless"
APP_SUPERVISOR="$APP/Contents/MacOS/edgeswarm-node-supervisor-macos"
APP_BROKER="$APP/Contents/MacOS/edgeswarm-credential-broker-macos"

test -x "$RAW_HEADLESS" || {
  echo "ERROR=macos_headless_helper_missing" >&2
  exit 1
}

test -x "$RAW_SUPERVISOR" || {
  echo "ERROR=macos_supervisor_helper_missing" >&2
  exit 1
}

test -x "$RAW_BROKER" || {
  echo "ERROR=macos_credential_broker_missing" >&2
  exit 1
}

cp "$RAW_HEADLESS" "$APP_HEADLESS"
cp "$RAW_SUPERVISOR" "$APP_SUPERVISOR"
cp "$RAW_BROKER" "$APP_BROKER"

chmod +x   "$APP_HEADLESS"   "$APP_SUPERVISOR"   "$APP_BROKER"

echo "MACOS_HEADLESS_HELPER_PACKAGED=PASS"
echo "MACOS_SUPERVISOR_HELPER_PACKAGED=PASS"
echo "MACOS_CREDENTIAL_BROKER_PACKAGED=PASS"

if [ ! -f "$APP_EXE" ]; then
  echo "ERROR=macos_app_payload_missing" >&2
  exit 1
fi

LC_ALL=C grep -aFq -- "$URL" "$APP_EXE" || {
  echo "ERROR=app_payload_supabase_url_not_found" >&2
  exit 1
}

LC_ALL=C grep -aFq -- "$KEY" "$APP_EXE" || {
  echo "ERROR=app_payload_supabase_anon_key_not_found" >&2
  exit 1
}

echo "APP_PAYLOAD_CONFIG_VERIFIED=PASS"
echo "GUI_EXECUTABLE_PATH=$APP_EXE"

# UNIFIED_BUNDLED_LLAMA_RUNTIME_V1
LLAMA_RUNTIME_SOURCE="${EDGESWARM_MACOS_LLAMA_RUNTIME_DIR:-$HOME/edgeswarm-runtime-build/release/macos-arm64/current}"
LLAMA_RUNTIME_EXPECTED_SHA="5b60f606c7dd72e9d1dcbc35a8871268ac507fc5f59d856609604ad080450942"
LLAMA_RUNTIME_DEST="$APP/Contents/MacOS/runtime/current"

[[ -x "$LLAMA_RUNTIME_SOURCE/llama-server" && ! -L "$LLAMA_RUNTIME_SOURCE/llama-server" \
  && "$(lipo -archs "$LLAMA_RUNTIME_SOURCE/llama-server")" == arm64 ]] || {
    echo "ERROR=macos_llama_runtime_missing" >&2
    exit 1
}

check_input_v191() {
  local dir="$1"
  [[ -d "$dir" && ! -L "$dir" && -z "$(find "$dir" -mindepth 1 ! -type f -print)" ]]
  [[ "$(find "$dir" -type f | wc -l)" -eq 26 ]]
  (cd "$dir" && shasum -a 256 -c "$ROOT/scripts/macos-arm64-runtime.sha256" >/dev/null)
}
check_input_v191 "$LLAMA_RUNTIME_SOURCE"
ACTUAL_LLAMA_SHA="$(shasum -a 256 "$LLAMA_RUNTIME_SOURCE/llama-server" | awk "{print \$1}")"
test "$ACTUAL_LLAMA_SHA" = "$LLAMA_RUNTIME_EXPECTED_SHA" || {
    echo "ERROR=macos_llama_runtime_sha_mismatch" >&2
    echo "EXPECTED=$LLAMA_RUNTIME_EXPECTED_SHA" >&2
    echo "ACTUAL=$ACTUAL_LLAMA_SHA" >&2
    exit 1
}

rm -rf "$LLAMA_RUNTIME_DEST"
mkdir -p "$LLAMA_RUNTIME_DEST"
cp -a "$LLAMA_RUNTIME_SOURCE/." "$LLAMA_RUNTIME_DEST/"

check_input_v191 "$LLAMA_RUNTIME_DEST"
while read -r hash name; do
  codesign --force --sign - --timestamp=none "$LLAMA_RUNTIME_DEST/$name"
done < "$ROOT/scripts/macos-arm64-runtime.sha256"

echo "MACOS_LLAMA_RUNTIME_SHA256=$ACTUAL_LLAMA_SHA"
"$LLAMA_RUNTIME_DEST/llama-server" --version 2>&1 | sed -n '1,3p'
echo "MACOS_BUNDLED_LLAMA_RUNTIME=PASS"

# Seal the completed beta app bundle before hashing/packaging.
# This is ad-hoc signing only; Developer ID/notarization remains future work.
APP_HELPER="$APP/Contents/MacOS/edgeswarm-node-headless"
APP_SUPERVISOR="$APP/Contents/MacOS/edgeswarm-node-supervisor-macos"
APP_BROKER="$APP/Contents/MacOS/edgeswarm-credential-broker-macos"

test -x "$APP_HELPER" || {
    echo "ERROR=macos_headless_payload_missing" >&2
    exit 1
}

test -x "$APP_SUPERVISOR" || {
    echo "ERROR=macos_supervisor_payload_missing" >&2
    exit 1
}

test -x "$APP_BROKER" || {
    echo "ERROR=macos_credential_broker_payload_missing" >&2
    exit 1
}

codesign --force --sign - --timestamp=none "$APP/Contents/MacOS/edgeswarm-node-setup"
codesign --force --sign - --timestamp=none "$APP_HELPER"
codesign --force --sign - --timestamp=none "$APP_SUPERVISOR"
codesign --force --sign - --timestamp=none "$APP_BROKER"

codesign --verify --strict --verbose=2 "$APP_HELPER"
codesign --verify --strict --verbose=2 "$APP_SUPERVISOR"
codesign --verify --strict --verbose=2 "$APP_BROKER"

echo "MACOS_HEADLESS_HELPER_SIGNATURE=PASS"
echo "MACOS_SUPERVISOR_HELPER_SIGNATURE=PASS"
echo "MACOS_CREDENTIAL_BROKER_SIGNATURE=PASS"

codesign --force --sign - --timestamp=none "$APP"

codesign --verify --deep --strict --verbose=2 "$APP"

test -f "$APP/Contents/_CodeSignature/CodeResources"

"$ROOT/scripts/verify-macos-payload.sh" "$APP" "$APP"
echo "MACOS_APP_BUNDLE_SIGNATURE=PASS"

printf 'GUI_EXECUTABLE_SHA256='
shasum -a 256 "$APP_EXE" | awk '{print $1}'
# Production heartbeats use current_exe() in the headless provider.
echo "CANONICAL_RUNTIME_PATH=$APP_HEADLESS"
printf 'CANONICAL_RUNTIME_SHA256='
shasum -a 256 "$APP_HEADLESS" | awk '{print $1}'

if [ -f "$RAW_EXE" ]; then
  printf 'PRE_BUNDLE_RUNTIME_SHA256='
  shasum -a 256 "$RAW_EXE" | awk '{print $1}'
fi

# FINAL_MACOS_UPDATER_REPACK_V1
# Always create the updater from the final sealed app. An archive produced
# during initial bundling would be missing the signed helpers and runtime.

UPDATER_ARCHIVE="$TARGET/release/bundle/macos/Swarm.app.tar.gz"
UPDATER_SIGNATURE="${UPDATER_ARCHIVE}.sig"

rm -f \
  "$UPDATER_ARCHIVE" \
  "$UPDATER_SIGNATURE"

COPYFILE_DISABLE=1 \
tar -czf "$UPDATER_ARCHIVE" \
  -C "$(dirname "$APP")" \
  "$(basename "$APP")"

if [[ "$PHASE" == prepare ]]; then
  printf 'PREPARED_UPDATER_SHA256='
  shasum -a 256 "$UPDATER_ARCHIVE" | awk '{print $1}'
  echo "MACOS_PRIVATE_PREPARATION=PASS"
  exit 0
fi
else
  APP="$TARGET/release/bundle/macos/Swarm.app"
  LLAMA_RUNTIME_DEST="$APP/Contents/MacOS/runtime/current"
  UPDATER_ARCHIVE="$TARGET/release/bundle/macos/Swarm.app.tar.gz"
  UPDATER_SIGNATURE="${UPDATER_ARCHIVE}.sig"
  # Generating the icon set may refresh tracked icons in this private checkout.
  git diff --exit-code --quiet HEAD -- . ':(exclude)src-tauri/icons/**' || {
    echo "ERROR=release_worktree_changed" >&2
    exit 1
  }
  [[ -s "$UPDATER_ARCHIVE" && ! -L "$UPDATER_ARCHIVE" &&
    "$(shasum -a 256 "$UPDATER_ARCHIVE" | awk '{print $1}')" == "${5:?prepared_digest_required}" ]] || {
    echo "ERROR=prepared_archive_changed" >&2
    exit 1
  }
fi

# Check the actual contents before the interactive signer sees the archive.
UPDATER_VERIFY_DIR="$(mktemp -d)"

cleanup_updater_verify_v1() {
  rm -rf "$UPDATER_VERIFY_DIR"
}

trap cleanup_updater_verify_v1 EXIT

tar -xzf \
  "$UPDATER_ARCHIVE" \
  -C "$UPDATER_VERIFY_DIR"

UPDATER_APP="$UPDATER_VERIFY_DIR/Swarm.app"
UPDATER_LLAMA="$UPDATER_APP/Contents/MacOS/runtime/current/llama-server"

test -d "$UPDATER_APP"
test -x "$UPDATER_LLAMA"

UPDATER_LLAMA_SHA="$(
  shasum -a 256 "$UPDATER_LLAMA" |
  awk '{print $1}'
)"

FINAL_APP_LLAMA_SHA="$(
  shasum -a 256 \
    "$APP/Contents/MacOS/runtime/current/llama-server" |
  awk '{print $1}'
)"

echo "MACOS_FINAL_APP_LLAMA_SHA256=$FINAL_APP_LLAMA_SHA"

if [[ "$UPDATER_LLAMA_SHA" != "$FINAL_APP_LLAMA_SHA" ]]; then
  echo "ERROR=MACOS_UPDATER_LLAMA_SHA_MISMATCH"
  exit 1
fi

"$ROOT/scripts/verify-macos-payload.sh" "$UPDATER_APP" "$APP"

echo "MACOS_FINAL_UPDATER_ARCHIVE=PASS"
echo "MACOS_FINAL_UPDATER_LLAMA_SHA256=$UPDATER_LLAMA_SHA"

cleanup_updater_verify_v1
trap - EXIT

if [[ "$PHASE" == finish && -s "$UPDATER_SIGNATURE" ]] &&
    "$TARGET/release/desktop-artifact-check" "$UPDATER_ARCHIVE" >/dev/null 2>&1; then
  echo "MACOS_PRIOR_SIGNATURE_REUSED=PASS"
elif [ "$INTERACTIVE_SIGNING" = 1 ]; then
  for attempt in 1 2; do
    printf '\nSwarm updater signing on this Mac. Enter the existing updater key password (hidden).\n' >/dev/tty
    if "$ROOT/node_modules/.bin/tauri" signer sign --private-key-path "$UPDATER_KEY_PATH" "$UPDATER_ARCHIVE"; then
      break
    fi
    if [ "$attempt" = 2 ]; then
      echo "ERROR=macos_updater_signature_failed" >&2
      exit 1
    fi
    printf 'Tauri could not sign the archive. One attempt remains.\n' >/dev/tty
  done
else
  npm run tauri signer sign -- "$UPDATER_ARCHIVE"
fi

test -s "$UPDATER_ARCHIVE"
test -s "$UPDATER_SIGNATURE"
"$TARGET/release/desktop-artifact-check" "$UPDATER_ARCHIVE"
echo "MACOS_TAURI_UPDATER_SIGNATURE_VERIFIED=PASS"

VERSION="$(awk -F'"' '/^version = "/ {print $2; exit}' src-tauri/Cargo.toml)"
DMG="$TARGET/release/bundle/dmg/Swarm_${VERSION}_arm64.dmg"
"$ROOT/scripts/package-macos-dmg.sh" "$APP" "$DMG"

(
  cd "$TARGET/release/bundle"
  shasum -a 256 "dmg/${DMG##*/}" macos/Swarm.app.tar.gz macos/Swarm.app.tar.gz.sig > SHA256SUMS
  shasum -a 256 -c SHA256SUMS
)
echo "MACOS_RELEASE_BUILD_COMPLETE=PASS"
