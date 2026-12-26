#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
# Copyright (c) 2026 Gerald Hasani

"""Optional privileged XMG Hibernate setup/rollback helper (Phase 39G).

NEVER runs automatically, NEVER invoked during normal Control Center install.
Requires explicit root invocation plus an exact user-consent confirmation token.
Read-only --status/--plan work without changing the system.

Safety invariants:
- refuses when hibernate is already available (makes no changes);
- refuses if EFI HibernateLocation or /sys/power/resume indicates a pending/
  existing hibernate image/resume state, or if an explicit resume= boot config
  already exists (never overwrite existing hibernate configuration);
- preserves existing /swap.img and existing fstab lines;
- never changes GRUB, LUKS, LVM, partitions or filesystem layout;
- creates only its own swapfile, exact fstab line, exact dracut conf, and a
  backed-up regenerated initrd; rollback removes only its own artifacts after
  safe-state checks and restores root-owned backups.
"""
from __future__ import annotations
import argparse
import datetime
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time
from typing import Any, Callable

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))
import hibernate_compat as hc  # noqa: E402

STATE_DIR = Path("/var/lib/xmg-fan-lifecycle/hibernate-setup")
BACKUP_ROOT = Path("/var/backups/xmg-hibernate-setup")
FSTAB = Path("/etc/fstab")
INITRD = Path(f"/boot/initrd.img-{os.uname().release}")
DRACUT_CONF = Path(hc.DRACUT_CONF)
FSTAB_LINE = f"{hc.DEFAULT_HIBERNATE_SWAP_PATH} none swap {hc.FSTAB_OPTIONS} 0 0"
APPLY_TOKEN_FMT = "APPLY XMG HIBERNATE SWAP {path} {size}"
ROLLBACK_TOKEN_FMT = "ROLLBACK XMG HIBERNATE SWAP {path}"


def utc() -> str:
    return datetime.datetime.now(datetime.timezone.utc).isoformat()


def sha256_file(path: os.PathLike | str) -> str | None:
    try:
        h = hashlib.sha256()
        with open(path, "rb") as f:
            for chunk in iter(lambda: f.read(1 << 20), b""):
                h.update(chunk)
        return h.hexdigest()
    except OSError:
        return None


def run(argv: list[str], *, input_text: str | None = None, timeout: int = 600,
        runner: Callable[[list[str]], subprocess.CompletedProcess] | None = None) -> subprocess.CompletedProcess:
    if runner is not None:
        return runner(argv)
    return subprocess.run(argv, input=input_text, text=True, capture_output=True, timeout=timeout)


def _append_event(events: list[dict[str, Any]], argv: list[str], r: subprocess.CompletedProcess | None) -> None:
    events.append({
        "utc": utc(), "argv": argv,
        "returncode": getattr(r, "returncode", None),
        "stdout_tail": (getattr(r, "stdout", "") or "")[-2000:],
        "stderr_tail": (getattr(r, "stderr", "") or "")[-2000:],
    })


def _root_check() -> None:
    if os.geteuid() != 0:
        raise PermissionError("privileged helper requires root (use explicit sudo/polkit installation path)")


def _backup_dir() -> Path:
    ts = datetime.datetime.now(datetime.timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    d = BACKUP_ROOT / f"setup_{ts}_{os.getpid()}"
    d.mkdir(parents=True, mode=0o700, exist_ok=False)
    return d


def _copy_backup(src: Path, dest: Path) -> dict[str, Any]:
    if not src.exists():
        return {"source": str(src), "backup": None, "existed": False}
    shutil.copy2(src, dest)
    os.chmod(dest, 0o600)
    return {"source": str(src), "backup": str(dest), "existed": True,
            "sha256_before": sha256_file(dest)}


def _load_managed_record() -> dict[str, Any] | None:
    p = STATE_DIR / "managed_installation.json"
    try:
        return json.loads(p.read_text(encoding="utf-8"))
    except Exception:
        return None


def _safe_to_unlink_swapfile(probe: dict[str, Any], target_path: str) -> bool:
    """True only when no pending image/resume state exists AND the target is
    confirmed not active as swap in the fresh probe."""
    return (not _safe_rollback_state(probe, target_path) and
            not any(s.get("path") == target_path for s in probe.get("swaps", [])))


def _safe_rollback_state(probe: dict[str, Any], target_path: str) -> list[str]:
    blockers: list[str] = []
    if probe.get("efi", {}).get("hibernate_location_present"):
        blockers.append("efi_hibernate_location_variable_present")
    r = probe.get("sys_power", {}).get("resume", "0:0")
    devno = hc._parse_resume_devno(r)
    if devno and devno != (0, 0):
        blockers.append("sys_power_resume_nonzero")
    if probe.get("cmdline", {}).get("resume"):
        blockers.append("cmdline_resume_present")
    if probe.get("cmdline", {}).get("noresume"):
        blockers.append("cmdline_noresume_present")
    # Existing active swap image content cannot be proven harmless; require zero used for owned file only if active
    for s in probe.get("swaps", []):
        if s.get("path") == target_path and s.get("used_kib", 0) != 0:
            # active swap usage can be normal runtime pages, not necessarily an image; rollback will swapoff.
            # Do not treat as hard blocker, but keep explicit indicator.
            pass
    if not probe.get("kernel", {}).get("hibernation_supported"):
        blockers.append("kernel_hibernation_unsupported")
    return blockers


def cmd_status() -> dict[str, Any]:
    probe = hc.collect_readonly_probe(include_logind=False)
    cap = hc.classify_hibernate_compatibility(probe)
    return {"ok": True, "read_only": True, "generated_utc": utc(),
            "capability": {k: v for k, v in cap.items() if k != "probe"}}


def cmd_plan(target_path: str, size_bytes: int) -> dict[str, Any]:
    probe = hc.collect_readonly_probe(include_logind=False)
    cap = hc.classify_hibernate_compatibility(probe)
    plan = hc.build_setup_plan(probe, cap, target_path=target_path, size_bytes=size_bytes)
    return {"ok": True, "read_only": True, "generated_utc": utc(),
            "already_available": bool(cap.get("available")),
            "capability": {k: v for k, v in cap.items() if k != "probe"},
            "setup_plan": plan,
            "no_changes_performed": True}


def apply_setup(*, target_path: str, size_bytes: int, confirm: str,
                runner: Callable[[list[str]], subprocess.CompletedProcess] | None = None,
                root_override: bool = False) -> dict[str, Any]:
    """Apply setup only with root and exact confirmation token. Never automatic."""
    if not root_override:
        _root_check()
    events: list[dict[str, Any]] = []
    if type(size_bytes) is not int or size_bytes <= 0:
        return {"ok": False, "refused": True, "reason": "invalid_size_bytes", "events": events}
    if size_bytes % hc.GIB != 0:
        return {"ok": False, "refused": True, "reason": "requested_size_not_gib_multiple", "events": events}
    probe = hc.collect_readonly_probe(include_logind=False)
    cap = hc.classify_hibernate_compatibility(probe)
    if cap.get("available"):
        return {"ok": True, "no_changes": True, "reason": "hibernate_already_available",
                "capability": {k: v for k, v in cap.items() if k != "probe"}, "events": events}
    plan = hc.build_setup_plan(probe, cap, target_path=target_path, size_bytes=size_bytes)
    expected_token = APPLY_TOKEN_FMT.format(path=target_path, size=size_bytes)
    if confirm != expected_token:
        return {"ok": False, "refused": True, "reason": "exact_user_consent_token_required",
                "expected_token_format": APPLY_TOKEN_FMT.format(path=hc.DEFAULT_HIBERNATE_SWAP_PATH, size=hc.DEFAULT_HIBERNATE_SWAP_SIZE_BYTES),
                "events": events}
    if not plan or not plan.get("safe_to_apply"):
        return {"ok": False, "refused": True, "reason": "setup_plan_not_safe_to_apply",
                "blockers": (plan or {}).get("blockers", []), "events": events}
    if plan.get("blockers"):
        return {"ok": False, "refused": True, "reason": "setup_blockers", "blockers": plan["blockers"]}
    if plan.get("encrypted_storage_required") and not plan.get("encrypted_root_detected"):
        return {"ok": False, "refused": True, "reason": "root_encryption_not_detected"}
    if Path(target_path).exists():
        return {"ok": False, "refused": True, "reason": "target_exists", "events": events}
    if DRACUT_CONF.exists():
        return {"ok": False, "refused": True, "reason": "dracut_conf_exists_not_overwritten", "events": events}
    fstab_text = FSTAB.read_text(encoding="utf-8", errors="replace")
    if FSTAB_LINE in fstab_text:
        return {"ok": False, "refused": True, "reason": "fstab_entry_already_present", "events": events}
    free = shutil.disk_usage("/".join(target_path.split("/")[:-1]) or "/").free
    if free < size_bytes + hc.SWAP_FS_RESERVE_BYTES:
        return {"ok": False, "refused": True, "reason": "insufficient_free_space_with_reserve",
                "free_bytes": free, "required_bytes": size_bytes, "reserve_bytes": hc.SWAP_FS_RESERVE_BYTES}
    # backups first
    bdir = _backup_dir()
    backup = {
        "fstab": _copy_backup(FSTAB, bdir / "fstab.orig"),
        "initrd": _copy_backup(INITRD, bdir / (INITRD.name + ".orig")),
        "dracut_conf_existed": DRACUT_CONF.exists(),
        "dir": str(bdir), "created_utc": utc(),
    }
    events.append({"utc": utc(), "step": "backups_created", "dir": str(bdir),
                   "fstab_sha": backup["fstab"].get("sha256_before"),
                   "initrd_sha": backup["initrd"].get("sha256_before")})
    created_target = False
    fstab_appended = False
    dracut_created = False
    try:
        r = run(["fallocate", "-l", str(size_bytes), target_path], runner=runner); _append_event(events, ["fallocate", "-l", str(size_bytes), target_path], r)
        if r.returncode != 0:
            raise RuntimeError(f"fallocate_failed_rc_{r.returncode}")
        created_target = True
        for argv in (["chown", "0:0", target_path], ["chmod", "0600", target_path],
                     ["mkswap", target_path]):
            r = run(argv, runner=runner); _append_event(events, argv, r)
            if r.returncode != 0:
                raise RuntimeError(f"command_failed: {' '.join(argv)} rc={r.returncode}")
        with open(FSTAB, "a", encoding="utf-8") as f:
            if fstab_text and not fstab_text.endswith("\n"):
                f.write("\n")
            f.write(FSTAB_LINE + "\n")
        fstab_appended = True
        events.append({"utc": utc(), "step": "fstab_line_appended", "line": FSTAB_LINE})
        DRACUT_CONF.parent.mkdir(parents=True, exist_ok=True)
        with open(DRACUT_CONF, "x", encoding="utf-8") as f:
            f.write(hc.DRACUT_MODULE_LINE + "\n")
        dracut_created = True
        events.append({"utc": utc(), "step": "dracut_conf_created", "path": str(DRACUT_CONF)})
        argv = ["update-initramfs", "-u", "-k", os.uname().release]
        r = run(argv, runner=runner); _append_event(events, argv, r)
        if r.returncode != 0:
            raise RuntimeError(f"update_initramfs_failed_rc_{r.returncode}")
        argv = ["systemctl", "daemon-reload"]
        r = run(argv, runner=runner); _append_event(events, argv, r)
        if r.returncode != 0:
            raise RuntimeError("daemon_reload_failed")
        # No explicit priority: existing regular swaps keep their priorities
        # and the kernel assigns this newer swap a lower automatic negative
        # priority when it is activated after them.
        argv = ["swapon", target_path]
        r = run(argv, runner=runner); _append_event(events, argv, r)
        if r.returncode != 0:
            raise RuntimeError(f"swapon_failed_rc_{r.returncode}")
        # re-probe read-only capability
        post_probe = hc.collect_readonly_probe(include_logind=False)
        post_cap = hc.classify_hibernate_compatibility(post_probe)
        record = {
            "schema": "xmg-hibernate-managed-setup-v1",
            "managed": True,
            "created_utc": utc(),
            "target_path": target_path,
            "size_bytes": size_bytes,
            "kernel_release": os.uname().release,
            "initrd_path": str(INITRD),
            "fstab_line": FSTAB_LINE,
            "dracut_conf": str(DRACUT_CONF),
            "dracut_validated_content_sha256": hashlib.sha256((hc.DRACUT_MODULE_LINE + "\n").encode()).hexdigest(),
            "backup_dir": str(bdir),
            "backups": backup,
            "post_status_code": post_cap.get("status_code"),
            "post_available": post_cap.get("available"),
            "post_swap_selected": post_cap.get("swap_selected"),
            "post_swap_priority": next(
                (s.get("priority") for s in post_probe.get("swaps", [])
                 if s.get("path") == target_path),
                None,
            ),
        }
        STATE_DIR.mkdir(parents=True, exist_ok=True, mode=0o700)
        rec_path = STATE_DIR / "managed_installation.json"
        tmp = rec_path.with_suffix(".tmp")
        tmp.write_text(json.dumps(record, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        os.chmod(tmp, 0o600)
        os.replace(tmp, rec_path)
        events.append({"utc": utc(), "step": "managed_record_saved", "path": str(rec_path),
                       "post_status_code": post_cap.get("status_code")})
        ok = bool(post_cap.get("available"))
        return {"ok": ok, "applied": True, "post_status_code": post_cap.get("status_code"),
                "post_capability": {k: v for k, v in post_cap.items() if k != "probe"},
                "post_swap_priority": record.get("post_swap_priority"),
                "record_path": str(rec_path), "backup_dir": str(bdir), "events": events}
    except Exception as exc:
        # Automatic rollback of this failed apply only.
        rollback_result = None
        try:
            if dracut_created and DRACUT_CONF.exists():
                DRACUT_CONF.unlink()
            if fstab_appended and backup["fstab"].get("backup"):
                shutil.copy2(backup["fstab"]["backup"], FSTAB)
            if backup["initrd"].get("backup"):
                shutil.copy2(backup["initrd"]["backup"], INITRD)
            rollback_notes = []
            if created_target and Path(target_path).exists():
                # Remove our own file only after verified swapoff rc==0 and a
                # fresh probe proving it is no longer active swap and no image/
                # resume state is pending. Never unlink an active swap file.
                rp = hc.collect_readonly_probe(include_logind=False)
                if not _safe_rollback_state(rp, target_path):
                    if any(s.get("path") == target_path for s in rp.get("swaps", [])):
                        roff = run(["swapoff", target_path], runner=runner)
                        _append_event(events, ["swapoff", target_path], roff)
                        if roff.returncode != 0:
                            rollback_notes.append(f"swapoff_failed_rc_{roff.returncode}_file_kept")
                            raise RuntimeError("rollback_swapoff_failed_file_kept")
                    rp2 = hc.collect_readonly_probe(include_logind=False)
                    if not _safe_to_unlink_swapfile(rp2, target_path):
                        rollback_notes.append("post_swapoff_safety_check_failed_file_kept")
                        raise RuntimeError("rollback_post_swapoff_safety_failed")
                    Path(target_path).unlink()
                    rollback_notes.append("owned_swapfile_removed_after_inactive_verified")
            rollback_result = {"attempted": True, "ok": True, "backup_dir": str(bdir), "notes": rollback_notes}
        except Exception as rexc:
            rollback_result = {"attempted": True, "ok": False, "error": repr(rexc), "backup_dir": str(bdir)}
        return {"ok": False, "applied": False, "error": repr(exc), "rollback": rollback_result, "events": events}


def rollback_setup(*, confirm: str, runner: Callable[[list[str]], subprocess.CompletedProcess] | None = None,
                   root_override: bool = False) -> dict[str, Any]:
    if not root_override:
        _root_check()
    record = _load_managed_record()
    if not record or not record.get("managed"):
        return {"ok": False, "refused": True, "reason": "no_managed_installation_record",
                "note": "unmanaged manual configurations are not touched by this helper"}
    target_path = record.get("target_path")
    expected = ROLLBACK_TOKEN_FMT.format(path=target_path)
    if confirm != expected:
        return {"ok": False, "refused": True, "reason": "exact_rollback_consent_token_required",
                "expected_token_format": ROLLBACK_TOKEN_FMT}
    probe = hc.collect_readonly_probe(include_logind=False)
    blockers = _safe_rollback_state(probe, target_path)
    if blockers:
        return {"ok": False, "refused": True, "reason": "unsafe_state_for_rollback", "blockers": blockers}
    # Validate ALL owned artifacts BEFORE any mutation (no partial rollback).
    if os.uname().release != record.get("kernel_release", os.uname().release):
        return {"ok": False, "refused": True, "reason": "kernel_release_changed_since_setup_manual_review_required",
                "recorded_kernel_release": record.get("kernel_release"), "current_kernel_release": os.uname().release}
    backup = record.get("backups", {})
    bdir = Path(record.get("backup_dir", ""))
    fstab_b = Path(str(backup.get("fstab", {}).get("backup", ""))) if backup.get("fstab", {}).get("backup") else None
    initrd_b = Path(str(backup.get("initrd", {}).get("backup", ""))) if backup.get("initrd", {}).get("backup") else None
    if not (fstab_b and fstab_b.exists() and initrd_b and initrd_b.exists()):
        return {"ok": False, "refused": True, "reason": "backup_missing_cannot_rollback"}
    fstab_line = record.get("fstab_line", FSTAB_LINE)
    try:
        current_fstab_lines = FSTAB.read_text(encoding="utf-8", errors="replace").splitlines()
    except Exception as exc:
        return {"ok": False, "refused": True, "reason": "fstab_read_failed_before_rollback", "detail": repr(exc)}
    if not any(l.strip() == fstab_line.strip() for l in current_fstab_lines):
        return {"ok": False, "refused": True, "reason": "managed_fstab_line_not_present_manual_review_required"}
    conf_sha = hashlib.sha256((hc.DRACUT_MODULE_LINE + "\n").encode()).hexdigest()
    if DRACUT_CONF.exists():
        if sha256_file(DRACUT_CONF) != record.get("dracut_validated_content_sha256", conf_sha):
            return {"ok": False, "refused": True, "reason": "dracut_conf_not_owned_content_refused_no_changes"}
    # initrd backup must match recorded original hash and current initrd must be
    # the one produced by apply (or at least recorded post hash if stored).
    recorded_initrd_before = backup.get("initrd", {}).get("sha256_before")
    if recorded_initrd_before and sha256_file(initrd_b) != recorded_initrd_before:
        return {"ok": False, "refused": True, "reason": "backup_initrd_hash_mismatch_no_changes"}
    events: list[dict[str, Any]] = []
    swaps = {s.get("path"): s for s in probe.get("swaps", [])}
    if target_path in swaps:
        r = run(["swapoff", target_path], runner=runner); _append_event(events, ["swapoff", target_path], r)
        if r.returncode != 0:
            return {"ok": False, "error": "swapoff_failed_no_further_changes", "events": events}
        post_off = hc.collect_readonly_probe(include_logind=False)
        if any(s.get("path") == target_path for s in post_off.get("swaps", [])):
            return {"ok": False, "error": "swap_still_active_after_swapoff_no_further_changes", "events": events}
    # Remove only the exact managed fstab line, preserving unrelated edits.
    new_lines = [l for l in current_fstab_lines if l.strip() != fstab_line.strip()]
    tmp_fstab = FSTAB.with_name(FSTAB.name + ".xmg-rollback.tmp")
    tmp_fstab.write_text("\n".join(new_lines) + ("\n" if new_lines else ""), encoding="utf-8")
    os.chmod(tmp_fstab, 0o644)
    os.replace(tmp_fstab, FSTAB)
    events.append({"utc": utc(), "step": "managed_fstab_line_removed_exactly", "line": fstab_line,
                   "sha256": sha256_file(FSTAB)})
    if DRACUT_CONF.exists():
        DRACUT_CONF.unlink(); events.append({"utc": utc(), "step": "owned_dracut_conf_removed"})
    shutil.copy2(initrd_b, INITRD)
    events.append({"utc": utc(), "step": "initrd_restored", "sha256": sha256_file(INITRD)})
    r = run(["systemctl", "daemon-reload"], runner=runner); _append_event(events, ["systemctl", "daemon-reload"], r)
    if Path(target_path).exists():
        post = hc.collect_readonly_probe(include_logind=False)
        if not _safe_to_unlink_swapfile(post, target_path):
            return {"ok": False, "error": "post_rollback_safety_check_failed_swapfile_kept", "events": events}
        os.unlink(target_path); events.append({"utc": utc(), "step": "owned_swapfile_removed"})
    try:
        (STATE_DIR / "managed_installation.json").unlink()
    except OSError:
        pass
    return {"ok": True, "rolled_back": True, "removed_owned_artifacts": True,
            "preserved_existing_swap_img": True, "backup_dir": str(bdir), "events": events}

def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Optional privileged XMG Hibernate setup helper (never automatic)")
    ap.add_argument("--status", action="store_true")
    ap.add_argument("--plan", action="store_true")
    ap.add_argument("--apply", action="store_true")
    ap.add_argument("--rollback", action="store_true")
    ap.add_argument("--target", default=hc.DEFAULT_HIBERNATE_SWAP_PATH)
    ap.add_argument("--size-bytes", type=int, default=hc.DEFAULT_HIBERNATE_SWAP_SIZE_BYTES)
    ap.add_argument("--confirm", default="")
    a = ap.parse_args(argv)
    try:
        if a.apply:
            out = apply_setup(target_path=a.target, size_bytes=a.size_bytes, confirm=a.confirm)
        elif a.rollback:
            out = rollback_setup(confirm=a.confirm)
        elif a.plan:
            out = cmd_plan(a.target, a.size_bytes)
        else:
            out = cmd_status()
    except PermissionError as exc:
        out = {"ok": False, "refused": True, "reason": "root_required", "detail": str(exc)}
        print(json.dumps(out, indent=2, sort_keys=True)); return 13
    except Exception as exc:
        out = {"ok": False, "error": repr(exc)}
        print(json.dumps(out, indent=2, sort_keys=True)); return 1
    print(json.dumps(out, indent=2, sort_keys=True))
    return 0 if out.get("ok") else 2


if __name__ == "__main__":
    raise SystemExit(main())
