# SPDX-License-Identifier: GPL-2.0-or-later
# Copyright (c) 2026 Gerald Hasani

"""Linux Control Center service foundation (offline/development).

Hardware contracts are injectable; GUI/API layers do not access sysfs/EC
directly. No automatic CPU/hardware configuration changes on startup.

Exports are loaded lazily so lightweight protocol transports (for example the
reviewed RGB Stage A bundle) do not import the entire service/settings closure.
"""
from __future__ import annotations

__all__ = [
    "ControlCenterService",
    "JsonDesiredSettingsStore", "MemoryDesiredSettingsStore",
]


def __getattr__(name: str):
    if name == "ControlCenterService":
        from .service import ControlCenterService
        return ControlCenterService
    if name in ("JsonDesiredSettingsStore", "MemoryDesiredSettingsStore"):
        from . import settings
        return getattr(settings, name)
    raise AttributeError(f"module {__name__!r} has no attribute {name!r}")
