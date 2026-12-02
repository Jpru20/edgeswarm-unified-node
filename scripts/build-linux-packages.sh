#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

VERSION="$(awk -F'"' '/^version = "/ {print $2; exit}' src-tauri/Cargo.toml)"
HOST_ARCH="$(uname -m)"

case "$HOST_ARCH" in
    x86_64)
        ARCH="x64"
        DEB_ARCH="amd64"
        RPM_ARCH="x86_64"
        ;;
    aarch64|arm64)
        ARCH="arm64"
        DEB_ARCH="arm64"
        RPM_ARCH="aarch64"
        ;;
    *)
        echo "Unsupported Linux architecture: $HOST_ARCH"
        exit 1
        ;;
esac

NAME="EdgeSwarm_Node_Linux_${ARCH}_v${VERSION}"
OUT="$ROOT/release/linux/${VERSION}/${ARCH}"
BUILD_TARGET="${EDGESWARM_LINUX_BUILD_TARGET_DIR:-/tmp/edgeswarm-unified-node-build-${ARCH}-${VERSION}}"
PREBUILT="${EDGESWARM_PREBUILT_HEADLESS:-}"
PREBUILT_SETUP="${EDGESWARM_PREBUILT_SETUP:-}"
PREBUILT_VERIFY="${EDGESWARM_PREBUILT_UPDATE_VERIFY:-}"
EXPECTED_SHA="${EDGESWARM_EXPECTED_RUNTIME_SHA256:-}"
LLAMA_RUNTIME_DIR="${EDGESWARM_LLAMA_RUNTIME_DIR:-$HOME/edgeswarm-runtime-build/release/linux-${ARCH}/current}"
EXPECTED_LLAMA_SHA="${EDGESWARM_EXPECTED_LLAMA_SHA256:-}"

# LINUX_V174_PACKAGED_ACCELERATED_RUNTIME_VARIANTS
# CPU stays at runtime/current. Optional GPU runtimes are isolated
# under runtime/{cuda,vulkan}/current and must be explicitly verified.
CUDA_RUNTIME_DIR="${EDGESWARM_LLAMA_RUNTIME_CUDA_DIR:-}"
VULKAN_RUNTIME_DIR="${EDGESWARM_LLAMA_RUNTIME_VULKAN_DIR:-}"
EXPECTED_CUDA_SHA="${EDGESWARM_EXPECTED_LLAMA_CUDA_SHA256:-}"
EXPECTED_VULKAN_SHA="${EDGESWARM_EXPECTED_LLAMA_VULKAN_SHA256:-}"

rm -rf "$OUT"
mkdir -p "$OUT"

echo "VERSION=$VERSION"
echo "ARCH=$ARCH"
echo "DEB_ARCH=$DEB_ARCH"
echo "RPM_ARCH=$RPM_ARCH"

if [[ -n "$PREBUILT" ]]; then
    HEADLESS="$(cd "$(dirname "$PREBUILT")" && pwd)/$(basename "$PREBUILT")"
    [[ -n "$PREBUILT_SETUP" ]] || { echo "ERROR=prebuilt_setup_missing"; exit 1; }
    SETUP="$(cd "$(dirname "$PREBUILT_SETUP")" && pwd)/$(basename "$PREBUILT_SETUP")"
    test -x "$HEADLESS"
    test -x "$SETUP"
    [[ -n "$PREBUILT_VERIFY" ]] || { echo "ERROR=prebuilt_update_verifier_missing"; exit 1; }
    UPDATE_VERIFY="$(cd "$(dirname "$PREBUILT_VERIFY")" && pwd)/$(basename "$PREBUILT_VERIFY")"
    test -x "$UPDATE_VERIFY"
    echo "BUILD_MODE=prebuilt_headless"
else
    rm -rf "$BUILD_TARGET"
    mkdir -p "$BUILD_TARGET"

    (
        cd src-tauri
        CARGO_TARGET_DIR="$BUILD_TARGET" \
            cargo build --release --locked --no-default-features \
            --features release-helper-common \
            --bin edgeswarm-node-headless \
            --bin edgeswarm-node-setup \
            --bin edgeswarm-linux-update-verify
    )

    HEADLESS="$BUILD_TARGET/release/edgeswarm-node-headless"
    SETUP="$BUILD_TARGET/release/edgeswarm-node-setup"
    UPDATE_VERIFY="$BUILD_TARGET/release/edgeswarm-linux-update-verify"
    test -x "$UPDATE_VERIFY"
    test -x "$HEADLESS"
    test -x "$SETUP"
    echo "BUILD_MODE=native_headless"
fi

RUNTIME_SHA="$(sha256sum "$HEADLESS" | awk '{print $1}')"

# Root-owned installed identity, specific to the actual package format.
# Package hash is external release metadata; it cannot be embedded in itself.
write_installed_manifest_v181() {
    local dest="$1" kind="$2"
    printf '{"schemaVersion":1,"updateProtocol":"linux-release-manifest-v1","version":"%s","architecture":"%s","packageType":"%s","runtimeSha256":"%s"}\n' \
        "$VERSION" "$ARCH" "$kind" "$RUNTIME_SHA" > "$dest/PACKAGE_MANIFEST.json"
    chmod 0644 "$dest/PACKAGE_MANIFEST.json"
}

echo "HEADLESS=$HEADLESS"
echo "SETUP=$SETUP"
echo "RUNTIME_SHA256=$RUNTIME_SHA"

if [[ -n "$EXPECTED_SHA" && "$RUNTIME_SHA" != "$EXPECTED_SHA" ]]; then
    echo "ERROR=runtime_sha_mismatch"
    echo "EXPECTED=$EXPECTED_SHA"
    echo "ACTUAL=$RUNTIME_SHA"
    exit 1
fi

LLAMA_SERVER="$LLAMA_RUNTIME_DIR/llama-server"
test -x "$LLAMA_SERVER" || { echo "ERROR=llama_runtime_missing"; exit 1; }
LLAMA_SHA="$(sha256sum "$LLAMA_SERVER" | awk '{print $1}')"
echo "LLAMA_RUNTIME_SHA256=$LLAMA_SHA"
[[ -n "$EXPECTED_LLAMA_SHA" ]] || { echo "ERROR=expected_llama_sha_required"; exit 1; }
[[ "$LLAMA_SHA" == "$EXPECTED_LLAMA_SHA" ]] || { echo "ERROR=llama_runtime_sha_mismatch"; exit 1; }

if [[ -n "$CUDA_RUNTIME_DIR" ]]; then
    [[ -n "$EXPECTED_CUDA_SHA" ]] || { echo "ERROR=cuda_runtime_sha_required"; exit 1; }
    test -x "$CUDA_RUNTIME_DIR/llama-server" || { echo "ERROR=cuda_runtime_missing"; exit 1; }
    test -f "$CUDA_RUNTIME_DIR/libggml-cuda.so" || { echo "ERROR=cuda_backend_missing"; exit 1; }
    ACTUAL_CUDA_SHA="$(sha256sum "$CUDA_RUNTIME_DIR/llama-server" | awk '{print $1}')"
    [[ "$ACTUAL_CUDA_SHA" == "$EXPECTED_CUDA_SHA" ]] || { echo "ERROR=cuda_runtime_sha_mismatch"; exit 1; }
    echo "LLAMA_CUDA_RUNTIME_SHA256=$ACTUAL_CUDA_SHA"
fi

if [[ -n "$VULKAN_RUNTIME_DIR" ]]; then
    [[ -n "$EXPECTED_VULKAN_SHA" ]] || { echo "ERROR=vulkan_runtime_sha_required"; exit 1; }
    test -x "$VULKAN_RUNTIME_DIR/llama-server" || { echo "ERROR=vulkan_runtime_missing"; exit 1; }
    test -f "$VULKAN_RUNTIME_DIR/libggml-vulkan.so" || { echo "ERROR=vulkan_backend_missing"; exit 1; }
    ACTUAL_VULKAN_SHA="$(sha256sum "$VULKAN_RUNTIME_DIR/llama-server" | awk '{print $1}')"
    [[ "$ACTUAL_VULKAN_SHA" == "$EXPECTED_VULKAN_SHA" ]] || { echo "ERROR=vulkan_runtime_sha_mismatch"; exit 1; }
    echo "LLAMA_VULKAN_RUNTIME_SHA256=$ACTUAL_VULKAN_SHA"
fi

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

PAYLOAD="$TMP/payload"

install -d "$PAYLOAD/usr/lib/edgeswarm-node"
install -m 0755 "$HEADLESS" \
    "$PAYLOAD/usr/lib/edgeswarm-node/edgeswarm-node-headless"
install -m 0755 "$SETUP" \
    "$PAYLOAD/usr/lib/edgeswarm-node/edgeswarm-node-setup"
install -m 0755 "$UPDATE_VERIFY" \
    "$PAYLOAD/usr/lib/edgeswarm-node/edgeswarm-linux-update-verify"
install -m 0755 packaging/linux/edgeswarm-linux-auto-update.py \
    "$PAYLOAD/usr/lib/edgeswarm-node/edgeswarm-linux-auto-update.py"

install -d "$PAYLOAD/usr/lib/edgeswarm-node/runtime/current"
cp -a "$LLAMA_RUNTIME_DIR/." "$PAYLOAD/usr/lib/edgeswarm-node/runtime/current/"

if [[ -n "$CUDA_RUNTIME_DIR" ]]; then
    mkdir -p "$PAYLOAD/usr/lib/edgeswarm-node/runtime/cuda/current"
    cp -a "$CUDA_RUNTIME_DIR/." "$PAYLOAD/usr/lib/edgeswarm-node/runtime/cuda/current/"
fi
if [[ -n "$VULKAN_RUNTIME_DIR" ]]; then
    mkdir -p "$PAYLOAD/usr/lib/edgeswarm-node/runtime/vulkan/current"
    cp -a "$VULKAN_RUNTIME_DIR/." "$PAYLOAD/usr/lib/edgeswarm-node/runtime/vulkan/current/"
fi

install -d "$PAYLOAD/usr/bin"
ln -s ../lib/edgeswarm-node/edgeswarm-node-headless \
    "$PAYLOAD/usr/bin/edgeswarm-node"
ln -s ../lib/edgeswarm-node/edgeswarm-node-headless \
    "$PAYLOAD/usr/bin/edgeswarm-node-headless"
ln -s ../lib/edgeswarm-node/edgeswarm-node-setup \
    "$PAYLOAD/usr/bin/edgeswarm-node-setup"
ln -s ../lib/edgeswarm-node/edgeswarm-node-setup \
    "$PAYLOAD/usr/bin/edgeswarm-node-status"

install -d "$PAYLOAD/usr/lib/systemd/system"
install -m 0644 packaging/linux/edgeswarm-node-headless@.service \
    "$PAYLOAD/usr/lib/systemd/system/edgeswarm-node-headless@.service"
install -m 0644 packaging/linux/edgeswarm-node-updater.service \
    "$PAYLOAD/usr/lib/systemd/system/edgeswarm-node-updater.service"
install -m 0644 packaging/linux/edgeswarm-node-updater.timer \
    "$PAYLOAD/usr/lib/systemd/system/edgeswarm-node-updater.timer"

install -d "$PAYLOAD/usr/share/doc/edgeswarm-node"
install -m 0644 packaging/linux/node.env.example \
    "$PAYLOAD/usr/share/doc/edgeswarm-node/node.env.example"
install -m 0644 packaging/linux/README-headless.txt \
    "$PAYLOAD/usr/share/doc/edgeswarm-node/README-headless.txt"

echo
echo "=== TAR.GZ ==="

TARROOT="$TMP/$NAME"
mkdir -p "$TARROOT/bin" "$TARROOT/share" "$TARROOT/runtime/current"

printf '%s\n' "$ARCH" > "$TARROOT/ARCH"
printf '%s\n' "$VERSION" > "$TARROOT/VERSION"
write_installed_manifest_v181 "$TARROOT" tar.gz

install -m 0755 "$HEADLESS" \
    "$TARROOT/bin/edgeswarm-node-headless"
install -m 0755 "$SETUP" \
    "$TARROOT/bin/edgeswarm-node-setup"
install -m 0755 "$UPDATE_VERIFY" \
    "$TARROOT/bin/edgeswarm-linux-update-verify"
install -m 0755 packaging/linux/edgeswarm-linux-auto-update.py \
    "$TARROOT/bin/edgeswarm-linux-auto-update.py"
cp -a "$LLAMA_RUNTIME_DIR/." "$TARROOT/runtime/current/"
if [[ -n "$CUDA_RUNTIME_DIR" ]]; then
    mkdir -p "$TARROOT/runtime/cuda/current"
    cp -a "$CUDA_RUNTIME_DIR/." "$TARROOT/runtime/cuda/current/"
fi
if [[ -n "$VULKAN_RUNTIME_DIR" ]]; then
    mkdir -p "$TARROOT/runtime/vulkan/current"
    cp -a "$VULKAN_RUNTIME_DIR/." "$TARROOT/runtime/vulkan/current/"
fi
install -m 0755 packaging/linux/install-tar.sh \
    "$TARROOT/install.sh"
install -m 0644 packaging/linux/edgeswarm-node-headless@.service \
    "$TARROOT/share/edgeswarm-node-headless@.service"
install -m 0644 packaging/linux/edgeswarm-node-updater.service \
    "$TARROOT/share/edgeswarm-node-updater.service"
install -m 0644 packaging/linux/edgeswarm-node-updater.timer \
    "$TARROOT/share/edgeswarm-node-updater.timer"
install -m 0644 packaging/linux/node.env.example \
    "$TARROOT/share/node.env.example"
install -m 0644 packaging/linux/README-headless.txt \
    "$TARROOT/share/README-headless.txt"

(
    cd "$TMP"
    tar -czf "$OUT/${NAME}.tar.gz" "$NAME"
)

echo
echo "=== DEB ==="

DEBROOT="$TMP/deb"
cp -a "$PAYLOAD" "$DEBROOT"
write_installed_manifest_v181 "$DEBROOT/usr/lib/edgeswarm-node" deb
mkdir -p "$DEBROOT/DEBIAN"

DPKG_WORK="$TMP/dpkg-work"
mkdir -p "$DPKG_WORK/debian/edgeswarm-node"
cp -a "$PAYLOAD/usr" "$DPKG_WORK/debian/edgeswarm-node/"

cat > "$DPKG_WORK/debian/control" <<CONTROL
Source: edgeswarm-node
Section: utils
Priority: optional
Maintainer: EdgeSwarm <hello@joinswarm.io>
Standards-Version: 4.6.0

Package: edgeswarm-node
Architecture: $DEB_ARCH
Description: EdgeSwarm unified headless provider node
CONTROL

SHLIB_OUTPUT="$(
    cd "$DPKG_WORK" &&
    dpkg-shlibdeps -O \
        -l"debian/edgeswarm-node/usr/lib/edgeswarm-node/runtime/current" \
        -e"debian/edgeswarm-node/usr/lib/edgeswarm-node/edgeswarm-node-headless" \
        -e"debian/edgeswarm-node/usr/lib/edgeswarm-node/runtime/current/llama-server" \
        -e"debian/edgeswarm-node/usr/lib/edgeswarm-node/edgeswarm-node-setup" \
        -e"debian/edgeswarm-node/usr/lib/edgeswarm-node/edgeswarm-linux-update-verify" \
        2>"$TMP/dpkg-shlibdeps.log"
)"

DEB_DEPENDS="$(
    printf '%s\n' "$SHLIB_OUTPUT" |
    sed -n 's/^shlibs:Depends=//p' |
    head -n 1
)"

if [[ -z "$DEB_DEPENDS" ]]; then
    cat "$TMP/dpkg-shlibdeps.log"
    echo "ERROR=debian_dependencies_missing"
    exit 1
fi

echo "DEB_DEPENDS=$DEB_DEPENDS"

cat > "$DEBROOT/DEBIAN/control" <<CONTROL
Package: edgeswarm-node
Version: $VERSION
Section: utils
Priority: optional
Architecture: $DEB_ARCH
Maintainer: EdgeSwarm <hello@joinswarm.io>
Depends: $DEB_DEPENDS, python3 (>= 3.9), ca-certificates, systemd
Description: EdgeSwarm unified headless provider node
 Headless EdgeSwarm provider node for Linux servers, desktops and laptops.
CONTROL

cat > "$DEBROOT/DEBIAN/preinst" <<'PRE'
#!/bin/sh
if [ -d /run/systemd/system ]; then
    units=$(systemctl list-units --type=service --state=active,activating,deactivating --plain --no-legend --no-pager 'edgeswarm-node-headless@*.service') || exit 1
    if [ -n "$units" ]; then
        echo "Swarm service must be drained and stopped before package installation" >&2
        exit 1
    fi
fi
exit 0
PRE
cat > "$DEBROOT/DEBIAN/postinst" <<'POST'
#!/bin/sh
if [ -d /run/systemd/system ]; then
    systemctl daemon-reload || exit 1
    systemctl enable --now edgeswarm-node-updater.timer || exit 1
fi
exit 0
POST

cat > "$DEBROOT/DEBIAN/postrm" <<'POST'
#!/bin/sh
case "$1" in remove|purge)
    systemctl disable --now edgeswarm-node-updater.timer >/dev/null 2>&1 || true;;
esac
systemctl daemon-reload >/dev/null 2>&1 || true
exit 0
POST

chmod 0755 "$DEBROOT/DEBIAN/preinst" "$DEBROOT/DEBIAN/postinst" "$DEBROOT/DEBIAN/postrm"

dpkg-deb --build \
    --root-owner-group \
    "$DEBROOT" \
    "$OUT/${NAME}.deb"

echo
echo "=== RPM ==="

if command -v rpmbuild >/dev/null 2>&1; then
    TOP="$TMP/rpmbuild"
    mkdir -p "$TOP"/{BUILD,BUILDROOT,RPMS,SOURCES,SPECS,SRPMS}
    write_installed_manifest_v181 "$PAYLOAD/usr/lib/edgeswarm-node" rpm

    (
        cd "$PAYLOAD"
        tar -czf "$TOP/SOURCES/edgeswarm-node-payload.tar.gz" .
    )

    cat > "$TOP/SPECS/edgeswarm-node.spec" <<SPEC
Name: edgeswarm-node
Version: $VERSION
Release: 1
Summary: EdgeSwarm unified headless provider node
License: Proprietary
BuildArch: $RPM_ARCH
Requires: python3 >= 3.9, ca-certificates, systemd
Source0: edgeswarm-node-payload.tar.gz

%global __strip /bin/true
# LINUX_V174_OPTIONAL_GPU_RUNTIME_DEPENDENCY_ISOLATION
# CUDA and Vulkan runtimes are bundled but loaded only when selected.
# Their ELF dependencies must not prevent CPU-only RPM installation.
# Retain dependency generation for the headless node, setup, and CPU runtime.
%global __requires_exclude_from ^/usr/lib/edgeswarm-node/runtime/(cuda|vulkan)/current/.*$
%global __provides_exclude_from ^/usr/lib/edgeswarm-node/runtime/(cuda|vulkan)/current/.*$

%description
Headless EdgeSwarm provider node for Linux servers, desktops and laptops.

%prep

%build

%install
mkdir -p %{buildroot}
tar -xzf %{SOURCE0} -C %{buildroot}

%files
/usr/lib/edgeswarm-node
/usr/bin/edgeswarm-node
/usr/bin/edgeswarm-node-headless
/usr/bin/edgeswarm-node-setup
/usr/bin/edgeswarm-node-status
/usr/lib/systemd/system/edgeswarm-node-headless@.service
/usr/lib/systemd/system/edgeswarm-node-updater.service
/usr/lib/systemd/system/edgeswarm-node-updater.timer
/usr/share/doc/edgeswarm-node

%pre
if [ -d /run/systemd/system ]; then
    units=\$(/bin/systemctl list-units --type=service --state=active,activating,deactivating --plain --no-legend --no-pager 'edgeswarm-node-headless@*.service') || exit 1
    if [ -n "\$units" ]; then
        echo "Swarm service must be drained and stopped before package installation" >&2
        exit 1
    fi
fi

%post
if [ -d /run/systemd/system ]; then
    /bin/systemctl daemon-reload || exit 1
    /bin/systemctl enable --now edgeswarm-node-updater.timer || exit 1
fi

%postun
if [ "\$1" -eq 0 ]; then
    /bin/systemctl disable --now edgeswarm-node-updater.timer >/dev/null 2>&1 || :
fi
/bin/systemctl daemon-reload >/dev/null 2>&1 || :

%changelog
* Tue Aug 25 2026 EdgeSwarm <hello@joinswarm.io> - $VERSION-1
- Unified Linux headless beta package
SPEC

    rpmbuild -bb \
        --define "_topdir $TOP" \
        "$TOP/SPECS/edgeswarm-node.spec"

    RPM_FILE="$(find "$TOP/RPMS" -type f -name '*.rpm' -print -quit)"
    test -n "$RPM_FILE"
    cp "$RPM_FILE" "$OUT/${NAME}.rpm"

    echo "RPM_BUILD=PASS"
else
    echo "RPM_BUILD=SKIPPED_RPMBUILD_NOT_INSTALLED"
fi

echo
echo "=== RELEASE HASHES ==="

(
    cd "$OUT"
    sha256sum "$NAME".tar.gz "$NAME".deb > SHA256SUMS.txt

    if [[ -f "$NAME.rpm" ]]; then
        sha256sum "$NAME.rpm" >> SHA256SUMS.txt
    fi

    cat SHA256SUMS.txt
)

echo
echo "=== PACKAGE CONTENT CHECK ==="

dpkg-deb -f "$OUT/${NAME}.deb" Package Version Architecture

dpkg-deb -c "$OUT/${NAME}.deb" |
    grep -E 'edgeswarm-node-headless|systemd'

tar -tzf "$OUT/${NAME}.tar.gz" |
    grep -E 'edgeswarm-node-headless|install\.sh'

echo
echo "LINUX_PACKAGE_BUILD_COMPLETE=true"
echo "OUTPUT_DIR=$OUT"
