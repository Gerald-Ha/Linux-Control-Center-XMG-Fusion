#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
# Copyright (c) 2026 Gerald Hasani

"""Narrow Ubuntu power-profiles-daemon (PPD) coupling helper.

The LCC fan service may optionally align the desktop's *Ubuntu power mode*
with an explicitly applied fan profile. PPD remains authoritative: this
module only uses the supported ``powerprofilesctl`` interface and never
writes EPP, CPU governors, ``platform_profile`` or other kernel/sysfs
state directly. Battery charging profiles are deliberately unrelated.

All command execution is injectable so tests never touch the host power
mode. Only the three public PPD profile names are accepted.
"""
from __future__ import annotations

import subprocess
from typing import Callable, Sequence

SUPPORTED_POWER_PROFILES = ("power-saver", "balanced", "performance")
DEFAULT_POWER_PROFILE = "balanced"


class PowerProfilesError(RuntimeError):
    """A safe, sanitized PPD failure (no command secrets/paths echoed)."""

    def __init__(self, code: str, detail: str | None = None):
        super().__init__(code)
        self.code = code
        self.detail = detail


def is_valid_power_profile(value: object) -> bool:
    return isinstance(value, str) and value in SUPPORTED_POWER_PROFILES


def normalize_power_profile(value: object, default: str = DEFAULT_POWER_PROFILE) -> str:
    return value if is_valid_power_profile(value) else default


class PowerProfilesController:
    """Read/write the active PPD profile through the official CLI.

    ``runner`` may be injected for offline tests. It receives an argument
    list such as ``["get"]`` or ``["set", "balanced"]`` and returns stdout
    as text, raising either ``PowerProfilesError`` or another exception.
    """

    def __init__(self, binary: str = "/usr/bin/powerprofilesctl",
                 runner: Callable[[Sequence[str]], str] | None = None,
                 timeout_s: float = 5.0):
        self.binary = binary
        self._runner = runner or self._run
        self.timeout_s = float(timeout_s)

    def _run(self, args: Sequence[str]) -> str:
        try:
            proc = subprocess.run(
                [self.binary, *args],
                capture_output=True,
                text=True,
                timeout=self.timeout_s,
                check=False,
            )
        except FileNotFoundError as exc:
            raise PowerProfilesError("power_profiles_unavailable") from exc
        except subprocess.TimeoutExpired as exc:
            raise PowerProfilesError("power_profiles_timeout") from exc
        except Exception as exc:
            raise PowerProfilesError("power_profiles_command_failed",
                                     type(exc).__name__) from exc
        if proc.returncode != 0:
            detail = (proc.stderr or proc.stdout or "").strip().splitlines()
            raise PowerProfilesError(
                "power_profiles_command_failed",
                detail[0][:200] if detail else f"exit_{proc.returncode}",
            )
        return (proc.stdout or "").strip()

    @staticmethod
    def _first_line(text: str) -> str:
        lines = [ln.strip() for ln in str(text or "").splitlines() if ln.strip()]
        if not lines:
            raise PowerProfilesError("power_profiles_invalid_response")
        return lines[0]

    def get_active(self) -> str:
        mode = self._first_line(self._runner(["get"]))
        if not is_valid_power_profile(mode):
            raise PowerProfilesError("power_profiles_invalid_response")
        return mode

    def set_mode(self, requested: str) -> dict:
        """Switch PPD to ``requested`` and verify the actual active mode.

        Returns a plain dict and never raises for expected PPD/CLI failures.
        The caller keeps the fan profile active even when this returns
        ``ok: False`` and shows the reported actual state.
        """
        if not is_valid_power_profile(requested):
            return {"ok": False, "error": "invalid_power_profile",
                    "requested": requested, "active": None, "changed": False}
        try:
            before = self.get_active()
        except PowerProfilesError as exc:
            return {"ok": False, "error": exc.code, "requested": requested,
                    "active": None, "changed": False,
                    "detail": exc.detail or ""}
        if before == requested:
            return {"ok": True, "requested": requested, "active": requested,
                    "previous": before, "changed": False}
        try:
            self._runner(["set", requested])
        except PowerProfilesError as exc:
            try:
                actual = self.get_active()
            except PowerProfilesError:
                actual = None
            return {"ok": False, "error": exc.code, "requested": requested,
                    "active": actual, "previous": before, "changed": False,
                    "detail": exc.detail or ""}
        except Exception as exc:
            try:
                actual = self.get_active()
            except PowerProfilesError:
                actual = None
            return {"ok": False, "error": "power_profiles_command_failed",
                    "requested": requested, "active": actual,
                    "previous": before, "changed": False,
                    "detail": type(exc).__name__}
        try:
            after = self.get_active()
        except PowerProfilesError as exc:
            return {"ok": False, "error": exc.code, "requested": requested,
                    "active": None, "previous": before, "changed": False,
                    "detail": exc.detail or ""}
        if after != requested:
            return {"ok": False, "error": "power_profile_verification_failed",
                    "requested": requested, "active": after,
                    "previous": before, "changed": after != before}
        return {"ok": True, "requested": requested, "active": after,
                "previous": before, "changed": True}
