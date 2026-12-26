#!/bin/bash
# SPDX-License-Identifier: GPL-2.0-or-later
# Copyright (c) 2026 Gerald Hasani

set -euo pipefail
PREFIX="${XDG_DATA_HOME:-$HOME/.local/share}"
rm -f "${HOME}/.local/bin/lcc" \
      "$PREFIX/applications/linux-control-center-xmg.desktop" \
      "$PREFIX/icons/hicolor/scalable/status/linux-control-center-xmg-symbolic.svg"
for size in 16 24 32 48 64 128 256; do
  rm -f "$PREFIX/icons/hicolor/${size}x${size}/apps/linux-control-center-xmg.png"
done
rm -f "$PREFIX/icons/hicolor/scalable/apps/linux-control-center-xmg.svg"
echo "Removed per-user LCC files. User configuration in ${XDG_CONFIG_HOME:-$HOME/.config}/lcc and exports were preserved."
