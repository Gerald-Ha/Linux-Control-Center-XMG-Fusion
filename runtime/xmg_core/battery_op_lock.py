# SPDX-License-Identifier: GPL-2.0-or-later
# Copyright (c) 2026 Gerald Hasani

"""Cross-domain exclusive operation lock for B3 and P1 battery experiments.

B3 uses the `/run/xmg-b3/module.lock` recovery/module domain and P1 uses
`/run/xmg-p1/module.lock`. To ensure a B3 operation and a P1 operation can
never execute concurrently across those separate domains, all active
supervisor/preflight/dry-run operations and any guard restore attempt also
acquire this shared global lock:

    /run/xmg-battery-ops/operation.lock  (root-owned dir 0700, file 0600)

No hardware I/O here. Non-default paths are allowed for offline tests and use
the same flock semantics without the root-directory validation.
"""
from __future__ import annotations

import fcntl
import math
import os
import stat
import time
from contextlib import contextmanager

OPERATION_LOCK_DIR = "/run/xmg-battery-ops"
OPERATION_LOCK_FILE = os.path.join(OPERATION_LOCK_DIR, "operation.lock")


def ensure_operation_lock_dir(path=OPERATION_LOCK_DIR):
    """Create/validate root-owned, non-world/group-accessible global dir."""
    if os.geteuid() != 0:
        raise PermissionError("global battery operation lock directory requires root ownership")
    try:
        os.mkdir(path, 0o700)
    except FileExistsError:
        pass
    st = os.lstat(path)
    if not stat.S_ISDIR(st.st_mode):
        raise PermissionError(f"operation lock path is not a directory: {path}")
    if st.st_uid != 0 or st.st_gid != 0:
        raise PermissionError(f"operation lock dir not root:root: {path} uid={st.st_uid} gid={st.st_gid}")
    if st.st_mode & (stat.S_ISUID | stat.S_ISGID | stat.S_ISVTX | 0o077):
        raise PermissionError(f"operation lock dir permissions unsafe: {oct(st.st_mode & 0o7777)}")
    return path


@contextmanager
def operation_lock(path=OPERATION_LOCK_FILE, timeout_s=2.0):
    """Cross-process exclusive flock held for an entire B3/P1 operation."""
    try:
        timeout_s = float(timeout_s)
    except (TypeError, ValueError) as exc:
        raise ValueError("operation lock timeout must be a finite number >= 0") from exc
    if not math.isfinite(timeout_s) or timeout_s < 0:
        raise ValueError("operation lock timeout must be a finite number >= 0")
    is_default = str(path) == OPERATION_LOCK_FILE
    if is_default:
        ensure_operation_lock_dir()
    fd = os.open(str(path), os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
    acquired = False
    try:
        if is_default:
            st = os.fstat(fd)
            if not stat.S_ISREG(st.st_mode) or st.st_uid != 0:
                raise PermissionError(f"unsafe battery operation lock file: {path}")
            os.fchmod(fd, 0o600)
        deadline = time.monotonic() + float(timeout_s)
        while True:
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                acquired = True
                break
            except BlockingIOError:
                if time.monotonic() >= deadline:
                    break
                time.sleep(0.05)
        yield acquired
    finally:
        if acquired:
            try:
                fcntl.flock(fd, fcntl.LOCK_UN)
            except OSError:
                pass
        try:
            os.close(fd)
        except OSError:
            pass
