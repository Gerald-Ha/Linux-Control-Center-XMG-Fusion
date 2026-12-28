#!/usr/bin/python3
# SPDX-License-Identifier: GPL-2.0-or-later
# Copyright (c) 2026 Gerald Hasani

"""Seed the root-only /run RGB bundle from the installed Debian package copy.

The qualified RGB backend verifies that it runs from
/run/xmg-rgb-native/protected. /run is tmpfs and is wiped on reboot, so this
root-owned script is invoked by lcc-rgb-bundle.service at boot, by postinst,
and lazily by lcc-helper.py before the first RGB operation. It only copies the
reviewed, manifest-verified sources shipped in the package; no hardware I/O.
"""
from __future__ import annotations

import hashlib
import json
import os
import shutil
import stat
import subprocess
import sys
import time
from pathlib import Path

SOURCE_ROOT = Path("/usr/lib/linux-control-center-xmg/rgb-native-source")
BUNDLE_ROOT = Path("/run/xmg-rgb-native/protected")
BUNDLE_PARENT = BUNDLE_ROOT.parent
RGB_SNAPSHOT_PATH = Path("/var/lib/lcc/rgb-applied.json")
RGB_HELPER_PATH = Path("/usr/lib/linux-control-center-xmg/lcc-helper.py")
RGB_SNAPSHOT_SCHEMA = "lcc-rgb-applied-v1"
RGB_SNAPSHOT_MAX_BYTES = 131072
BOOT_RGB_SETTLE_S = 5.0
BOOT_RGB_RETRY_SETTLE_S = 2.0
EXPECTED_FILES = {
    "rgb_native_privileged_backend.py",
    "xmg_core/__init__.py",
    "xmg_core/models.py",
    "xmg_core/ite_protocol.py",
    "xmg_core/hid_sysfs.py",
    "xmg_core/ite_transport.py",
    "xmg_core/control_center/__init__.py",
    "xmg_core/control_center/rgb_reference.py",
    "xmg_core/control_center/rgb_native_protocol.py",
    "xmg_core/control_center/rgb_native_transport.py",
    "xmg_core/control_center/rgb_native_profiles.py",
    "xmg_core/control_center/rgb_native_backend.py",
    "xmg_core/control_center/rgb_native_service.py",
}


class BundleError(RuntimeError):
    pass


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def _require_root() -> None:
    if os.geteuid() != 0:
        raise BundleError("must run as root")


def _safe_root_dir(path: Path, mode: int) -> None:
    st = os.lstat(path)
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISDIR(st.st_mode):
        raise BundleError(f"unsafe directory: {path}")
    if st.st_uid != 0 or stat.S_IMODE(st.st_mode) != mode:
        raise BundleError(f"unsafe directory ownership/mode: {path}")


def _load_source_manifest() -> dict[str, str]:
    for p in (SOURCE_ROOT, SOURCE_ROOT.parent):
        st = os.lstat(p)
        if stat.S_ISLNK(st.st_mode) or not stat.S_ISDIR(st.st_mode) or st.st_uid != 0:
            raise BundleError(f"unsafe RGB source directory: {p}")
        # The private bundle source directory itself must not be group/other
        # writable. Its root-owned /usr/lib parent may use a standard 0775
        # directory mode (root group), but must never be world-writable.
        if p == SOURCE_ROOT:
            if st.st_mode & 0o022:
                raise BundleError(f"RGB source directory writable by group/other: {p}")
        elif st.st_mode & 0o002:
            raise BundleError(f"RGB source parent directory world-writable: {p}")
    mp = SOURCE_ROOT / "manifest.json"
    st = os.lstat(mp)
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode) or st.st_uid != 0:
        raise BundleError("unsafe RGB source manifest")
    if st.st_mode & 0o022:
        raise BundleError("RGB source manifest writable by group/other")
    try:
        manifest = json.loads(mp.read_text(encoding="utf-8"))
    except Exception as exc:
        raise BundleError(f"RGB source manifest unreadable: {type(exc).__name__}") from exc
    files = manifest.get("files")
    if manifest.get("version") != 1 or not isinstance(files, dict) or set(files) != EXPECTED_FILES:
        raise BundleError("RGB source manifest file set mismatch")
    for rel, expected in files.items():
        fp = SOURCE_ROOT / rel
        if not isinstance(expected, str) or len(expected) != 64:
            raise BundleError("invalid RGB source hash")
        st = os.lstat(fp)
        if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode) or st.st_uid != 0:
            raise BundleError(f"unsafe RGB source file: {rel}")
        if st.st_mode & 0o022:
            raise BundleError(f"RGB source file writable by group/other: {rel}")
        if sha256_file(fp) != expected:
            raise BundleError(f"RGB source hash mismatch: {rel}")
    return files


def _bundle_is_valid(files: dict[str, str]) -> bool:
    try:
        _safe_root_dir(BUNDLE_PARENT, 0o700)
        _safe_root_dir(BUNDLE_ROOT, 0o700)
        mp = BUNDLE_ROOT / "manifest.json"
        st = os.lstat(mp)
        if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode) or st.st_uid != 0 or stat.S_IMODE(st.st_mode) != 0o600:
            return False
        manifest = json.loads(mp.read_text(encoding="utf-8"))
        if manifest.get("files") != files:
            return False
        seen = set()
        for root, dirs, names in os.walk(BUNDLE_ROOT):
            for d in dirs:
                if d == "__pycache__":
                    return False
                dp = Path(root) / d
                dst = os.lstat(dp)
                if stat.S_ISLNK(dst.st_mode) or not stat.S_ISDIR(dst.st_mode) or dst.st_uid != 0 or stat.S_IMODE(dst.st_mode) != 0o700:
                    return False
            for name in names:
                fp = Path(root) / name
                rel = str(fp.relative_to(BUNDLE_ROOT))
                if rel == "manifest.json":
                    continue
                if rel not in files:
                    return False
                fst = os.lstat(fp)
                if stat.S_ISLNK(fst.st_mode) or not stat.S_ISREG(fst.st_mode) or fst.st_uid != 0 or stat.S_IMODE(fst.st_mode) != 0o600:
                    return False
                if sha256_file(fp) != files[rel]:
                    return False
                seen.add(rel)
        return seen == EXPECTED_FILES
    except Exception:
        return False


def _write_file(dst: Path, data: bytes) -> None:
    fd = os.open(str(dst), os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    try:
        view = memoryview(data)
        while view:
            n = os.write(fd, view)
            if n <= 0:
                raise BundleError("short write")
            view = view[n:]
        os.fchown(fd, 0, 0)
        os.fchmod(fd, 0o600)
        os.fsync(fd)
    finally:
        os.close(fd)


def seed() -> None:
    _require_root()
    files = _load_source_manifest()
    if _bundle_is_valid(files):
        return
    if BUNDLE_PARENT.exists() or BUNDLE_PARENT.is_symlink():
        st = os.lstat(BUNDLE_PARENT)
        if stat.S_ISLNK(st.st_mode) or not stat.S_ISDIR(st.st_mode) or st.st_uid != 0:
            raise BundleError("existing /run/xmg-rgb-native is unsafe")
        if BUNDLE_ROOT.exists() or BUNDLE_ROOT.is_symlink():
            bst = os.lstat(BUNDLE_ROOT)
            if stat.S_ISLNK(bst.st_mode) or not stat.S_ISDIR(bst.st_mode) or bst.st_uid != 0:
                raise BundleError("existing RGB bundle directory is unsafe")
            shutil.rmtree(BUNDLE_ROOT)
    else:
        BUNDLE_PARENT.mkdir(mode=0o700)
    os.chown(BUNDLE_PARENT, 0, 0)
    os.chmod(BUNDLE_PARENT, 0o700)
    temp = BUNDLE_PARENT / f".protected.new.{os.getpid()}"
    if temp.exists():
        shutil.rmtree(temp)
    temp.mkdir(mode=0o700)
    os.chown(temp, 0, 0)
    os.chmod(temp, 0o700)
    try:
        for rel in sorted(EXPECTED_FILES):
            target = temp / rel
            target.parent.mkdir(parents=True, exist_ok=True)
            for p in (target.parent, target.parent.parent):
                if p != temp and p.is_relative_to(temp):
                    os.chown(p, 0, 0)
                    os.chmod(p, 0o700)
            _write_file(target, (SOURCE_ROOT / rel).read_bytes())
        manifest = {
            "version": 1,
            "bundle_root": str(BUNDLE_ROOT),
            "files": {k: files[k] for k in sorted(files)},
        }
        _write_file(temp / "manifest.json", (json.dumps(manifest, indent=2, sort_keys=True) + "\n").encode())
        if BUNDLE_ROOT.exists():
            shutil.rmtree(BUNDLE_ROOT)
        os.rename(temp, BUNDLE_ROOT)
        os.chmod(BUNDLE_ROOT, 0o700)
        os.chown(BUNDLE_ROOT, 0, 0)
    finally:
        if temp.exists():
            shutil.rmtree(temp, ignore_errors=True)
    if not _bundle_is_valid(files):
        raise BundleError("seeded RGB bundle failed verification")


def _load_rgb_snapshot(path: Path = RGB_SNAPSHOT_PATH) -> dict | None:
    """Strictly validate the root-owned last-applied RGB snapshot."""
    try:
        st = os.lstat(path)
    except FileNotFoundError:
        return None
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
        raise BundleError("unsafe RGB snapshot file type")
    if st.st_uid != 0 or stat.S_IMODE(st.st_mode) != 0o600:
        raise BundleError("unsafe RGB snapshot ownership/mode")
    if st.st_size <= 0 or st.st_size > RGB_SNAPSHOT_MAX_BYTES:
        raise BundleError("RGB snapshot size invalid")
    try:
        raw = path.read_text(encoding="utf-8")
        doc = json.loads(raw)
    except Exception as exc:
        raise BundleError(f"RGB snapshot unreadable: {type(exc).__name__}") from exc
    if not isinstance(doc, dict) or doc.get("schema") != RGB_SNAPSHOT_SCHEMA:
        raise BundleError("RGB snapshot schema invalid")
    params = doc.get("params")
    if not isinstance(params, dict):
        raise BundleError("RGB snapshot params invalid")
    effect = params.get("effect")
    if not isinstance(effect, str) or not effect.strip():
        raise BundleError("RGB snapshot effect missing")
    return params


def _hidraw_device_present() -> bool:
    base = Path("/sys/class/hidraw")
    try:
        for dev in base.glob("hidraw*"):
            uevent = dev / "device" / "uevent"
            try:
                text = uevent.read_text(encoding="utf-8", errors="replace")
            except OSError:
                continue
            if "HID_ID=0003:0000048D:0000600B" in text:
                return True
    except OSError:
        pass
    return False


def restore_applied_rgb(
    snapshot_path: Path = RGB_SNAPSHOT_PATH,
    helper_path: Path = RGB_HELPER_PATH,
    *,
    verify_boot_brightness: bool = False,
) -> bool:
    """Reapply the last explicitly applied RGB state once at boot.

    Returns True when nothing needed restoring or restore succeeded. Failures
    are logged and never break boot or the bundle seed. Audio capture is never
    started here: Music restores only the base effect frames.
    """
    try:
        params = _load_rgb_snapshot(snapshot_path)
    except Exception as exc:
        sys.stderr.write(f"lcc-rgb-bundle-setup: refusing RGB snapshot: {type(exc).__name__}: {exc}\n")
        return False
    if params is None:
        return True
    if str(params.get("effect", "")).strip().lower() == "music":
        # Music is host-streamed; restoring only its dark base frames at
        # boot/resume leaves the keyboard black. Keep the previous state.
        sys.stderr.write("lcc-rgb-bundle-setup: skipping Music snapshot (no audio row stream at boot/resume)\n")
        return True
    if not helper_path.is_file() or helper_path.is_symlink():
        sys.stderr.write("lcc-rgb-bundle-setup: RGB helper missing; snapshot preserved\n")
        return False
    restore_params = dict(params)
    # Preserve the root snapshot unchanged and request the existing qualified
    # controller startup/reinit sequence. After suspend/hibernate USB reset the
    # ITE controller loses its volatile initialization; applying without it can
    # be acknowledged without lighting the keyboard.
    restore_params["preserve_applied_snapshot"] = True
    restore_params["restore_reinitialize"] = True
    payload = {"command": "rgb-apply", "params": restore_params}
    last_detail = "unknown"
    for attempt in range(12):
        if not _hidraw_device_present():
            last_detail = "RGB HID device not present yet"
            if attempt < 11:
                time.sleep(0.5)
            continue
        rc, resp, stderr = _run_rgb_helper_once(helper_path, payload)
        if rc == 0 and resp.get("ok") is True:
            if verify_boot_brightness and params.get("power") is not False:
                return _verify_boot_brightness(snapshot_path, params, helper_path, payload)
            sys.stderr.write("lcc-rgb-bundle-setup: restored saved RGB state\n")
            return True
        code = resp.get("code") or "no response"
        detail = resp.get("detail") or stderr
        last_detail = f"rc={rc} {code}"
        if isinstance(detail, str) and detail:
            last_detail += f": {detail[:180]}"
        if attempt < 11:
            time.sleep(0.5)
    sys.stderr.write(f"lcc-rgb-bundle-setup: RGB restore failed (snapshot preserved): {last_detail}\n")
    return False


def _read_rgb_brightness() -> int:
    backend = BUNDLE_ROOT / "rgb_native_privileged_backend.py"
    proc = subprocess.run(
        ["/usr/bin/python3", "-I", str(backend), "--authorized-hardware-session",
         "--observe-brightness"],
        stdin=subprocess.DEVNULL, text=True, capture_output=True, timeout=5.0,
        env={"PATH": "/usr/bin:/bin", "PYTHONDONTWRITEBYTECODE": "1"},
    )
    reply = json.loads(proc.stdout)
    if (proc.returncode != 0 or reply.get("ok") is not True or
            type(reply.get("brightness")) is not int):
        raise BundleError(str(reply.get("code") or "invalid brightness response"))
    return reply["brightness"]


def _verify_boot_brightness(snapshot_path: Path, params: dict,
                            helper_path: Path, payload: dict) -> bool:
    prefix = "lcc-rgb-bundle-setup:"
    try:
        expected = params["brightness_code"]
        for attempt, delay in enumerate((BOOT_RGB_SETTLE_S, BOOT_RGB_RETRY_SETTLE_S)):
            time.sleep(delay)
            if _load_rgb_snapshot(snapshot_path) != params:
                sys.stderr.write(f"{prefix} boot brightness check skipped (saved profile changed)\n")
                return True
            observed = _read_rgb_brightness()
            if observed == expected:
                sys.stderr.write(f"{prefix} saved RGB brightness verified: {observed}\n")
                return True
            if attempt == 0:
                sys.stderr.write(f"{prefix} boot brightness {observed}, expected {expected}; retrying once\n")
                if _load_rgb_snapshot(snapshot_path) != params:
                    sys.stderr.write(f"{prefix} boot RGB retry skipped (saved profile changed)\n")
                    return True
                rc, reply, _ = _run_rgb_helper_once(helper_path, payload)
                if rc != 0 or reply.get("ok") is not True:
                    raise BundleError(str(reply.get("code") or "RGB reapply failed"))
        sys.stderr.write(f"{prefix} RGB brightness still {observed} after retry; expected {expected}\n")
    except Exception as exc:
        sys.stderr.write(f"{prefix} boot RGB brightness unverified: {type(exc).__name__}: {exc}\n")
    return False


def _run_rgb_helper_once(helper_path: Path, payload: dict) -> tuple[int, dict, str]:
    """Invoke the existing privileged helper one-shot as root. No snapshot write."""
    if not helper_path.is_file() or helper_path.is_symlink():
        return -1, {"ok": False, "code": "helper_missing"}, "helper missing"
    try:
        proc = subprocess.run(
            ["/usr/bin/python3", "-I", str(helper_path)],
            input=json.dumps(payload, separators=(",", ":")) + "\n",
            text=True, capture_output=True, timeout=30.0,
            env={"PATH": "/usr/bin:/bin", "PYTHONDONTWRITEBYTECODE": "1"},
        )
    except Exception as exc:
        return -1, {"ok": False, "code": "helper_exception"}, type(exc).__name__
    resp = {}
    for line in reversed((proc.stdout or "").splitlines()):
        if line.strip().startswith("{"):
            try:
                obj = json.loads(line.strip())
                if isinstance(obj, dict):
                    resp = obj
            except Exception:
                pass
            break
    return proc.returncode, resp, (proc.stderr or "")[:240]


def rgb_inactivity_action(
    action: str,
    snapshot_path: Path = RGB_SNAPSHOT_PATH,
    helper_path: Path = RGB_HELPER_PATH,
) -> dict:
    """Apply the transient inactivity off or restore from the root snapshot.

    Uses the same strict snapshot validation and privileged RGB helper path as
    boot/suspend restore. `preserve_applied_snapshot=true` guarantees neither
    action rewrites the root boot/resume snapshot. No audio capture is started.
    """
    if action not in ("off", "restore"):
        return {"ok": False, "action": action, "error": "invalid_action"}
    try:
        params = _load_rgb_snapshot(snapshot_path)
    except Exception as exc:
        return {"ok": False, "action": action, "error": "snapshot_refused",
                "detail": type(exc).__name__}
    if params is None:
        return {"ok": False, "action": action, "error": "snapshot_missing"}
    if action == "off":
        out_params = dict(params)
        out_params["power"] = False
        out_params["preserve_applied_snapshot"] = True
    else:
        if str(params.get("effect", "")).strip().lower() == "music":
            # Music is host-streamed; never restore dark base frames on wake.
            return {"ok": True, "action": action, "skipped": "music_snapshot"}
        out_params = dict(params)
        out_params["preserve_applied_snapshot"] = True
    rc, resp, detail = _run_rgb_helper_once(
        helper_path, {"command": "rgb-apply", "params": out_params})
    if rc == 0 and resp.get("ok") is True:
        return {"ok": True, "action": action}
    return {"ok": False, "action": action,
            "error": str(resp.get("code") or "helper_failed"),
            "detail": str(resp.get("detail") or detail)[:240],
            "helper_rc": rc}


def _snapshot_expects_lighting(params: dict | None) -> bool:
    """True only for a saved non-Music state that should keep lighting on."""
    return bool(params) and params.get("power") is True and \
        params.get("brightness_code") in (8, 22, 36, 50) and \
        str(params.get("effect", "")).strip().lower() != "music"


def auto_restore_saved_rgb(
    snapshot_path: Path = RGB_SNAPSHOT_PATH,
    helper_path: Path = RGB_HELPER_PATH,
) -> dict:
    """Recover the saved lighting after the controller's own idle-off.

    First sends the verified standalone brightness frame and verifies the
    0x88 readback. Only if that does not restore the brightness is the full
    qualified reinitialize/apply sequence (always preserving the root boot
    snapshot) used as fallback. Never writes the snapshot.
    """
    try:
        params = _load_rgb_snapshot(snapshot_path)
    except Exception as exc:
        return {"ok": False, "action": "auto_restore", "error": "snapshot_refused",
                "detail": type(exc).__name__}
    if not _snapshot_expects_lighting(params):
        return {"ok": True, "action": "auto_restore", "skipped": True}
    if not helper_path.is_file() or helper_path.is_symlink():
        return {"ok": False, "action": "auto_restore", "error": "helper_missing"}
    code = params["brightness_code"]
    rc, resp, detail = _run_rgb_helper_once(
        helper_path, {"command": "rgb-brightness", "params": {"brightness_code": code}})
    if rc == 0 and resp.get("ok") is True:
        try:
            observed = _read_rgb_brightness()
        except Exception:
            # Another operation likely owns the HID session right now; do not
            # race it with a fallback profile write.
            return {"ok": True, "action": "auto_restore", "brightness": code,
                    "method": "brightness", "verified": False}
        if observed == code:
            return {"ok": True, "action": "auto_restore", "brightness": code,
                    "method": "brightness", "verified": True}
    if _load_rgb_snapshot(snapshot_path) != params:
        return {"ok": True, "action": "auto_restore", "skipped": True}
    restore_params = dict(params)
    restore_params["preserve_applied_snapshot"] = True
    restore_params["restore_reinitialize"] = True
    rc2, resp2, detail2 = _run_rgb_helper_once(
        helper_path, {"command": "rgb-apply", "params": restore_params})
    if rc2 == 0 and resp2.get("ok") is True:
        return {"ok": True, "action": "auto_restore", "brightness": code,
                "method": "reinitialize"}
    return {"ok": False, "action": "auto_restore",
            "error": str(resp2.get("code") or resp.get("code") or "helper_failed"),
            "detail": str(resp2.get("detail") or detail2 or resp.get("detail") or detail)[:240]}


def main() -> int:
    args = sys.argv[1:]
    if args == ["--rgb-keepalive"]:
        # The protected backend checks the boot-seeded bundle before opening
        # HID. This path only observes; it never applies a profile.
        try:
            params = _load_rgb_snapshot()
            if not _snapshot_expects_lighting(params):
                result = {"ok": True, "skipped": True}
            else:
                result = {"ok": True, "brightness": _read_rgb_brightness()}
        except Exception as exc:
            result = {"ok": False, "error": str(exc)[:160]}
        print(json.dumps(result, separators=(",", ":")))
        return 0 if result["ok"] else 1
    if args == ["--rgb-auto-restore"]:
        try:
            result = auto_restore_saved_rgb()
        except Exception as exc:
            result = {"ok": False, "action": "auto_restore", "error": "exception",
                      "detail": type(exc).__name__}
        print(json.dumps(result, separators=(",", ":"), sort_keys=True))
        return 0 if result.get("ok") is True else 1
    try:
        seed()
    except Exception as exc:
        if "--rgb-inactivity-off" in args or "--rgb-inactivity-restore" in args:
            print(json.dumps({"ok": False, "error": "seed_failed",
                              "detail": type(exc).__name__}, separators=(",", ":")))
        else:
            sys.stderr.write(f"lcc-rgb-bundle-setup: {type(exc).__name__}: {exc}\n")
        return 1
    if "--rgb-inactivity-off" in args or "--rgb-inactivity-restore" in args:
        action = "off" if "--rgb-inactivity-off" in args else "restore"
        try:
            result = rgb_inactivity_action(action)
        except Exception as exc:
            result = {"ok": False, "action": action, "error": "exception",
                      "detail": type(exc).__name__}
        print(json.dumps(result, separators=(",", ":"), sort_keys=True))
        return 0 if result.get("ok") is True else 1
    if "--restore-saved" in args:
        try:
            restore_applied_rgb(verify_boot_brightness="--verify-boot-brightness" in args)
        except Exception as exc:
            # Never turn a lighting restore failure into a failed boot service.
            sys.stderr.write(f"lcc-rgb-bundle-setup: RGB restore exception: {type(exc).__name__}: {exc}\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
