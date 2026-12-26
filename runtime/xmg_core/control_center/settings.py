# SPDX-License-Identifier: GPL-2.0-or-later
# Copyright (c) 2026 Gerald Hasani

"""Desired persistent settings store, separate from observed hardware state."""
from __future__ import annotations

import contextlib
import copy
import fcntl
import json
import os
import re
import stat
import tempfile
from pathlib import Path
from typing import Any

SCHEMA = "xmg-control-center-settings-v1"
VERSION = 1
MAX_BYTES = 65536
MAX_DEPTH = 4
_MODULE_RE = re.compile(r"^[a-z][a-z0-9_.-]{0,63}$")


class DesiredSettingsError(RuntimeError):
    pass


def _validate_module_name(module: Any) -> str:
    if not isinstance(module, str) or not _MODULE_RE.match(module):
        raise DesiredSettingsError("invalid module name")
    return module


def _validate_value(value: Any, depth: int = 0) -> None:
    if depth > MAX_DEPTH:
        raise DesiredSettingsError("settings nesting too deep")
    if value is None or isinstance(value, (bool, int, float, str)):
        if isinstance(value, float) and not (value == value and abs(value) != float("inf")):
            raise DesiredSettingsError("non-finite number")
        if isinstance(value, str) and len(value) > 1024:
            raise DesiredSettingsError("string value too long")
        return
    if isinstance(value, list):
        if len(value) > 128:
            raise DesiredSettingsError("list too long")
        for v in value:
            _validate_value(v, depth + 1)
        return
    if isinstance(value, dict):
        if len(value) > 128:
            raise DesiredSettingsError("dict too large")
        for k, v in value.items():
            if not isinstance(k, str) or len(k) > 128:
                raise DesiredSettingsError("invalid key")
            _validate_value(v, depth + 1)
        return
    raise DesiredSettingsError("unsupported setting value type")


def _safe_regular_file(path: Path, *, must_exist: bool) -> bool:
    """Reject symlinks/non-regular files; return exists. Never follows final symlink."""
    try:
        st = os.lstat(path)
    except FileNotFoundError:
        if must_exist:
            raise DesiredSettingsError("settings path missing")
        return False
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
        raise DesiredSettingsError("settings path unsafe (symlink/non-regular)")
    return True


def _check_dir_component(cur: Path, *, must_exist: bool = False,
                         strict: bool = False) -> bool:
    try:
        st = os.lstat(cur)
    except FileNotFoundError:
        if must_exist:
            raise DesiredSettingsError("settings parent missing")
        return False
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISDIR(st.st_mode):
        raise DesiredSettingsError("settings parent path unsafe (symlink/non-directory)")
    if strict:
        if st.st_uid != os.geteuid():
            raise DesiredSettingsError("settings parent directory ownership unsafe")
        if st.st_mode & 0o022:
            raise DesiredSettingsError("settings parent directory permissions too open")
    return True


def _safe_parent(path: Path, *, require_exists: bool = True) -> None:
    parent = path.parent
    if not parent.is_absolute():
        raise DesiredSettingsError("settings path must be absolute")
    cur = Path(parent.anchor or "/")
    # Reject symlink/non-directory components anywhere; enforce ownership and
    # non-group/world-writable permissions on the direct parent directory.
    for part in parent.parts[1:]:
        cur = cur / part
        if not _check_dir_component(cur, must_exist=False, strict=False):
            break
    exists = _check_dir_component(parent, must_exist=False, strict=False)
    if exists:
        _check_dir_component(parent, must_exist=True, strict=True)
    elif require_exists:
        raise DesiredSettingsError("settings parent missing")


def _ensure_parent(path: Path) -> None:
    parent = path.parent
    if not parent.is_absolute():
        raise DesiredSettingsError("settings path must be absolute")
    cur = Path(parent.anchor or "/")
    for part in parent.parts[1:]:
        cur = cur / part
        if not _check_dir_component(cur, must_exist=False, strict=False):
            try:
                os.mkdir(cur, 0o700)
            except FileExistsError:
                pass
            _check_dir_component(cur, must_exist=True, strict=True)
    _check_dir_component(parent, must_exist=True, strict=True)


class MemoryDesiredSettingsStore:
    def __init__(self) -> None:
        self._settings: dict[str, dict[str, Any]] = {}
        self.writes = 0

    def get_module(self, module: str) -> dict[str, Any] | None:
        _validate_module_name(module)
        val = self._settings.get(module)
        return copy.deepcopy(val) if isinstance(val, dict) else None

    def set_module(self, module: str, value: dict[str, Any]) -> None:
        _validate_module_name(module)
        if not isinstance(value, dict):
            raise DesiredSettingsError("invalid module settings")
        _validate_value(value)
        try:
            encoded = json.dumps(value, allow_nan=False)
        except (TypeError, ValueError) as exc:
            raise DesiredSettingsError("settings not serializable") from exc
        if len(encoded.encode()) > MAX_BYTES:
            raise DesiredSettingsError("settings too large")
        if module not in self._settings and len(self._settings) >= 64:
            raise DesiredSettingsError("too many settings modules")
        self._settings[module] = copy.deepcopy(value)
        self.writes += 1

    def snapshot(self) -> dict[str, Any]:
        return {"schema": SCHEMA, "version": VERSION,
                "modules": copy.deepcopy(self._settings)}


class JsonDesiredSettingsStore:
    """Versioned JSON desired-settings store; never touches hardware.

    Symlink/non-regular paths and symlinked parent components are rejected;
    writes take an exclusive advisory lock on a sibling lock file, reload the
    latest disk state, validate bounded content and atomically replace the file
    (0600) with parent directory fsync. No hardware apply occurs.
    """

    def __init__(self, path: str | Path) -> None:
        self.path = Path(path)
        self.writes = 0
        _safe_parent(self.path, require_exists=False)
        self._lock_path = self.path.with_name(self.path.name + ".lock")
        # Load/validate existing state once without creating anything.
        self._read_disk()

    def _read_disk(self) -> dict[str, Any]:
        _safe_parent(self.path, require_exists=False)
        if not _safe_regular_file(self.path, must_exist=False):
            return {"schema": SCHEMA, "version": VERSION, "modules": {}}
        try:
            # O_NOFOLLOW + fstat + bounded read eliminate read-side symlink
            # TOCTOU and oversized-file memory exposure.
            fd = os.open(str(self.path), os.O_RDONLY | os.O_NOFOLLOW)
            try:
                st = os.fstat(fd)
                if not stat.S_ISREG(st.st_mode) or stat.S_ISLNK(st.st_mode):
                    raise DesiredSettingsError("settings file unsafe")
                if st.st_uid != os.geteuid():
                    raise DesiredSettingsError("settings file ownership unsafe")
                if st.st_mode & 0o077:
                    raise DesiredSettingsError("settings file permissions too open")
                if st.st_size > MAX_BYTES:
                    raise DesiredSettingsError("settings file too large")
                with os.fdopen(fd, "r") as f:
                    fd = -1
                    text = f.read(MAX_BYTES + 1)
                if len(text.encode()) > MAX_BYTES:
                    raise DesiredSettingsError("settings file too large")
                raw = json.loads(text)
            finally:
                if fd >= 0:
                    os.close(fd)
        except DesiredSettingsError:
            raise
        except (OSError, ValueError) as exc:
            raise DesiredSettingsError("cannot read desired settings") from exc
        if (not isinstance(raw, dict) or raw.get("schema") != SCHEMA
                or type(raw.get("version")) is not int
                or raw.get("version") != VERSION
                or not isinstance(raw.get("modules"), dict)):
            raise DesiredSettingsError("unsupported/corrupt desired settings schema")
        if len(raw["modules"]) > 64:
            raise DesiredSettingsError("too many settings modules")
        for k, v in raw["modules"].items():
            _validate_module_name(k)
            if not isinstance(v, dict):
                raise DesiredSettingsError("invalid module section")
            _validate_value(v)
        return raw

    @contextlib.contextmanager
    def _locked(self):
        _safe_parent(self._lock_path, require_exists=True)
        if _safe_regular_file(self._lock_path, must_exist=False):
            st = os.lstat(self._lock_path)
            if st.st_mode & 0o077 or st.st_uid != os.geteuid():
                raise DesiredSettingsError("settings lock permissions/owner unsafe")
        flags = os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW
        try:
            fd = os.open(self._lock_path, flags, 0o600)
        except OSError as exc:
            raise DesiredSettingsError("cannot open settings lock") from exc
        try:
            st = os.fstat(fd)
            if not stat.S_ISREG(st.st_mode):
                raise DesiredSettingsError("settings lock unsafe")
            os.fchmod(fd, 0o600)
            fcntl.flock(fd, fcntl.LOCK_EX)
            yield
        finally:
            try:
                fcntl.flock(fd, fcntl.LOCK_UN)
            except OSError:
                pass
            os.close(fd)

    def get_module(self, module: str) -> dict[str, Any] | None:
        _validate_module_name(module)
        # Fresh read avoids stale cross-instance state (atomic replace on write).
        data = self._read_disk()
        val = data["modules"].get(module)
        return copy.deepcopy(val) if isinstance(val, dict) else None

    def set_module(self, module: str, value: dict[str, Any]) -> None:
        _validate_module_name(module)
        if not isinstance(value, dict):
            raise DesiredSettingsError("invalid module settings")
        _validate_value(value)
        try:
            encoded = json.dumps(value, allow_nan=False)
        except (TypeError, ValueError) as exc:
            raise DesiredSettingsError("settings not serializable") from exc
        if len(encoded.encode()) > MAX_BYTES:
            raise DesiredSettingsError("settings too large")
        try:
            _ensure_parent(self.path)
            _ensure_parent(self._lock_path)
        except DesiredSettingsError:
            raise
        except OSError as exc:
            raise DesiredSettingsError("cannot create settings parent") from exc
        try:
            with self._locked():
                data = self._read_disk()  # reload latest disk state under lock
                if module not in data["modules"] and len(data["modules"]) >= 64:
                    raise DesiredSettingsError("too many settings modules")
                data["modules"][module] = copy.deepcopy(value)
                text = json.dumps(data, indent=2, sort_keys=True, allow_nan=False) + "\n"
                if len(text.encode()) > MAX_BYTES:
                    raise DesiredSettingsError("settings file too large")
                parent = self.path.parent
                _safe_parent(self.path, require_exists=True)
                fd, tmp = tempfile.mkstemp(prefix=".settings-", dir=str(parent))
                try:
                    try:
                        os.fchmod(fd, 0o600)
                    except OSError:
                        pass
                    with os.fdopen(fd, "w") as f:
                        f.write(text)
                        f.flush()
                        os.fsync(f.fileno())
                    os.replace(tmp, self.path)
                    tmp = None
                    try:
                        dfd = os.open(str(parent), os.O_RDONLY | os.O_DIRECTORY)
                        try:
                            os.fsync(dfd)
                        finally:
                            os.close(dfd)
                    except OSError:
                        pass
                finally:
                    if tmp is not None:
                        try:
                            os.unlink(tmp)
                        except OSError:
                            pass
        except DesiredSettingsError:
            raise
        except OSError as exc:
            raise DesiredSettingsError("cannot write desired settings") from exc
        except Exception as exc:
            raise DesiredSettingsError("cannot write desired settings") from exc
        self.writes += 1

    def snapshot(self) -> dict[str, Any]:
        return copy.deepcopy(self._read_disk())
