#!/bin/bash
# SPDX-License-Identifier: GPL-2.0-or-later
# Copyright (c) 2026 Gerald Hasani

# Install the GUI and desktop assets for local testing.
# Use the Debian package for system-wide hardware integration.
set -euo pipefail
APP_DIR="$(cd "$(dirname "$0")/.." && pwd)"
BIN="${1:-$APP_DIR/target/release/lcc}"
PREFIX="${XDG_DATA_HOME:-$HOME/.local/share}"
BIN_DIR="${HOME}/.local/bin"
if [ ! -x "$BIN" ]; then
  echo "error: release binary not found at $BIN (run: cargo build --release)" >&2
  exit 1
fi
mkdir -p "$BIN_DIR" "$PREFIX/applications" "$PREFIX/icons/hicolor/scalable/status"
for size in 16 24 32 48 64 128 256; do
  mkdir -p "$PREFIX/icons/hicolor/${size}x${size}/apps"
done
install -m 0755 "$BIN" "$BIN_DIR/lcc"
install -m 0644 "$APP_DIR/packaging/linux-control-center-xmg.desktop" "$PREFIX/applications/linux-control-center-xmg.desktop"
python3 - "$APP_DIR" "$PREFIX" <<'PY'
from pathlib import Path
from PIL import Image
import sys
app = Path(sys.argv[1]); prefix = Path(sys.argv[2])
src = Image.open(app / "assets/linux-control-center-256.png").convert("RGBA")
for size in (16, 24, 32, 48, 64, 128, 256):
    out = prefix / f"icons/hicolor/{size}x{size}/apps/linux-control-center-xmg.png"
    if size == 256:
        out.write_bytes((app / "assets/linux-control-center-256.png").read_bytes())
    else:
        src.resize((size, size), Image.LANCZOS).save(out)
PY
install -m 0644 "$APP_DIR/assets/linux-control-center.svg" "$PREFIX/icons/hicolor/scalable/apps/linux-control-center-xmg.svg"
install -m 0644 "$APP_DIR/assets/linux-control-center-xmg-symbolic.svg" "$PREFIX/icons/hicolor/scalable/status/linux-control-center-xmg-symbolic.svg"
command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$PREFIX/applications" >/dev/null 2>&1 || true
command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -q -t "$PREFIX/icons/hicolor" >/dev/null 2>&1 || true
echo "Installed LCC for user $USER:"
echo "  $BIN_DIR/lcc"
echo "  $PREFIX/applications/linux-control-center-xmg.desktop"
echo "  $PREFIX/icons/hicolor/*/apps/linux-control-center-xmg.*"
echo "  $PREFIX/icons/hicolor/scalable/status/linux-control-center-xmg-symbolic.svg"
echo "Ensure $BIN_DIR is on PATH for desktop launchers, then log out/in if the icon cache does not refresh."
