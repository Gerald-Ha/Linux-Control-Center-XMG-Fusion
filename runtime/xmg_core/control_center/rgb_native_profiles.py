# SPDX-License-Identifier: GPL-2.0-or-later
# Copyright (c) 2026 Gerald Hasani

"""Local software-side profile/settings storage for the native RGB backend.

Only local JSON profiles are stored; this never writes keyboard NVRAM/firmware.
Profiles hold requested logical settings and are applied through the reviewed
native protocol backend when the owner/user selects them.
"""
from __future__ import annotations

from dataclasses import dataclass, field
import json
import os
from pathlib import Path
import tempfile
import time
from typing import Any, Iterable

from xmg_core.control_center import rgb_native_protocol as proto


class ProfileError(ValueError):
    code = "rgb_native_profile_error"


def _norm_rgb(value: Iterable[int]) -> tuple[int, int, int]:
    vals = tuple(value)
    if len(vals) != 3 or any(type(v) is not int or not 0 <= v <= 255 for v in vals):
        raise ProfileError("RGB must be three integers 0..255")
    return vals  # type: ignore[return-value]


@dataclass
class RgbNativeProfile:
    name: str = "default"
    effect: str = "single"
    colors: list[tuple[int, int, int]] = field(default_factory=lambda: [(255, 0, 0)])
    brightness: int = 36
    speed_code: int = 3
    direction_or_mode: int = 0
    usermode_colors: dict[int, tuple[int, int, int]] = field(default_factory=dict)
    apply_usermode_lut: bool = True
    inactivity_timeout_s: float | None = 15.0
    created_at: float = field(default_factory=time.time)

    def validate(self) -> "RgbNativeProfile":
        if not isinstance(self.name, str) or not self.name.strip():
            raise ProfileError("profile name required")
        self.effect = proto.normalize_mqtt_effect_name(self.effect)
        spec = proto.EFFECT_SPECS[self.effect]
        if self.brightness not in proto.BRIGHTNESS_LEVELS:
            raise ProfileError(f"brightness must be one of {proto.BRIGHTNESS_LEVELS}")
        if self.speed_code not in proto.SPEED_LEVELS:
            raise ProfileError(f"speed_code must be one of {proto.SPEED_LEVELS}")
        if type(self.direction_or_mode) is not int or not 0 <= self.direction_or_mode <= 255:
            raise ProfileError("direction_or_mode byte invalid")
        dkind = spec.direction_kind
        if dkind == "wave":
            if self.direction_or_mode not in proto.WAVE_DIRECTION_BY_BYTE:
                raise ProfileError("Wave direction must be 1..4")
        elif dkind == "reactive":
            if self.direction_or_mode not in (0, 1):
                raise ProfileError("Reactive mode must be 0 or 1")
        else:
            if self.direction_or_mode != 0:
                raise ProfileError(f"effect {self.effect!r} does not support direction/mode")
        if self.effect not in ("usermode", "music"):
            if len(self.colors) > max(1, spec.color_slots):
                raise ProfileError("too many colours for effect slot count")
            self.colors = [_norm_rgb(c) for c in self.colors] or [(0, 0, 0)]
        else:
            self.colors = [_norm_rgb(c) for c in self.colors]
        cleaned: dict[int, tuple[int, int, int]] = {}
        for key, rgb in self.usermode_colors.items():
            try:
                kid = int(key)
            except Exception as exc:
                raise ProfileError("UserMode key ID must be integer") from exc
            if not 0 <= kid < proto.USERMODE_LOGICAL_SLOTS:
                raise ProfileError("UserMode key ID must be 0..125")
            cleaned[kid] = _norm_rgb(rgb)
        self.usermode_colors = cleaned
        if self.inactivity_timeout_s is not None:
            if type(self.inactivity_timeout_s) not in (int, float) or self.inactivity_timeout_s < 0:
                raise ProfileError("inactivity_timeout_s must be non-negative or null")
            self.inactivity_timeout_s = float(self.inactivity_timeout_s)
        if type(self.apply_usermode_lut) is not bool:
            raise ProfileError("apply_usermode_lut must be bool")
        return self

    def to_dict(self) -> dict[str, Any]:
        self.validate()
        return {
            "schema": "xmg-rgb-native-profile-v1",
            "name": self.name,
            "effect": self.effect,
            "colors": [list(c) for c in self.colors],
            "brightness": self.brightness,
            "speed_code": self.speed_code,
            "direction_or_mode": self.direction_or_mode,
            "usermode_colors": {str(k): list(v) for k, v in sorted(self.usermode_colors.items())},
            "apply_usermode_lut": self.apply_usermode_lut,
            "inactivity_timeout_s": self.inactivity_timeout_s,
            "created_at": self.created_at,
        }

    @staticmethod
    def _strict_bool(value: Any, name: str) -> bool:
        if type(value) is not bool:
            raise ProfileError(f"{name} must be a JSON boolean")
        return value

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "RgbNativeProfile":
        if not isinstance(data, dict) or data.get("schema") != "xmg-rgb-native-profile-v1":
            raise ProfileError("unsupported profile schema")
        return cls(
            name=str(data.get("name", "default")),
            effect=str(data.get("effect", "single")),
            colors=[_norm_rgb(c) for c in data.get("colors", [(0, 0, 0)])],
            brightness=int(data.get("brightness", 36)),
            speed_code=int(data.get("speed_code", 3)),
            direction_or_mode=int(data.get("direction_or_mode", 0)),
            usermode_colors={int(k): _norm_rgb(v) for k, v in dict(data.get("usermode_colors", {})).items()},
            apply_usermode_lut=RgbNativeProfile._strict_bool(data.get("apply_usermode_lut", True), "apply_usermode_lut"),
            inactivity_timeout_s=(None if data.get("inactivity_timeout_s") is None
                                  else float(data.get("inactivity_timeout_s"))),
            created_at=float(data.get("created_at", time.time())),
        ).validate()


@dataclass
class RgbNativeSettings:
    inactivity_timeout_s: float | None = 15.0
    never_off: bool = False
    music_source: str = "pipewire"
    music_frame_rate_hz: float = 20.0

    def validate(self) -> "RgbNativeSettings":
        if self.never_off:
            self.inactivity_timeout_s = None
        if self.inactivity_timeout_s is not None:
            if type(self.inactivity_timeout_s) not in (int, float) or self.inactivity_timeout_s < 0:
                raise ProfileError("inactivity_timeout_s invalid")
            self.inactivity_timeout_s = float(self.inactivity_timeout_s)
        if self.music_frame_rate_hz <= 0 or self.music_frame_rate_hz > 100:
            raise ProfileError("music_frame_rate_hz must be 0..100")
        return self

    def to_dict(self) -> dict[str, Any]:
        self.validate()
        return {
            "schema": "xmg-rgb-native-settings-v1",
            "inactivity_timeout_s": self.inactivity_timeout_s,
            "never_off": self.never_off,
            "music_source": self.music_source,
            "music_frame_rate_hz": self.music_frame_rate_hz,
        }

    @classmethod
    def from_dict(cls, data: dict[str, Any]) -> "RgbNativeSettings":
        if not isinstance(data, dict) or data.get("schema") != "xmg-rgb-native-settings-v1":
            raise ProfileError("unsupported settings schema")
        # Backward-compatible migration from the earlier level-stream fields.
        source = data.get("music_source", data.get("music_audio_source", "pipewire"))
        if "music_frame_rate_hz" in data:
            frame_rate = float(data["music_frame_rate_hz"])
        else:
            frame_rate = 20.0
        return cls(
            inactivity_timeout_s=(None if data.get("inactivity_timeout_s") is None
                                  else float(data.get("inactivity_timeout_s"))),
            never_off=RgbNativeProfile._strict_bool(data.get("never_off", False), "never_off"),
            music_source=str(source),
            music_frame_rate_hz=frame_rate,
        ).validate()


def _safe_name(name: str) -> str:
    lowered = name.strip().lower().replace(" ", "_")
    if not lowered or lowered.startswith("_") or any(c not in "abcdefghijklmnopqrstuvwxyz0123456789-_" for c in lowered):
        raise ProfileError("profile name must start with a letter/digit and may contain letters, digits, '-' and '_'")
    return lowered


def _atomic_write_json(path: Path, data: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp = tempfile.mkstemp(prefix=path.name + ".", suffix=".tmp", dir=str(path.parent))
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            json.dump(data, fh, indent=2, sort_keys=True)
            fh.write("\n")
            fh.flush()
            os.fsync(fh.fileno())
        os.replace(tmp, path)
    except Exception:
        try:
            os.unlink(tmp)
        except OSError:
            pass
        raise


class ProfileStore:
    """Local profile directory; default under XDG config/home."""

    def __init__(self, directory: str | Path | None = None) -> None:
        if directory is None:
            base = os.environ.get("XDG_CONFIG_HOME") or str(Path.home() / ".config")
            directory = Path(base) / "xmg-control-center" / "rgb-profiles"
        self.directory = Path(directory)
        self.directory.mkdir(parents=True, exist_ok=True)
        self.settings_path = self.directory / "_settings.json"

    def profile_path(self, name: str) -> Path:
        return self.directory / f"{_safe_name(name)}.json"

    def save(self, profile: RgbNativeProfile) -> Path:
        data = profile.to_dict()
        path = self.profile_path(profile.name)
        _atomic_write_json(path, data)
        return path

    def load(self, name: str) -> RgbNativeProfile:
        path = self.profile_path(name)
        try:
            data = json.loads(path.read_text(encoding="utf-8"))
        except FileNotFoundError as exc:
            raise ProfileError(f"profile {name!r} not found") from exc
        except Exception as exc:
            raise ProfileError(f"profile {name!r} unreadable: {exc}") from exc
        return RgbNativeProfile.from_dict(data)

    def list_profiles(self) -> list[str]:
        names = []
        for path in sorted(self.directory.glob("*.json")):
            if path.name.startswith("_"):
                continue
            names.append(path.stem)
        return names

    def delete(self, name: str) -> bool:
        path = self.profile_path(name)
        try:
            path.unlink()
            return True
        except FileNotFoundError:
            return False

    def save_settings(self, settings: RgbNativeSettings) -> Path:
        _atomic_write_json(self.settings_path, settings.to_dict())
        return self.settings_path

    def load_settings(self) -> RgbNativeSettings:
        try:
            data = json.loads(self.settings_path.read_text(encoding="utf-8"))
        except FileNotFoundError:
            return RgbNativeSettings()
        except Exception as exc:
            raise ProfileError(f"settings unreadable: {exc}") from exc
        return RgbNativeSettings.from_dict(data)
