#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT_DIR"

VERSION="$(awk -F'"' '/^version =/{print $2; exit}' Cargo.toml)"
DPKG_ARCH="$(dpkg --print-architecture)"
PKG_NAME="flowrust"
OUT_DIR="${ROOT_DIR}/dist"
STAGE_DIR="${ROOT_DIR}/target/deb-stage/${PKG_NAME}_${VERSION}_${DPKG_ARCH}"

FEATURES=()
if [[ "${WISPR_UNIX_HOTKEY:-0}" == "1" ]]; then
    FEATURES+=(--features unix-global-hotkey)
fi

echo "==> Building ${PKG_NAME} v${VERSION} (${DPKG_ARCH}) in release mode..."
cargo build --release "${FEATURES[@]}"

rm -rf "$STAGE_DIR"
mkdir -p \
    "${STAGE_DIR}/DEBIAN" \
    "${STAGE_DIR}/usr/bin" \
    "${STAGE_DIR}/usr/share/applications" \
    "${STAGE_DIR}/etc/xdg/autostart" \
    "${STAGE_DIR}/usr/share/icons/hicolor/scalable/apps"

install -m 0755 "${ROOT_DIR}/target/release/flowrust" "${STAGE_DIR}/usr/bin/flowrust"
install -m 0644 "${ROOT_DIR}/packaging/ubuntu/flowrust.desktop" "${STAGE_DIR}/usr/share/applications/flowrust.desktop"
install -m 0644 "${ROOT_DIR}/packaging/ubuntu/flowrust-autostart.desktop" "${STAGE_DIR}/etc/xdg/autostart/flowrust.desktop"
install -m 0644 "${ROOT_DIR}/assets/wispr-flow.svg" "${STAGE_DIR}/usr/share/icons/hicolor/scalable/apps/flowrust.svg"

cat > "${STAGE_DIR}/DEBIAN/conffiles" <<'EOF'
/etc/xdg/autostart/flowrust.desktop
EOF

cat > "${STAGE_DIR}/DEBIAN/control" <<EOF
Package: ${PKG_NAME}
Version: ${VERSION}
Section: utils
Priority: optional
Architecture: ${DPKG_ARCH}
Maintainer: Open-Source Contributors <https://github.com/habitual69/flowrust>
Depends: libc6, libasound2t64 | libasound2, libgl1, libegl1, libx11-6, libxkbcommon0, ca-certificates
Recommends: xclip | wl-clipboard, xdotool | wtype
Homepage: https://github.com/habitual69/flowrust
Description: FlowRust - unofficial lightweight Rust dictation overlay & CLI
 Independent open-source client written in Rust for low-spec systems with live
 streaming dictation, meeting notes, and stdio MCP integration.
 Requires your own valid Wispr Flow account and active subscription.
 Installs /etc/xdg/autostart/flowrust.desktop for automatic login launch.
EOF

cat > "${STAGE_DIR}/DEBIAN/postinst" <<'EOF'
#!/usr/bin/env sh
set -e
if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database -q /usr/share/applications || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor || true
fi
EOF
chmod 0755 "${STAGE_DIR}/DEBIAN/postinst"

mkdir -p "$OUT_DIR"
DEB_PATH="${OUT_DIR}/${PKG_NAME}_${VERSION}_${DPKG_ARCH}.deb"
dpkg-deb --build --root-owner-group "$STAGE_DIR" "$DEB_PATH"

echo "==> Built Ubuntu package: ${DEB_PATH}"
echo "Install with: sudo apt install -y \"${DEB_PATH}\""
