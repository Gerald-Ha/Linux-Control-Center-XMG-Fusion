#!/bin/bash
# SPDX-License-Identifier: GPL-2.0-or-later
# Copyright (c) 2026 Gerald Hasani

# Build the regular Debian package linux-control-center-xmg.
# Usage: ./packaging/build-deb.sh
# Environment: SKIP_CARGO_BUILD=1 reuses an existing target/release/lcc.
set -euo pipefail

APP_DIR="$(cd "$(dirname "$0")/.." && pwd)"
RUNTIME_DIR="$APP_DIR/runtime"
[ -d "$RUNTIME_DIR" ] || { echo "error: runtime source directory missing: $RUNTIME_DIR" >&2; exit 1; }
OUT_DIR="$APP_DIR/packaging/out"
PACKAGE="linux-control-center-xmg"
APP_VERSION="$(python3 - "$APP_DIR/Cargo.toml" <<'PY'
import re, sys
from pathlib import Path
t = Path(sys.argv[1]).read_text(encoding="utf-8")
m = re.search(r'^version\s*=\s*"([^"]+)"', t, re.M)
if not m:
    raise SystemExit("Cargo.toml version not found")
print(m.group(1))
PY
)"
CHANGELOG_VERSION="$(awk 'NR==1 { gsub(/[()]/, ""); print $2 }' "$APP_DIR/debian/changelog")"
[ -n "$CHANGELOG_VERSION" ] || { echo "error: cannot determine version from debian/changelog" >&2; exit 1; }
[ "$CHANGELOG_VERSION" = "$APP_VERSION" ] || {
  echo "error: debian/changelog top version '$CHANGELOG_VERSION' must equal Cargo application version '$APP_VERSION'" >&2
  exit 1
}
DEB_VERSION="${DEB_VERSION:-$APP_VERSION}"
[ "$DEB_VERSION" = "$APP_VERSION" ] || {
  echo "error: package version '$DEB_VERSION' must equal application version '$APP_VERSION' (no Debian revision)" >&2
  exit 1
}
case "$DEB_VERSION" in
  *-*)
    echo "error: version '$DEB_VERSION' contains '-'; LCC uses plain application versions without Debian revision suffixes" >&2
    exit 1
    ;;
esac
ARCH="$(dpkg --print-architecture)"
DKMS_VERSION="$APP_VERSION"
STAGE="$(mktemp -d "${TMPDIR:-/tmp}/lcc-deb-stage.XXXXXX")"
trap 'rm -rf "$STAGE"' EXIT

if [ "${SKIP_CARGO_BUILD:-0}" != "1" ]; then
  echo "==> Building release binary (offline, locked)"
  (cd "$APP_DIR" && cargo build --release --offline --locked)
fi
BIN="$APP_DIR/target/release/lcc"
[ -x "$BIN" ] || { echo "error: release binary missing: $BIN" >&2; exit 1; }

echo "==> Staging package tree"
mkdir -p "$STAGE/DEBIAN" "$STAGE/usr/bin" \
  "$STAGE/usr/lib/linux-control-center-xmg/v3_python/xmg_core/control_center" \
  "$STAGE/usr/lib/linux-control-center-xmg/rgb-native-source" \
  "$STAGE/usr/lib/systemd/system" "$STAGE/usr/lib/modules-load.d" \
  "$STAGE/usr/lib/udev/rules.d" "$STAGE/usr/share/polkit-1/rules.d" \
  "$STAGE/usr/share/applications" "$STAGE/usr/share/doc/$PACKAGE" \
  "$STAGE/usr/src/$PACKAGE-$DKMS_VERSION/kernel/xmg_fan_lifecycle/kernel_module/kstubs" \
  "$STAGE/usr/src/$PACKAGE-$DKMS_VERSION/kernel/xmg_recovery_candidate" \
  "$STAGE/usr/src/$PACKAGE-$DKMS_VERSION/kernel/xmg_battery_lifecycle" \
  "$STAGE/usr/src/$PACKAGE-$DKMS_VERSION/tools/p2a_ownership"

install -m 0755 "$BIN" "$STAGE/usr/bin/lcc"

# ---- Private runtime modules and helper ----
LIB="$STAGE/usr/lib/linux-control-center-xmg"
install -m 0755 "$APP_DIR/helper/lcc-helper.py" "$LIB/lcc-helper.py"
for f in __init__.py battery_op_lock.py; do
  install -m 0644 "$RUNTIME_DIR/xmg_core/$f" "$LIB/v3_python/xmg_core/$f"
done
for f in __init__.py turbo.py settings.py privileged_helper.py; do
  install -m 0644 "$RUNTIME_DIR/xmg_core/control_center/$f" "$LIB/v3_python/xmg_core/control_center/$f"
done

SERVICE_DIR="$RUNTIME_DIR/tools/fan_lifecycle"
for f in xmg_fan_service.py xmg_hibernate_setup.py hibernate_compat.py; do
  install -m 0755 "$SERVICE_DIR/$f" "$LIB/$f"
done
for f in xmg_fanctl.py xmg_batteryctl.py; do
  install -m 0755 "$SERVICE_DIR/$f" "$LIB/$f"
done
for f in battery_product.py profile_store.py power_profiles.py known_profiles_20261221.json; do
  install -m 0644 "$SERVICE_DIR/$f" "$LIB/$f"
done
# Keep resource copy in sync for the embedded fallback (verified by tests).
cmp -s "$SERVICE_DIR/known_profiles_20261221.json" "$APP_DIR/resources/known_profiles_20261221.json" || {
  echo "error: known profiles registry differs between embedded resources and runtime sources" >&2
  exit 1
}

python3 - "$APP_DIR" "$RUNTIME_DIR" "$LIB" "$DKMS_VERSION" <<'PY'
import hashlib, json, os, shutil, stat, sys
from pathlib import Path
app, repo, lib, dkms_ver = Path(sys.argv[1]), Path(sys.argv[2]), Path(sys.argv[3]), sys.argv[4]

def sha(p: Path) -> str:
    return hashlib.sha256(p.read_bytes()).hexdigest()

def subst(src: Path, dst: Path, mode: int) -> None:
    text = src.read_text(encoding="utf-8")
    text = text.replace("@VERSION@", dkms_ver).replace("@DKMS_VERSION@", dkms_ver)
    dst.parent.mkdir(parents=True, exist_ok=True)
    dst.write_text(text, encoding="utf-8")
    os.chmod(dst, mode)

pkg = "linux-control-center-xmg"
maintainer = app / "packaging/maintainer"
subst(maintainer / "lcc-maintain.py", lib / "lcc-maintain.py", 0o755)
subst(maintainer / "lcc-postinstall-verify.py", lib / "lcc-postinstall-verify.py", 0o755)
shutil.copyfile(maintainer / "lcc-rgb-bundle-setup.py", lib / "lcc-rgb-bundle-setup.py")
os.chmod(lib / "lcc-rgb-bundle-setup.py", 0o755)

# RGB source bundle and manifest.
required = {
    "rgb_native_privileged_backend.py": "tools/rgb_native/rgb_native_privileged_backend.py",
    "xmg_core/__init__.py": "xmg_core/__init__.py",
    "xmg_core/models.py": "xmg_core/models.py",
    "xmg_core/ite_protocol.py": "xmg_core/ite_protocol.py",
    "xmg_core/hid_sysfs.py": "xmg_core/hid_sysfs.py",
    "xmg_core/ite_transport.py": "xmg_core/ite_transport.py",
    "xmg_core/control_center/__init__.py": "xmg_core/control_center/__init__.py",
    "xmg_core/control_center/rgb_reference.py": "xmg_core/control_center/rgb_reference.py",
    "xmg_core/control_center/rgb_native_protocol.py": "xmg_core/control_center/rgb_native_protocol.py",
    "xmg_core/control_center/rgb_native_transport.py": "xmg_core/control_center/rgb_native_transport.py",
    "xmg_core/control_center/rgb_native_profiles.py": "xmg_core/control_center/rgb_native_profiles.py",
    "xmg_core/control_center/rgb_native_backend.py": "xmg_core/control_center/rgb_native_backend.py",
    "xmg_core/control_center/rgb_native_service.py": "xmg_core/control_center/rgb_native_service.py",
}
src_root = lib / "rgb-native-source"
files = {}
for rel, src_rel in sorted(required.items()):
    src = repo / src_rel
    data = src.read_bytes()
    dst = src_root / rel
    dst.parent.mkdir(parents=True, exist_ok=True)
    dst.write_bytes(data)
    files[rel] = sha(src)
src_root.mkdir(parents=True, exist_ok=True)
manifest = {"version": 1, "bundle_root": "/run/xmg-rgb-native/protected", "files": files}
(src_root / "manifest.json").write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8")
# Root-only permissions for the source copy (dpkg-preserved).
for root, dirs, names in os.walk(src_root):
    os.chmod(root, 0o700)
    for n in names:
        os.chmod(Path(root) / n, 0o600)

PY

# DKMS source tree preserving the reviewed relative include layout.
DST="$STAGE/usr/src/$PACKAGE-$DKMS_VERSION"
sed "s/@DKMS_VERSION@/$DKMS_VERSION/g" "$APP_DIR/packaging/dkms/dkms.conf.in" > "$DST/dkms.conf"
chmod 0644 "$DST/dkms.conf"
install -m 0644 "$APP_DIR/packaging/dkms/Makefile" "$DST/Makefile"

PROJ="$RUNTIME_DIR"
for f in Makefile xmg_fan_lifecycle_main.c xmg_product_state.c xmg_product_controller.c; do
  install -m 0644 "$PROJ/kernel/xmg_fan_lifecycle/kernel_module/$f" "$DST/kernel/xmg_fan_lifecycle/kernel_module/$f"
done
for f in stdbool.h stdint.h string.h; do
  install -m 0644 "$PROJ/kernel/xmg_fan_lifecycle/kernel_module/kstubs/$f" "$DST/kernel/xmg_fan_lifecycle/kernel_module/kstubs/$f"
done
for f in xmg_product_lifecycle_core.c xmg_product_lifecycle_core.h; do
  install -m 0644 "$PROJ/kernel/xmg_fan_lifecycle/$f" "$DST/kernel/xmg_fan_lifecycle/$f"
done
for f in xmg_retained_candidate.c xmg_retained_candidate.h; do
  install -m 0644 "$PROJ/kernel/xmg_recovery_candidate/$f" "$DST/kernel/xmg_recovery_candidate/$f"
done
install -m 0644 "$PROJ/tools/battery_product/xmg_battery_lifecycle.c" "$DST/kernel/xmg_battery_lifecycle/xmg_battery_lifecycle.c"
install -m 0644 "$PROJ/tools/battery_product/Makefile" "$DST/kernel/xmg_battery_lifecycle/Makefile"
for f in p2c_fan_table_state.h p2d_fan_table_state.h xmg_known_fan_profiles.h; do
  install -m 0644 "$PROJ/tools/p2a_ownership/$f" "$DST/tools/p2a_ownership/$f"
done

# ---- systemd, modules-load, udev, polkit ----
for unit in xmg-fan-lifecycle.service xmg-fan-lifecycle-sleep.service lcc-rgb-bundle.service; do
  install -m 0644 "$APP_DIR/packaging/systemd/$unit" "$STAGE/usr/lib/systemd/system/$unit"
done
for conf in xmg-fan-lifecycle.conf xmg-battery-lifecycle.conf; do
  install -m 0644 "$APP_DIR/packaging/modules-load/$conf" "$STAGE/usr/lib/modules-load.d/$conf"
done
install -m 0644 "$APP_DIR/packaging/udev/70-linux-control-center-xmg.rules" "$STAGE/usr/lib/udev/rules.d/70-linux-control-center-xmg.rules"
install -m 0644 "$APP_DIR/packaging/polkit/50-linux-control-center-xmg.rules" "$STAGE/usr/share/polkit-1/rules.d/50-linux-control-center-xmg.rules"

# ---- Desktop, icons, docs ----
install -m 0644 "$APP_DIR/packaging/linux-control-center-xmg.desktop" "$STAGE/usr/share/applications/linux-control-center-xmg.desktop"
python3 - "$APP_DIR" "$STAGE" <<'PY'
import sys
from pathlib import Path
from PIL import Image
app, stage = Path(sys.argv[1]), Path(sys.argv[2])
src_path = app / "assets/linux-control-center-256.png"
src = Image.open(src_path).convert("RGBA")
for size in (16, 24, 32, 48, 64, 128, 256):
    out_dir = stage / f"usr/share/icons/hicolor/{size}x{size}/apps"
    out_dir.mkdir(parents=True, exist_ok=True)
    out = out_dir / "linux-control-center-xmg.png"
    if size == 256:
        out.write_bytes(src_path.read_bytes())
    else:
        src.resize((size, size), Image.LANCZOS).save(out)
    out.chmod(0o644)
for src_rel, dst_rel in (
    ("assets/linux-control-center.svg", "usr/share/icons/hicolor/scalable/apps/linux-control-center-xmg.svg"),
    ("assets/linux-control-center-xmg-symbolic.svg", "usr/share/icons/hicolor/scalable/status/linux-control-center-xmg-symbolic.svg"),
):
    dst = stage / dst_rel
    dst.parent.mkdir(parents=True, exist_ok=True)
    dst.write_bytes((app / src_rel).read_bytes())
    dst.chmod(0o644)
PY
install -m 0644 "$APP_DIR/packaging/README.md" "$STAGE/usr/share/doc/$PACKAGE/README.md"
install -m 0644 "$APP_DIR/LICENSE" "$STAGE/usr/share/doc/$PACKAGE/LICENSE"
install -m 0644 "$APP_DIR/debian/copyright" "$STAGE/usr/share/doc/$PACKAGE/copyright"
gzip -9n -c "$APP_DIR/debian/changelog" > "$STAGE/usr/share/doc/$PACKAGE/changelog.Debian.gz"
chmod 0644 "$STAGE/usr/share/doc/$PACKAGE/changelog.Debian.gz"

# Normalize directory modes (the caller's umask may be 0002).
find "$STAGE" -type d -exec chmod 0755 {} +
find "$STAGE/usr/lib/linux-control-center-xmg/rgb-native-source" -type d -exec chmod 0700 {} +
find "$STAGE/usr/lib/linux-control-center-xmg/rgb-native-source" -type f -exec chmod 0600 {} +

# ---- Debian control metadata ----
python3 - "$APP_DIR/debian/control" "$STAGE/DEBIAN/control" "$STAGE" "$DEB_VERSION" "$ARCH" <<'PY'
import os, sys
from pathlib import Path
src, dst, stage, version, arch = Path(sys.argv[1]), Path(sys.argv[2]), Path(sys.argv[3]), sys.argv[4], sys.argv[5]
paras = [p.strip() for p in src.read_text(encoding="utf-8").strip().split("\n\n") if p.strip()]
binary = [p for p in paras if p.startswith("Package:")][0]
lines = []
for line in binary.splitlines():
    if line.startswith("Architecture:"):
        line = f"Architecture: {arch}"
    lines.append(line)
    if line.startswith("Package:"):
        lines.append(f"Version: {version}")
size_kib = sum(p.stat().st_size for p in stage.rglob("*") if p.is_file() or p.is_symlink())
size_kib = max(1, (size_kib + 1023) // 1024)
lines.insert(1, f"Installed-Size: {size_kib}")
dst.write_text("\n".join(lines) + "\n", encoding="utf-8")
PY
for script in postinst prerm postrm; do
  install -m 0755 "$APP_DIR/debian/$script" "$STAGE/DEBIAN/$script"
done
# md5sums for all staged payload files outside DEBIAN.
(cd "$STAGE" && find usr -type f -print0 | sort -z | xargs -0 md5sum > DEBIAN/md5sums)
chmod 0644 "$STAGE/DEBIAN/md5sums"

# Validate desktop entry before packaging.
if command -v desktop-file-validate >/dev/null 2>&1; then
  desktop-file-validate "$STAGE/usr/share/applications/linux-control-center-xmg.desktop"
fi

echo "==> Building .deb"
mkdir -p "$OUT_DIR"
DEB_PATH="$OUT_DIR/${PACKAGE}_${DEB_VERSION}_${ARCH}.deb"
dpkg-deb --root-owner-group --build "$STAGE" "$DEB_PATH" >/dev/null
sha256sum "$DEB_PATH" | tee "$DEB_PATH.sha256"
echo "$DEB_PATH"
