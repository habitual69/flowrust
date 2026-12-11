#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT_DIR"

VERSION="$(awk -F'"' '/^version =/{print $2; exit}' Cargo.toml)"
DPKG_ARCH="$(dpkg --print-architecture)"
PKG_NAME="wispr-flow"
OUT_DIR="${ROOT_DIR}/dist"
STAGE_DIR="${ROOT_DIR}/target/deb-stage/${PKG_NAME}_${VERSION}_${DPKG_ARCH}"

FEATURES=()
if [[ "${WISPR_UNIX_HOTKEY:-0}" == "1" ]]; then
    FEATURES+=(--features unix-global-hotkey)
fi

echo "==> Building wispr v${VERSION} (${DPKG_ARCH}) in release mode..."
cargo build --release "${FEATURES[@]}"

rm -rf "$STAGE_DIR"
mkdir -p \
    "${STAGE_DIR}/DEBIAN" \
    "${STAGE_DIR}/usr/bin" \
    "${STAGE_DIR}/usr/share/applications" \
    "${STAGE_DIR}/etc/xdg/autostart" \
    "${STAGE_DIR}/usr/share/icons/hicolor/scalable/apps"

install -m 0755 "${ROOT_DIR}/target/release/wispr" "${STAGE_DIR}/usr/bin/wispr"
install -m 0644 "${ROOT_DIR}/packaging/ubuntu/wispr-flow.desktop" "${STAGE_DIR}/usr/share/applications/wispr-flow.desktop"
install -m 0644 "${ROOT_DIR}/packaging/ubuntu/wispr-flow-autostart.desktop" "${STAGE_DIR}/etc/xdg/autostart/wispr-flow.desktop"
install -m 0644 "${ROOT_DIR}/assets/wispr-flow.svg" "${STAGE_DIR}/usr/share/icons/hicolor/scalable/apps/wispr-flow.svg"

cat > "${STAGE_DIR}/DEBIAN/conffiles" <<'EOF'
/etc/xdg/autostart/wispr-flow.desktop
EOF

cat > "${STAGE_DIR}/DEBIAN/control" <<EOF
Package: ${PKG_NAME}
Version: ${VERSION}
Section: utils
Priority: optional
Architecture: ${DPKG_ARCH}
Maintainer: Wispr Flow CLI Contributors
Depends: libc6, libasound2t64 | libasound2, libgl1, libegl1, libx11-6, libxkbcommon0, ca-certificates
Recommends: xclip | wl-clipboard, xdotool | wtype
Homepage: https://github.com/wisprflow
Description: Floating voice dictation overlay, meeting notetaker & MCP server
 Lightweight Rust floating voice pill overlay with live streaming dictation,
 WASAPI/PipeWire meeting transcription, and headless stdio MCP integration.
 Installs /etc/xdg/autostart/wispr-flow.desktop for automatic login launch.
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
