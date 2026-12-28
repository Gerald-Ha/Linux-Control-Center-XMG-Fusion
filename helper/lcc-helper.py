#!/usr/bin/python3
# SPDX-License-Identifier: GPL-2.0-or-later
# Copyright (c) 2026 Gerald Hasani

"""Narrow allowlisted privileged helper for Linux Control Center.

Runs as root via pkexec (one JSON request on stdin, one JSON response on stdout).
It never accepts shell commands, arbitrary paths or raw EC/HID frames. All
hardware actions go through the existing qualified interfaces:
  * xmg_fanctl / xmg_batteryctl  -> running xmg-fan-lifecycle service (Unix socket)
  * hibernate_compat             -> read-only probe/classification/plan
  * xmg_core.control_center.turbo -> qualified TurboController + DesiredSettingsStore
  * /run/xmg-rgb-native/protected/rgb_native_privileged_backend.py -> qualified RGB
    JSON-line service, seeded from the root-owned package bundle when needed,
    only if the root-owned owner-authorization marker exists.
"""
from __future__ import annotations
import datetime
import hashlib
import json
import os
import select
import stat
import subprocess
import sys
from pathlib import Path

LIBDIR = Path("/usr/lib/linux-control-center-xmg")
V3_PY = Path("/usr/lib/linux-control-center-xmg/v3_python")
DEFAULT_RGB_BUNDLE = Path("/run/xmg-rgb-native/protected")
RGB_BUNDLE = DEFAULT_RGB_BUNDLE
RGB_SEED_SCRIPT = Path("/usr/lib/linux-control-center-xmg/lcc-rgb-bundle-setup.py")
RGB_AUTH_MARKER = Path("/etc/lcc/rgb-hardware-session-authorized")
RGB_APPLIED_SNAPSHOT = Path("/var/lib/lcc/rgb-applied.json")
TURBO_STORE = Path("/var/lib/lcc/turbo-desired-settings.json")
EXPERIMENTAL_DIR = Path("/run/lcc")
EXPERIMENTAL_CONSENTS = Path("/run/lcc/experimental-consents.json")
KNOWN_PROFILES = LIBDIR / "known_profiles_20261221.json"
MAX_INPUT = 65536

ALLOWED_EFFECTS = {"usermode","single","breathing","wave","reactive","rainbow","ripple","raindrop","marquee","spark","aurora","gaming","music"}
RGB_SNAPSHOT_SCHEMA = "lcc-rgb-applied-v1"
RGB_SNAPSHOT_KEYS = (
    "profile", "effect", "power", "brightness_level", "brightness_code",
    "speed_level", "speed_code", "direction", "wave_direction_byte6",
    "mode_byte", "global_color", "music_colors", "gaming_colors",
    "reactive_slots", "usermode_slot_count", "usermode_slots",
    "physical_mapping_version", "visualization",
)
BRIGHTNESS = {0, 8, 22, 36, 50}
SPEEDS = {10, 7, 5, 3, 1}
PROFILES = {"high_capacity", "balanced", "eco"}

class HelperError(Exception):
    def __init__(self, code: str, detail: str = ""):
        super().__init__(detail or code)
        self.code = code
        self.detail = detail

def fail(code: str, detail: str = "") -> None:
    raise HelperError(code, detail)

def _emit(obj: dict) -> None:
    sys.stdout.write(json.dumps(obj, separators=(",", ":")) + "\n")
    sys.stdout.flush()

def _require_types(params: dict, allowed: set[str]) -> None:
    if not isinstance(params, dict): fail("invalid_request", "params object required")
    extra = set(params) - allowed
    if extra: fail("invalid_request", f"unexpected parameters: {sorted(extra)}")

def _load_fan_battery_modules():
    sys.dont_write_bytecode = True
    if str(LIBDIR) not in sys.path:
        sys.path.insert(0, str(LIBDIR))
    import xmg_fanctl, xmg_batteryctl  # type: ignore
    return xmg_fanctl, xmg_batteryctl

def fan_call(req: dict) -> dict:
    fanctl, _ = _load_fan_battery_modules()
    res = fanctl.send(str(fanctl.DEFAULT_SOCKET), req, timeout=20.0)
    if not isinstance(res, dict): fail("operation_failed", "invalid fan service response")
    return res

def battery_call(req: dict) -> dict:
    _, batteryctl = _load_fan_battery_modules()
    res = batteryctl.send(str(batteryctl.DEFAULT_SOCKET), req, timeout=20.0)
    if not isinstance(res, dict): fail("operation_failed", "invalid battery service response")
    return res

def _parse_json_output(proc: subprocess.CompletedProcess) -> dict:
    text = (proc.stdout or "").strip()
    try:
        obj = json.loads(text)
    except Exception as exc:
        fail("operation_failed", f"qualified interface returned non-JSON: {type(exc).__name__}")
    if not isinstance(obj, dict): fail("operation_failed", "qualified interface returned non-object JSON")
    return obj

HIBERNATE_MANAGED_RECORD = Path("/var/lib/xmg-fan-lifecycle/hibernate-setup/managed_installation.json")


def _hibernate_managed_summary() -> dict:
    """Read-only summary of the root-owned LCC-managed setup record.
    Foreign/manual hibernation configurations never produce a managed record
    and therefore must never offer removal through the LCC helper."""
    try:
        record = json.loads(HIBERNATE_MANAGED_RECORD.read_text(encoding="utf-8"))
    except Exception:
        return {"managed": False}
    if not isinstance(record, dict) or record.get("managed") is not True:
        return {"managed": False}
    if record.get("target_path") != "/swap.hibernate":
        return {"managed": False}
    size = record.get("size_bytes")
    return {
        "managed": True,
        "target_path": "/swap.hibernate",
        "size_bytes": size if type(size) is int and size > 0 else None,
        "kernel_release": record.get("kernel_release") if isinstance(record.get("kernel_release"), str) else None,
    }


def hibernate_status() -> dict:
    sys.dont_write_bytecode = True
    if str(LIBDIR) not in sys.path:
        sys.path.insert(0, str(LIBDIR))
    import hibernate_compat  # type: ignore
    probe = hibernate_compat.collect_readonly_probe(include_logind=True)
    cap = hibernate_compat.classify_hibernate_compatibility(probe)
    plan = hibernate_compat.build_setup_plan(probe, cap)
    return {"probe": probe, "capability": cap, "setup_plan": plan,
            "managed": _hibernate_managed_summary()}

def turbo_controller():
    sys.dont_write_bytecode = True
    if str(V3_PY) not in sys.path:
        sys.path.insert(0, str(V3_PY))
    try:
        from xmg_core.control_center.turbo import TurboController  # type: ignore
        from xmg_core.control_center.privileged_helper import FilesystemTurboBackend  # type: ignore
        from xmg_core.control_center.settings import JsonDesiredSettingsStore  # type: ignore
    except Exception as exc:
        fail("operation_failed", f"qualified turbo modules unavailable: {type(exc).__name__}")
    TURBO_STORE.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    store = JsonDesiredSettingsStore(TURBO_STORE)
    return TurboController(FilesystemTurboBackend("/"), store)

def turbo_observe() -> dict:
    ctl = turbo_controller()
    cap = ctl.capabilities()
    obs = ctl.observe()
    return {"capabilities": {"supported": bool(cap.supported), "reason": getattr(cap, "reason", None)}, "observed": obs}

def _validate_profile_id(profile: str) -> str:
    if not isinstance(profile, str) or not profile or len(profile) > 80 or any(c not in "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_-" for c in profile):
        fail("invalid_request", "invalid profile id")
    try:
        data = json.loads(KNOWN_PROFILES.read_text(encoding="utf-8"))
    except Exception as exc:
        fail("operation_failed", f"known profile registry unavailable: {type(exc).__name__}")
    entry = (data.get("profiles") or {}).get(profile)
    if not isinstance(entry, dict): fail("invalid_request", "profile not in qualified registry")
    if entry.get("physical_status") != "physically_verified_fixed_duty_layout": fail("invalid_request", "profile is not fully physically verified")
    if entry.get("category") not in ("fixed_duty", "temperature_dependent_curve"): fail("invalid_request", "unsupported profile category")
    return profile

def _hex_to_rgb(value: str) -> list[int]:
    if not isinstance(value, str) or len(value) != 7 or not value.startswith("#"):
        fail("invalid_request", "invalid colour")
    try:
        v = int(value[1:], 16)
    except ValueError:
        fail("invalid_request", "invalid colour")
    return [(v >> 16) & 0xFF, (v >> 8) & 0xFF, v & 0xFF]

def _snapshot_params(params: dict) -> dict:
    """Keep only validated RGB effect fields, never audio-capture consent."""
    out = {k: params[k] for k in RGB_SNAPSHOT_KEYS if k in params}
    return out


def _save_rgb_applied_snapshot(params: dict) -> None:
    """Atomically remember the last explicitly applied RGB state (root 0600).

    The boot-time restore uses this snapshot to reapply lighting after a cold
    power loss; the RGB controller itself is volatile and has no NVRAM save.
    Only called after the qualified RGB backend acknowledged the Apply.
    """
    if os.geteuid() != 0:
        fail("not_root", "root required for RGB restore snapshot")
    parent = RGB_APPLIED_SNAPSHOT.parent
    st = os.lstat(parent)
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISDIR(st.st_mode) or st.st_uid != 0 or stat.S_IMODE(st.st_mode) != 0o700:
        fail("operation_failed", "unsafe RGB snapshot directory")
    clean = _snapshot_params(params)
    if not isinstance(clean.get("effect"), str) or not clean["effect"].strip():
        fail("operation_failed", "RGB snapshot missing effect")
    doc = {
        "schema": RGB_SNAPSHOT_SCHEMA,
        "saved_utc": datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="milliseconds").replace("+00:00", "Z"),
        "params": clean,
    }
    payload = (json.dumps(doc, sort_keys=True, separators=(",", ":")) + "\n").encode("utf-8")
    if len(payload) > 131072:
        fail("operation_failed", "RGB snapshot too large")
    tmp = parent / f"rgb-applied.{os.getpid()}.tmp"
    try:
        try:
            os.unlink(tmp)
        except FileNotFoundError:
            pass
        fd = os.open(str(tmp), os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
        try:
            view = memoryview(payload)
            while view:
                n = os.write(fd, view)
                if n <= 0:
                    raise OSError("short write")
                view = view[n:]
            os.fchown(fd, 0, 0)
            os.fchmod(fd, 0o600)
            os.fsync(fd)
        finally:
            os.close(fd)
        os.replace(tmp, RGB_APPLIED_SNAPSHOT)
    finally:
        try:
            os.unlink(tmp)
        except FileNotFoundError:
            pass


def _seed_rgb_bundle_if_missing() -> None:
    """Populate the tmpfs /run bundle from the root-owned package copy on demand.

    The qualified RGB backend binds itself to /run/xmg-rgb-native/protected;
    /run is wiped on reboot, so the package's root-owned seed helper restores
    it at boot and lazily before the first RGB operation.
    """
    if RGB_BUNDLE != DEFAULT_RGB_BUNDLE or (RGB_BUNDLE / "rgb_native_privileged_backend.py").is_file():
        return
    try:
        st = os.lstat(RGB_SEED_SCRIPT)
        if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode) or st.st_uid != 0:
            return
        if st.st_mode & 0o022:
            return
        subprocess.run(
            ["/usr/bin/python3", "-I", str(RGB_SEED_SCRIPT)],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=20.0,
            env={"PATH": "/usr/bin:/bin", "PYTHONDONTWRITEBYTECODE": "1"},
        )
    except Exception:
        pass

def _rgb_require_access() -> Path:
    if os.geteuid() != 0: fail("not_root", "root required")
    _seed_rgb_bundle_if_missing()
    backend = RGB_BUNDLE / "rgb_native_privileged_backend.py"
    if not backend.is_file(): fail("operation_failed", "privileged RGB bundle not deployed")
    if not RGB_AUTH_MARKER.is_file() or RGB_AUTH_MARKER.is_symlink(): fail("authorization_required", "owner RGB hardware session authorization marker missing")
    try:
        st = os.lstat(RGB_AUTH_MARKER)
        if st.st_uid != 0 or stat.S_IMODE(st.st_mode) != 0o600: fail("authorization_required", "invalid RGB authorization marker")
    except FileNotFoundError:
        fail("authorization_required", "owner RGB hardware session authorization marker missing")
    return backend

def _rgb_session(commands: list[dict]) -> dict:
    backend = _rgb_require_access()
    payload = "".join(json.dumps(c, separators=(",", ":")) + "\n" for c in commands + [{"command": "stop", "args": {}}])
    proc = subprocess.run(
        ["/usr/bin/python3", "-I", str(backend), "--authorized-hardware-session"],
        input=payload, text=True, capture_output=True, timeout=25.0,
        env={"PATH": "/usr/bin:/bin", "PYTHONDONTWRITEBYTECODE": "1"},
    )
    lines = [l for l in (proc.stdout or "").splitlines() if l.strip()]
    responses = []
    for line in lines:
        try:
            parsed = json.loads(line)
            if isinstance(parsed, dict):
                responses.append(parsed)
        except Exception:
            pass
    if not responses: fail("operation_failed", f"RGB backend returned no JSON (rc={proc.returncode})")

    def _reject(resp: dict, fallback: str) -> None:
        code = resp.get("code") or fallback
        detail = resp.get("detail")
        msg = f"RGB backend rejected operation: {code}"
        if isinstance(detail, str) and detail:
            msg += f": {detail}"
        fail("operation_failed", msg)

    # Stop can succeed after a hardware command failed. Check each reply in
    # order before reporting success or updating the root-owned snapshot.
    if len(responses) < len(commands):
        bad = next((r for r in responses if not r.get("ok", False)), None)
        if bad is not None:
            _reject(bad, "unknown")
        fail(
            "operation_failed",
            f"RGB backend returned incomplete responses ({len(responses)}/{len(commands) + 1}, rc={proc.returncode})",
        )
    for command, response in zip(commands, responses):
        if not response.get("ok", False):
            _reject(response, str(command.get("command") or "unknown"))
    stop_index = len(commands)
    if len(responses) <= stop_index or not responses[stop_index].get("ok", False):
        if len(responses) > stop_index:
            _reject(responses[stop_index], "stop")
        fail("operation_failed", f"RGB backend stop response missing (rc={proc.returncode})")
    if proc.returncode != 0:
        fail("operation_failed", f"RGB backend exited with rc={proc.returncode}")
    return {"responses": responses, "volatile": True, "physical_colour_readback": False, "confirmed": "command_acknowledged_no_readback"}

# Persistent Music row-stream backend (kept inside this root helper session only;
# stopped explicitly via music-stop and automatically closed when the helper
# session exits / GUI closes its stdin).
_MUSIC_BACKEND = None
_MUSIC_SESSION_ID = None
_MUSIC_BRIGHTNESS = None

def _music_cleanup(proc=None) -> None:
    global _MUSIC_BACKEND, _MUSIC_SESSION_ID, _MUSIC_BRIGHTNESS
    target = proc if proc is not None else _MUSIC_BACKEND
    if proc is None:
        _MUSIC_BACKEND = None
        _MUSIC_SESSION_ID = None
        _MUSIC_BRIGHTNESS = None
    if target is None:
        return
    try:
        if target.poll() is None and target.stdin is not None:
            try:
                target.stdin.write(json.dumps({"command": "stop", "args": {}}, separators=(",", ":")) + "\n")
                target.stdin.flush()
                if target.stdout is not None:
                    r, _, _ = select.select([target.stdout], [], [], 1.0)
                    if r:
                        target.stdout.readline()
            except Exception:
                pass
        try:
            target.stdin.close()
        except Exception:
            pass
        if target.poll() is None:
            target.terminate()
            try:
                target.wait(timeout=1.5)
            except Exception:
                target.kill()
                try: target.wait(timeout=1.0)
                except Exception: pass
    except Exception:
        pass

def _music_read_response(proc, timeout: float = 10.0) -> dict:
    if proc.stdout is None:
        fail("operation_failed", "RGB backend stdout unavailable")
    try:
        r, _, _ = select.select([proc.stdout], [], [], timeout)
        if not r:
            fail("operation_failed", "RGB backend response timeout")
        line = proc.stdout.readline()
    except HelperError:
        raise
    except Exception as exc:
        fail("operation_failed", f"RGB backend read failed: {type(exc).__name__}")
    if not line:
        rc = proc.poll()
        fail("operation_failed", f"RGB backend exited (rc={rc})")
    try:
        resp = json.loads(line)
    except Exception:
        fail("operation_failed", "RGB backend returned non-JSON")
    if not isinstance(resp, dict):
        fail("operation_failed", "RGB backend returned non-object JSON")
    if not resp.get("ok", False):
        fail("operation_failed", f"RGB backend rejected operation: {resp.get('code') or resp.get('detail') or 'unknown'}")
    return resp

def _music_send(proc, command: str, args: dict, timeout: float = 10.0) -> dict:
    if proc.poll() is not None:
        fail("operation_failed", f"RGB backend not running (rc={proc.returncode})")
    try:
        proc.stdin.write(json.dumps({"command": command, "args": args}, separators=(",", ":")) + "\n")
        proc.stdin.flush()
    except Exception as exc:
        fail("operation_failed", f"RGB backend write failed: {type(exc).__name__}")
    return _music_read_response(proc, timeout=timeout)

def _music_row_send(row_index: int, payload_hex: str, timeout: float = 10.0,
                    session_id: str | None = None) -> dict:
    proc = _MUSIC_BACKEND
    if proc is None or proc.poll() is not None:
        fail("operation_failed", "music backend not running")
    if session_id != _MUSIC_SESSION_ID:
        fail("stale_music_session", "music row for an inactive music session")
    return _music_send(proc, "music_row", {"row_index": row_index, "payload_hex": payload_hex}, timeout=timeout)

def op_music_start(params: dict) -> dict:
    _rgb_mode, _rgb_comp = _require_rgb_authorization()
    allowed = {"profile","effect","brightness_level","brightness_code","speed_level","speed_code","direction","music_colors","visualization","explicit_audio_capture_permission","session_id"}
    _require_types(params, allowed)
    session_id = params.get("session_id")
    if session_id is not None and (not isinstance(session_id, str) or not session_id or len(session_id) > 128):
        fail("invalid_request", "invalid music session_id")
    if params.get("explicit_audio_capture_permission") is not True:
        fail("invalid_request", "explicit audio capture permission required for Music")
    effect = params.get("effect")
    if not isinstance(effect, str) or effect.strip().lower() != "music":
        fail("invalid_request", "music-start requires effect=music")
    brightness = params.get("brightness_code")
    if brightness not in BRIGHTNESS: fail("invalid_request", "invalid brightness code")
    speed = params.get("speed_code")
    if speed not in SPEEDS: fail("invalid_request", "invalid speed code")
    colors = params.get("music_colors")
    if colors is not None:
        if not isinstance(colors, list) or len(colors) not in (2, 3): fail("invalid_request", "music_colors must have 2 or 3 entries")
        for c in colors: _hex_to_rgb(c)
    viz = params.get("visualization")
    if viz is not None and viz not in ("Spectrum", "Volume", "spectrum", "volume_meter"):
        fail("invalid_request", "invalid music visualization")
    backend = _rgb_require_access()
    _music_cleanup()
    global _MUSIC_BACKEND, _MUSIC_SESSION_ID, _MUSIC_BRIGHTNESS
    try:
        proc = subprocess.Popen(
            ["/usr/bin/python3", "-I", str(backend), "--authorized-hardware-session"],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
            text=True, bufsize=1,
            env={"PATH": "/usr/bin:/bin", "PYTHONDONTWRITEBYTECODE": "1"},
        )
    except Exception as exc:
        fail("operation_failed", f"cannot start RGB backend: {type(exc).__name__}")
    try:
        _music_send(proc, "hello", {}, timeout=5.0)
        # Re-establish the controller initialization on every Music start.
        # Suspend/hibernate resets the ITE controller's volatile init while
        # the backend is still alive; starting a fresh Music session must
        # therefore send the captured probe/init/brightness/commit sequence
        # before the Music effect frames.
        _music_send(proc, "initialize", {"brightness": brightness}, timeout=10.0)
        _music_send(proc, "apply_effect", {
            "effect": "music", "colors": [], "brightness": brightness,
            "speed_code": speed, "direction_or_mode": 0,
        }, timeout=10.0)
    except HelperError:
        _music_cleanup(proc)
        raise
    except Exception as exc:
        _music_cleanup(proc)
        fail("operation_failed", f"music backend start failed: {type(exc).__name__}")
    _MUSIC_BACKEND = proc
    _MUSIC_SESSION_ID = session_id
    _MUSIC_BRIGHTNESS = brightness
    # Deliberately keep the previous non-Music RGB applied snapshot. Music is
    # a host-streamed session; persisting base Music frames would restore a
    # dark keyboard at boot/resume when no row streamer is running.
    return {"visualization": viz, "volatile": True, "nvram_saved": False,
            "physical_colour_readback": False, "confirmed": "music_effect_active_row_streaming_required"}

def op_music_row(params: dict) -> dict:
    _require_types(params, {"row_index", "payload_hex", "session_id"})
    _require_rgb_authorization()
    session_id = params.get("session_id")
    if session_id is not None and (not isinstance(session_id, str) or not session_id or len(session_id) > 128):
        fail("invalid_request", "invalid music session_id")
    row = params.get("row_index")
    if type(row) is not int or not (0 <= row <= 5): fail("invalid_request", "row_index must be 0..5")
    hex_payload = params.get("payload_hex")
    if not isinstance(hex_payload, str) or len(hex_payload) != 128:
        fail("invalid_request", "payload_hex must be 128 hex characters")
    try:
        raw = bytes.fromhex(hex_payload)
    except ValueError:
        fail("invalid_request", "payload_hex is not valid hex")
    if len(raw) != 64 or raw[0] != 0:
        fail("invalid_request", "invalid 64-byte row payload")
    _music_row_send(row, hex_payload, session_id=session_id)
    return {"row_index": row, "bytes": 64, "volatile": True,
            "physical_colour_readback": False, "confirmed": "row_acknowledged"}

def op_music_keepalive(params: dict) -> dict:
    """Re-send the session brightness while Music rows are streaming.

    The ITE controller's built-in ~10 minute key-idle off can drop brightness
    to 0 during Music; the persistent Music backend owns the hidraw lock, so
    this refreshes brightness through that same session without touching the
    effect/rows, audio stream or root boot snapshot.
    """
    _require_types(params, {"session_id"})
    _require_rgb_authorization()
    session_id = params.get("session_id")
    if session_id is not None and (not isinstance(session_id, str) or not session_id or len(session_id) > 128):
        fail("invalid_request", "invalid music session_id")
    proc = _MUSIC_BACKEND
    if proc is None or proc.poll() is not None:
        fail("operation_failed", "music backend not running")
    if session_id != _MUSIC_SESSION_ID:
        fail("stale_music_session", "music keepalive for an inactive music session")
    brightness = _MUSIC_BRIGHTNESS
    if brightness not in BRIGHTNESS:
        fail("operation_failed", "music brightness unavailable")
    _music_send(proc, "send_brightness", {"brightness": brightness}, timeout=5.0)
    return {"brightness": brightness, "volatile": True,
            "physical_colour_readback": False, "confirmed": "brightness_refreshed"}

def op_music_stop(params: dict) -> dict:
    _require_types(params, {"session_id"})
    session_id = params.get("session_id")
    if session_id is not None and (not isinstance(session_id, str) or not session_id or len(session_id) > 128):
        fail("invalid_request", "invalid music session_id")
    proc = _MUSIC_BACKEND
    if proc is not None and proc.poll() is None and session_id != _MUSIC_SESSION_ID:
        return {"stopped": False, "ignored": "stale_music_session",
                "volatile": True, "physical_colour_readback": False}
    _music_cleanup()
    return {"stopped": True, "volatile": True, "physical_colour_readback": False}

DMI_REFERENCE = {
    "sys_vendor": "SchenkerTechnologiesGmbH",
    "product_name": "XMG FUSION (E24)",
    "product_sku": "XFU15E24",
    "board_vendor": "NB02",
    "board_name": "GM5IXxA",
    "bios_version": "N.1.07A08",
    "bios_date": "11/06/2024",
    "ec_firmware_release": "1.23",
}

def _dmi_actual() -> dict:
    out = {}
    for name in DMI_REFERENCE:
        p = Path("/sys/class/dmi/id") / name
        st = os.lstat(p)
        if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
            fail("operation_failed", "unsafe DMI fingerprint path")
        out[name] = p.read_text(encoding="utf-8").strip()
    return out


def _dmi_matches() -> tuple[bool, str]:
    try:
        actual = _dmi_actual()
    except FileNotFoundError:
        return False, "hardware fingerprint unavailable"
    bad = [f"{name}: {actual.get(name)!r} != {expected!r}"
           for name, expected in DMI_REFERENCE.items() if actual.get(name) != expected]
    return (not bad), "; ".join(bad)


def _check_fingerprint() -> None:
    """Exact reference gate for physically qualified EC fan/battery paths."""
    ok, detail = _dmi_matches()
    if not ok:
        fail("operation_failed", f"hardware fingerprint mismatch: {detail or 'unavailable'}")


def _boot_id() -> str:
    try:
        return Path("/proc/sys/kernel/random/boot_id").read_text(encoding="utf-8").strip()
    except OSError:
        fail("operation_failed", "boot id unavailable")


def _dmi_identity_sha() -> str:
    try:
        actual = _dmi_actual()
    except Exception:
        actual = {}
    return hashlib.sha256(json.dumps(actual, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def _parse_hid_descriptor(data: bytes) -> tuple:
    usage_page = None
    report_size = 0
    report_count = 0
    numbered = False
    feature, inp, output = [], [], []
    i = 0
    while i < len(data):
        b = data[i]
        if b == 0xFE:
            if i + 2 >= len(data):
                break
            i += 3 + data[i + 1]
            continue
        size = (0, 1, 2, 4)[b & 0x03]
        kind = (b >> 2) & 0x03
        tag = (b >> 4) & 0x0F
        if i + 1 + size > len(data):
            break
        val = int.from_bytes(data[i + 1:i + 1 + size], "little") if size else 0
        if kind == 1:
            if tag == 0x0:
                usage_page = val
            elif tag == 0x7:
                report_size = val
            elif tag == 0x8:
                if val != 0:
                    numbered = True
            elif tag == 0x9:
                report_count = val
        elif kind == 0:
            total = min(0xFFFF, (report_size * report_count) // 8)
            if tag == 0x8:
                inp.append(total)
            elif tag == 0x9:
                output.append(total)
            elif tag == 0xB:
                feature.append(total)
        i += 1 + size
    return usage_page, feature, inp, output, numbered


def _rgb_component_probe() -> dict:
    """Passive HID sysfs/descriptor probe; no hidraw open and no I/O."""
    hid_root = Path("/sys/bus/hid/devices")
    comps = []
    try:
        entries = sorted(hid_root.glob("*"))
    except OSError:
        entries = []
    for entry in entries:
        try:
            uevent = (entry / "uevent").read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        vid = pid = None
        for line in uevent.splitlines():
            if line.startswith("HID_ID="):
                parts = line.split("=", 1)[1].strip().split(":")
                if len(parts) == 3:
                    try:
                        vid, pid = int(parts[1], 16), int(parts[2], 16)
                    except ValueError:
                        pass
        if vid != 0x048D or pid != 0x600B:
            continue
        try:
            raw = (entry / "report_descriptor").read_bytes()
        except OSError:
            raw = b""
        usage_page, feature, inp, output, numbered = _parse_hid_descriptor(raw)
        hidraw_dir = entry / "hidraw"
        hidraw_names = sorted(p.name for p in hidraw_dir.glob("hidraw*")) if hidraw_dir.is_dir() else []
        compatible = bool(
            usage_page == 0xFF03 and not numbered
            and feature == [8] and inp == [64] and output == [64]
            and hidraw_names
        )
        cid = ("ite8291:048d:600b:"
               + hashlib.sha256(raw + b"|ff03|8|64|64|unnumbered").hexdigest()[:24])
        comps.append({
            "hid_id": entry.name,
            "hidraw": hidraw_names[0] if hidraw_names else None,
            "usb_id": "048d:600b",
            "usage_page": f"0x{usage_page:04x}" if usage_page is not None else None,
            "feature_bytes": feature,
            "input_bytes": inp,
            "output_bytes": output,
            "numbered_reports": numbered,
            "compatible": compatible,
            "component_id": cid if compatible else None,
        })
    compatible_comps = [c for c in comps if c.get("compatible")]
    return {
        "present": bool(comps),
        "compatible": len(compatible_comps) == 1,
        "components": comps,
        "component_id": compatible_comps[0]["component_id"] if len(compatible_comps) == 1 else None,
        "reason": ("ok" if len(compatible_comps) == 1 else
                   ("no_controller" if not comps else
                    ("ambiguous_controllers" if len(compatible_comps) > 1 else "hid_protocol_mismatch"))),
    }

def _experimental_consents_load() -> dict:
    try:
        st = os.lstat(EXPERIMENTAL_CONSENTS)
    except FileNotFoundError:
        return {"schema": "lcc-experimental-consents-v1", "features": {}}
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode) or st.st_uid != 0 or stat.S_IMODE(st.st_mode) != 0o600:
        fail("operation_failed", "unsafe experimental consent state")
    try:
        obj = json.loads(EXPERIMENTAL_CONSENTS.read_text(encoding="utf-8"))
    except Exception as exc:
        fail("operation_failed", f"experimental consent state unreadable: {type(exc).__name__}")
    if not isinstance(obj, dict) or obj.get("schema") != "lcc-experimental-consents-v1" or not isinstance(obj.get("features"), dict):
        fail("operation_failed", "experimental consent state invalid")
    return obj


def _experimental_consents_save(obj: dict) -> None:
    if os.geteuid() != 0:
        fail("not_root", "root required")
    if EXPERIMENTAL_DIR.exists() or EXPERIMENTAL_DIR.is_symlink():
        st = os.lstat(EXPERIMENTAL_DIR)
        if stat.S_ISLNK(st.st_mode) or not stat.S_ISDIR(st.st_mode) or st.st_uid != 0 or stat.S_IMODE(st.st_mode) != 0o700:
            fail("operation_failed", "unsafe experimental state directory")
    else:
        EXPERIMENTAL_DIR.mkdir(mode=0o700)
        os.chown(EXPERIMENTAL_DIR, 0, 0)
        os.chmod(EXPERIMENTAL_DIR, 0o700)
    payload = (json.dumps(obj, sort_keys=True, separators=(",", ":")) + "\n").encode()
    tmp = EXPERIMENTAL_DIR / f"experimental-consents.{os.getpid()}.tmp"
    try:
        try: os.unlink(tmp)
        except FileNotFoundError: pass
        fd = os.open(str(tmp), os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
        try:
            os.write(fd, payload); os.fchown(fd, 0, 0); os.fchmod(fd, 0o600); os.fsync(fd)
        finally:
            os.close(fd)
        os.replace(tmp, EXPERIMENTAL_CONSENTS)
    finally:
        try: os.unlink(tmp)
        except FileNotFoundError: pass


def _experimental_grant_state(feature: str, component_id: str) -> str | None:
    """Return grant state only if bound to current boot/DMI/component."""
    try:
        obj = _experimental_consents_load()
    except Exception:
        return None
    entry = obj.get("features", {}).get(feature)
    if not isinstance(entry, dict):
        return None
    if not (
        entry.get("component_id") == component_id
        and entry.get("dmi_sha256") == _dmi_identity_sha()
        and entry.get("boot_id") == _boot_id()
        and entry.get("explicit_user_consent") is True
    ):
        return None
    state = entry.get("state")
    return state if isinstance(state, str) else None


def _experimental_grant_valid(feature: str, component_id: str) -> bool:
    """Regular experimental RGB operations require a visually confirmed
    same-boot grant; pending or failed/revoked tests are never sufficient."""
    state = _experimental_grant_state(feature, component_id)
    if state != "confirmed":
        return False
    return True


def _require_rgb_authorization() -> tuple[str, dict | None]:
    """Verified reference DMI -> full RGB; otherwise strict component probe
    PLUS same-boot root experimental consent bound to component/DMI/boot id."""
    ok, _detail = _dmi_matches()
    if ok:
        return "verified", None
    comp = _rgb_component_probe()
    if not comp.get("compatible"):
        fail("unsupported_rgb_component", f"compatible ITE 048d:600b HID protocol not confirmed: {comp.get('reason')}")
    cid = str(comp["component_id"])
    if not _experimental_grant_valid("keyboard_rgb", cid):
        state = _experimental_grant_state("keyboard_rgb", cid)
        if state == "pending":
            fail("experimental_visual_confirmation_required",
                 "experimental RGB test is pending visual confirmation; regular RGB writes are locked")
        fail("experimental_consent_required",
             "experimental RGB control requires explicit same-boot consent and component-bound root confirmation")
    return "experimental", comp


def op_rgb_compat_test(params: dict) -> dict:
    _require_types(params, {"explicit_experimental_consent"})
    if params.get("explicit_experimental_consent") is not True:
        fail("invalid_request", "explicit experimental consent required")
    ok, _detail = _dmi_matches()
    if ok:
        fail("invalid_request", "reference hardware is verified; no experimental RGB test required")
    comp = _rgb_component_probe()
    if not comp.get("compatible"):
        fail("unsupported_rgb_component", f"compatible ITE 048d:600b HID protocol not confirmed: {comp.get('reason')}")
    cid = str(comp["component_id"])
    obj = _experimental_consents_load()
    obj["features"]["keyboard_rgb"] = {
        "component_id": cid,
        "dmi_sha256": _dmi_identity_sha(),
        "boot_id": _boot_id(),
        "explicit_user_consent": True,
        "state": "pending",
        "test_sent": False,
        "test_acknowledged": False,
        "tested_visual_confirmed": False,
        "granted_utc": datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="milliseconds").replace("+00:00", "Z"),
    }
    _experimental_consents_save(obj)
    try:
        res = _rgb_session([
            {"command": "hello", "args": {}},
            {"command": "apply_effect", "args": {
                "effect": "single", "colors": [[51, 102, 255]], "brightness": 36,
                "speed_code": 3, "direction_or_mode": 0}},
        ])
    except Exception:
        # A failed/exception static test must never leave a usable grant.
        try:
            obj = _experimental_consents_load()
            obj["features"].pop("keyboard_rgb", None)
            _experimental_consents_save(obj)
        except Exception:
            pass
        raise
    obj = _experimental_consents_load()
    entry = obj["features"].get("keyboard_rgb")
    if not isinstance(entry, dict) or entry.get("component_id") != cid or entry.get("boot_id") != _boot_id():
        raise HelperError("operation_failed", "experimental grant changed during RGB test")
    entry["test_sent"] = True
    entry["test_acknowledged"] = True
    _experimental_consents_save(obj)
    return {"component_id": cid, "test": "single_static_3366ff_brightness36",
            "visual_confirmation_required": True, "grant_state": "pending", "rgb": res}


def op_experimental_test_confirm(params: dict) -> dict:
    _require_types(params, {"visual_ok"})
    if type(params.get("visual_ok")) is not bool:
        fail("invalid_request", "visual_ok must be boolean")
    obj = _experimental_consents_load()
    entry = obj.get("features", {}).get("keyboard_rgb")
    if not isinstance(entry, dict):
        fail("operation_failed", "no pending experimental RGB test")
    if _boot_id() != entry.get("boot_id") or _dmi_identity_sha() != entry.get("dmi_sha256"):
        obj["features"].pop("keyboard_rgb", None); _experimental_consents_save(obj)
        fail("operation_failed", "experimental grant identity/boot mismatch")
    comp = _rgb_component_probe()
    if not comp.get("compatible") or comp.get("component_id") != entry.get("component_id"):
        obj["features"].pop("keyboard_rgb", None); _experimental_consents_save(obj)
        fail("operation_failed", "experimental RGB component changed")
    if entry.get("state") != "pending" or not entry.get("test_sent") or not entry.get("test_acknowledged"):
        fail("operation_failed", "no successfully acknowledged pending RGB test for this component")
    if params["visual_ok"] is False:
        obj["features"].pop("keyboard_rgb", None)
        _experimental_consents_save(obj)
        return {"ok": True, "visual_confirmed": False, "experimental_grant": "revoked",
                "grant_state": "failed"}
    entry["state"] = "confirmed"
    entry["tested_visual_confirmed"] = True
    _experimental_consents_save(obj)
    return {"ok": True, "visual_confirmed": True, "experimental_grant": "same_boot_only",
            "grant_state": "confirmed",
            "scope": "keyboard_rgb_confirmed_for_current_boot_not_official_qualification"}


def op_experimental_revoke(params: dict) -> dict:
    _require_types(params, {"feature"})
    feat = params.get("feature")
    if feat not in (None, "keyboard_rgb"):
        fail("invalid_request", "unsupported experimental feature")
    try:
        obj = _experimental_consents_load()
    except HelperError:
        obj = {"schema": "lcc-experimental-consents-v1", "features": {}}
    if feat is None:
        obj["features"] = {}
    else:
        obj["features"].pop(feat, None)
    _experimental_consents_save(obj)
    return {"ok": True, "revoked": feat or "all"}

def op_status(params: dict) -> dict:
    _require_types(params, set())
    out: dict = {}
    try: out["fan_status"] = fan_call({"cmd": "status"})
    except Exception as exc: out["fan_status_error"] = f"{type(exc).__name__}: {exc}"
    try: out["battery_status"] = battery_call({"cmd": "battery-status"})
    except Exception as exc: out["battery_status_error"] = f"{type(exc).__name__}: {exc}"
    try: out["hibernate"] = hibernate_status()
    except Exception as exc: out["hibernate_error"] = f"{type(exc).__name__}: {exc}"
    try: out["turbo"] = turbo_observe()
    except Exception as exc: out["turbo_error"] = f"{type(exc).__name__}: {exc}"
    out["rgb"] = {
        "bundle_deployed": (RGB_BUNDLE / "rgb_native_privileged_backend.py").is_file(),
        "owner_authorization_marker": RGB_AUTH_MARKER.is_file(),
        "summary": "qualified RGB bundle" if (RGB_BUNDLE / "rgb_native_privileged_backend.py").is_file() else "not deployed",
    }
    return out

def op_hibernate_status(params: dict) -> dict:
    _require_types(params, set())
    return hibernate_status()

def op_hibernate_setup(params: dict) -> dict:
    _require_types(params, {"target_path", "size_bytes", "confirm"})
    target = params.get("target_path")
    size = params.get("size_bytes")
    confirm = params.get("confirm")
    if target != "/swap.hibernate":
        fail("invalid_request", "hibernate target_path must be /swap.hibernate")
    if type(size) is not int or size <= 0 or size % (1024 ** 3) != 0:
        fail("invalid_request", "invalid hibernate swap size")
    if not isinstance(confirm, str) or len(confirm) > 200:
        fail("invalid_request", "explicit confirmation token required")
    sys.dont_write_bytecode = True
    if str(LIBDIR) not in sys.path:
        sys.path.insert(0, str(LIBDIR))
    try:
        import xmg_hibernate_setup  # type: ignore
    except Exception as exc:
        fail("operation_failed", f"hibernate setup module unavailable: {type(exc).__name__}")
    try:
        res = xmg_hibernate_setup.apply_setup(target_path=target, size_bytes=size, confirm=confirm)
    except Exception as exc:
        fail("operation_failed", f"hibernate setup failed: {type(exc).__name__}")
    if not isinstance(res, dict):
        fail("operation_failed", "invalid hibernate setup response")
    if not res.get("ok"):
        detail = res.get("reason") or res.get("error") or "hibernate setup rejected"
        fail("operation_failed", str(detail))
    return res

def op_hibernate_rollback(params: dict) -> dict:
    _require_types(params, {"confirm"})
    confirm = params.get("confirm")
    if not isinstance(confirm, str) or not confirm or len(confirm) > 200:
        fail("invalid_request", "explicit rollback confirmation token required")
    sys.dont_write_bytecode = True
    if str(LIBDIR) not in sys.path:
        sys.path.insert(0, str(LIBDIR))
    try:
        import xmg_hibernate_setup  # type: ignore
    except Exception as exc:
        fail("operation_failed", f"hibernate rollback module unavailable: {type(exc).__name__}")
    try:
        res = xmg_hibernate_setup.rollback_setup(confirm=confirm)
    except Exception as exc:
        fail("operation_failed", f"hibernate rollback failed: {type(exc).__name__}")
    if not isinstance(res, dict):
        fail("operation_failed", "invalid hibernate rollback response")
    if not res.get("ok"):
        detail = res.get("reason") or res.get("error") or "hibernate rollback rejected"
        fail("operation_failed", str(detail))
    return res

def _validate_custom_fan_table(raw: bytes) -> None:
    """Enforce the mandatory LCC curve endpoint in the privileged helper.

    Mirrors GUI/profile-store/kernel limits: CPU end <=90 C, GPU end <=85 C,
    both channels end at 100%, anchor 25%, monotonic points with >=2 C gap.
    """
    if len(raw) != 96 or raw == b"\x00" * 96:
        fail("invalid_request", "invalid custom fan table")
    for base, max_end, name in ((0x00, 90, "cpu"), (0x30, 85, "gpu")):
        up = list(raw[base:base + 16])
        down = list(raw[base + 0x10:base + 0x20])
        duty = list(raw[base + 0x20:base + 0x30])
        if down[0] != 0 or up[15] != 255:
            fail("invalid_request", f"invalid custom {name} curve layout")
        active_last = 0
        for i in range(1, 16):
            if up[i - 1] == 255:
                break
            active_last = i
        if not (1 <= active_last < 15):
            fail("invalid_request", f"invalid custom {name} curve active rows")
        if any(v != 255 for v in up[active_last:]) or any(v != 255 for v in down[active_last + 1:]):
            fail("invalid_request", f"invalid custom {name} curve sentinels")
        entries = up[:active_last]
        for i, entry in enumerate(entries):
            if entry == 0 or entry > 100:
                fail("invalid_request", f"invalid custom {name} curve temperature")
            if i > 0 and entry < entries[i - 1] + 2:
                fail("invalid_request", f"invalid custom {name} curve temperature order")
        for i in range(1, active_last + 1):
            if down[i] == 255 or down[i] > 100 or down[i] > up[i - 1]:
                fail("invalid_request", f"invalid custom {name} curve exit temperature")
        for i in range(2, active_last + 1):
            if down[i] < down[i - 1]:
                fail("invalid_request", f"invalid custom {name} curve exit temperature order")
        pct = []
        for v in duty:
            if v & 1:
                fail("invalid_request", f"invalid custom {name} curve duty encoding")
            p = v // 2
            if p < 25 or p > 100:
                fail("invalid_request", f"invalid custom {name} curve duty range")
            pct.append(p)
        if any(pct[i] < pct[i - 1] for i in range(1, active_last + 1)):
            fail("invalid_request", f"invalid custom {name} curve duty order")
        if any(p != 100 for p in pct[active_last + 1:]):
            fail("invalid_request", f"invalid custom {name} sentinel duty")
        if pct[0] != 25:
            fail("invalid_request", f"invalid custom {name} anchor duty")
        if pct[active_last] != 100:
            fail("invalid_request", f"custom {name} curve last point must be 100%")
        if entries[active_last - 1] > max_end:
            fail("invalid_request", f"custom {name} endpoint temperature exceeds {max_end} C")

def op_fan_apply(params: dict) -> dict:
    _check_fingerprint()
    _require_types(params, {"profile", "custom_table_hex", "linked_power_profile"})
    profile = params.get("profile")
    custom_hex = params.get("custom_table_hex")
    linked = params.get("linked_power_profile")
    if linked is not None and linked not in ("power-saver", "balanced", "performance"):
        fail("invalid_request", "linked_power_profile must be power-saver, balanced or performance")
    if isinstance(profile, str) and profile == "custom_lcc_curve":
        if not isinstance(custom_hex, str) or len(custom_hex) != 192:
            fail("invalid_request", "custom fan curve requires 96-byte table hex")
        try:
            raw = bytes.fromhex(custom_hex)
        except ValueError:
            fail("invalid_request", "invalid custom fan table hex")
        _validate_custom_fan_table(raw)
        req = {"cmd": "apply", "profile": profile, "custom_table_hex": custom_hex.lower()}
    else:
        if custom_hex is not None:
            fail("invalid_request", "custom_table_hex only allowed for custom_lcc_curve")
        profile = _validate_profile_id(profile)
        req = {"cmd": "apply", "profile": profile}
    if linked is not None:
        req["linked_power_profile"] = linked
    res = fan_call(req)
    if not res.get("ok", False): fail("operation_failed", str(res.get("error") or "fan apply rejected"))
    return res

def op_fan_boost_set(params: dict) -> dict:
    _check_fingerprint()
    _require_types(params, {"enabled"})
    enabled = params.get("enabled")
    if type(enabled) is not bool:
        fail("invalid_request", "enabled must be boolean")
    res = fan_call({"cmd": "fan-boost-set", "enabled": enabled})
    if not res.get("ok", False):
        fail("operation_failed", str(res.get("error") or "fan boost rejected"))
    return res

def op_fan_restore(params: dict) -> dict:
    _check_fingerprint()
    _require_types(params, set())
    res = fan_call({"cmd": "restore"})
    if not res.get("ok", False): fail("operation_failed", str(res.get("error") or "fan restore rejected"))
    return res

def op_fan_resume_reapply(params: dict) -> dict:
    _check_fingerprint()
    _require_types(params, {"enabled"})
    enabled = params.get("enabled")
    if type(enabled) is not bool:
        fail("invalid_request", "enabled must be boolean")
    res = fan_call({"cmd": "resume-reapply-enable" if enabled else "resume-reapply-disable"})
    if not res.get("ok", False):
        fail("operation_failed", str(res.get("error") or "fan resume reapply rejected"))
    return res

def op_fan_boot_restore(params: dict) -> dict:
    _check_fingerprint()
    _require_types(params, {"enabled"})
    enabled = params.get("enabled")
    if type(enabled) is not bool:
        fail("invalid_request", "enabled must be boolean")
    res = fan_call({"cmd": "boot-restore-enable" if enabled else "boot-restore-disable"})
    if not res.get("ok", False):
        fail("operation_failed", str(res.get("error") or "fan boot restore rejected"))
    return res

def op_battery_set_profile(params: dict) -> dict:
    _check_fingerprint()
    _require_types(params, {"profile"})
    profile = params.get("profile")
    if profile not in PROFILES: fail("invalid_request", "profile must be high_capacity, balanced or eco")
    res = battery_call({"cmd": "battery-set-profile", "profile": profile})
    if not res.get("ok", False): fail("operation_failed", str(res.get("error") or "battery profile rejected"))
    return res

def op_battery_restore_default(params: dict) -> dict:
    _check_fingerprint()
    _require_types(params, set())
    res = battery_call({"cmd": "battery-restore-default"})
    if not res.get("ok", False): fail("operation_failed", str(res.get("error") or "battery restore rejected"))
    return res

def op_battery_persistence(params: dict) -> dict:
    _check_fingerprint()
    _require_types(params, {"persist_after_boot", "reapply_after_resume"})
    req: dict = {"cmd": "battery-persistence"}
    for key in ("persist_after_boot", "reapply_after_resume"):
        if key in params:
            if type(params[key]) is not bool: fail("invalid_request", f"{key} must be boolean")
            req[key] = params[key]
    if len(req) == 1: fail("invalid_request", "at least one persistence flag required")
    res = battery_call(req)
    if not res.get("ok", False): fail("operation_failed", str(res.get("error") or "battery persistence rejected"))
    return res

def op_turbo_set(params: dict) -> dict:
    _require_types(params, {"enabled"})
    enabled = params.get("enabled")
    if type(enabled) is not bool: fail("invalid_request", "enabled must be boolean")
    ctl = turbo_controller()
    try:
        res = ctl.set_enabled(enabled, actor="lcc-gui")
    except Exception as exc:
        fail("operation_failed", f"{type(exc).__name__}: {exc}")
    return {"result": res, "observed": ctl.observe()}

def op_rgb_brightness(params: dict) -> dict:
    """Send one verified standalone brightness frame (no effect/profile write).

    Used only to recover the saved brightness after the ITE controller's
    built-in ten-minute idle-off. It never changes or rewrites the root boot
    snapshot and accepts only the five protocol brightness values.
    """
    _rgb_mode, _rgb_comp = _require_rgb_authorization()
    _require_types(params, {"brightness_code"})
    if set(params) != {"brightness_code"}:
        fail("invalid_request", "brightness_code required")
    brightness = params.get("brightness_code")
    if type(brightness) is not int or brightness not in BRIGHTNESS:
        fail("invalid_request", "invalid brightness code")
    if brightness == 0:
        fail("invalid_request", "brightness wake requires a non-zero brightness")
    return _rgb_session([
        {"command": "hello", "args": {}},
        {"command": "send_brightness", "args": {"brightness": brightness}},
    ])

def op_rgb_apply(params: dict) -> dict:
    _rgb_mode, _rgb_comp = _require_rgb_authorization()
    allowed = {"profile","effect","power","brightness_level","brightness_code","speed_level","speed_code","direction","wave_direction_byte6","mode_byte","global_color","music_colors","gaming_colors","reactive_slots","usermode_slot_count","usermode_slots","physical_mapping_version","visualization","explicit_audio_capture_permission","music_restore_session_id","preserve_applied_snapshot","restore_reinitialize"}
    _require_types(params, allowed)
    preserve_snapshot = params.get("preserve_applied_snapshot", False)
    if type(preserve_snapshot) is not bool:
        fail("invalid_request", "preserve_applied_snapshot must be boolean")
    restore_reinitialize = params.get("restore_reinitialize", False)
    if type(restore_reinitialize) is not bool:
        fail("invalid_request", "restore_reinitialize must be boolean")
    restore_sid = params.get("music_restore_session_id")
    if restore_sid is not None:
        if not isinstance(restore_sid, str) or not restore_sid or len(restore_sid) > 128:
            fail("invalid_request", "invalid music_restore_session_id")
        active = _MUSIC_BACKEND
        if active is not None and active.poll() is None and restore_sid != _MUSIC_SESSION_ID:
            fail("stale_music_session", "a newer music session is active; restore refused")
    effect = params.get("effect")
    if not isinstance(effect, str): fail("invalid_request", "effect required")
    effect = effect.strip().lower()
    if effect == "usermode": effect = "usermode"
    if params.get("explicit_audio_capture_permission") is True: fail("invalid_request", "audio capture is never granted by this helper")
    if params.get("power") is False:
        res = _rgb_session([{"command": "hello", "args": {}}, {"command": "turn_off", "args": {}}])
        if _rgb_mode == "verified" and not preserve_snapshot and effect != "music":
            try:
                _save_rgb_applied_snapshot(_snapshot_params(params))
            except Exception as exc:
                sys.stderr.write(f"lcc-helper: RGB snapshot save failed: {type(exc).__name__}: {exc}\n")
        return res
    if effect not in ALLOWED_EFFECTS: fail("invalid_request", "effect not allowlisted or requires explicit audio permission")
    brightness = params.get("brightness_code")
    if brightness not in BRIGHTNESS: fail("invalid_request", "invalid brightness code")
    speed = params.get("speed_code")
    if speed not in SPEEDS: fail("invalid_request", "invalid speed code")
    commands: list[dict] = [{"command": "hello", "args": {}}]
    # Boot/resume restore and explicit manual Apply re-establish the controller
    # with the already-qualified Windows/GCU startup sequence before applying
    # the effect/UserMode state. This is required after USB reset/power loss
    # (suspend/hibernate/reboot); temporary inactivity off/restore stays on the
    # short preserve-snapshot path without a full reinit.
    if restore_reinitialize or not preserve_snapshot:
        commands.append({"command": "initialize", "args": {"brightness": brightness}})
    if effect == "usermode":
        slots = params.get("usermode_slots")
        if not isinstance(slots, list) or len(slots) != 126: fail("invalid_request", "usermode_slots must have 126 entries")
        colours: dict[str, list[int]] = {}
        for slot in slots:
            if slot is None: continue
            if not isinstance(slot, dict): fail("invalid_request", "invalid usermode slot")
            hw = slot.get("hardware_id")
            if type(hw) is not int or not (0 <= hw < 126): fail("invalid_request", "invalid hardware id")
            colours[str(hw)] = _hex_to_rgb(slot.get("color"))
        commands.append({"command": "apply_usermode", "args": {"colors": colours, "brightness": brightness, "apply_usermode_lut": True}})
    elif effect == "music":
        # Base Music effect frames only. Audio-reactive row streaming is a
        # separate explicit session (music-start) and is never auto-started
        # by the boot restore.
        commands.append({"command": "apply_effect", "args": {
            "effect": "music", "colors": [], "brightness": brightness,
            "speed_code": speed, "direction_or_mode": 0}})
    else:
        if effect == "single":
            colours = [_hex_to_rgb(params.get("global_color"))]
        elif effect in ("breathing","wave","reactive","ripple","raindrop","marquee","spark","aurora"):
            slots = params.get("reactive_slots")
            if not isinstance(slots, list) or len(slots) != 7: fail("invalid_request", "reactive_slots must have 7 entries")
            colours = [_hex_to_rgb(c) for c in slots]
        elif effect == "gaming":
            gc = params.get("gaming_colors")
            if not isinstance(gc, list) or len(gc) != 4: fail("invalid_request", "gaming_colors must have 4 entries")
            colours = [_hex_to_rgb(c) for c in gc]
        else:
            colours = []
        argo = {"effect": effect, "colors": colours, "brightness": brightness, "speed_code": speed}
        if effect == "wave": argo["direction_or_mode"] = params.get("wave_direction_byte6")
        elif effect in ("reactive","ripple","spark","aurora"):
            mode = params.get("mode_byte")
            if mode not in (0, 1): fail("invalid_request", "mode byte must be 0 or 1")
            argo["direction_or_mode"] = mode
        else:
            argo["direction_or_mode"] = 0
        commands.append({"command": "apply_effect", "args": argo})
    res = _rgb_session(commands)
    # Music is host-streamed and has no meaningful boot restore; never let a
    # Music apply replace the last applied non-Music boot snapshot.
    if _rgb_mode == "verified" and not preserve_snapshot and effect != "music":
        try:
            _save_rgb_applied_snapshot(_snapshot_params(params))
        except Exception as exc:
            sys.stderr.write(f"lcc-helper: RGB snapshot save failed: {type(exc).__name__}: {exc}\n")
    return res

OPS = {
    "status": op_status,
    "hibernate-status": op_hibernate_status,
    "hibernate-setup": op_hibernate_setup,
    "hibernate-rollback": op_hibernate_rollback,
    "fan-apply": op_fan_apply,
    "fan-restore": op_fan_restore,
    "fan-resume-reapply": op_fan_resume_reapply,
    "fan-boot-restore": op_fan_boot_restore,
    "fan-boost-set": op_fan_boost_set,
    "battery-set-profile": op_battery_set_profile,
    "battery-restore-default": op_battery_restore_default,
    "battery-persistence": op_battery_persistence,
    "turbo-set": op_turbo_set,
    "rgb-apply": op_rgb_apply,
    "rgb-brightness": op_rgb_brightness,
    "music-start": op_music_start,
    "music-row": op_music_row,
    "music-keepalive": op_music_keepalive,
    "music-stop": op_music_stop,
    "rgb-compat-test": op_rgb_compat_test,
    "experimental-test-confirm": op_experimental_test_confirm,
    "experimental-revoke": op_experimental_revoke,
}

MUSIC_SESSION_OPS = frozenset({"music-start", "music-row", "music-keepalive", "music-stop"})

def handle_request(raw: str, allowed_ops: frozenset[str] | None = None) -> dict:
    """Process one allowlisted JSON request line and return a response object."""
    if not raw or len(raw.encode("utf-8", "replace")) > MAX_INPUT:
        return {"ok": False, "code": "invalid_request", "detail": "request missing or too large"}
    try:
        req = json.loads(raw)
        if not isinstance(req, dict):
            fail("invalid_request", "JSON object required")
        command = req.get("command")
        params = req.get("params", {})
        if (not isinstance(command, str) or command not in OPS or
                (allowed_ops is not None and command not in allowed_ops)):
            fail("invalid_request", "command not allowlisted")
        if not isinstance(params, dict):
            fail("invalid_request", "params object required")
        result = OPS[command](params)
        if command in {"fan-apply", "fan-restore", "fan-resume-reapply", "fan-boot-restore", "fan-boost-set", "battery-set-profile", "battery-restore-default", "battery-persistence", "turbo-set", "rgb-apply"} and not params.get("preserve_applied_snapshot", False):
            try:
                result["post_status"] = op_status({})
            except Exception as exc:
                result["post_status_error"] = f"{type(exc).__name__}"
        return {"ok": True, "command": command, "result": result}
    except HelperError as exc:
        return {"ok": False, "code": exc.code, "detail": exc.detail}
    except Exception as exc:
        return {"ok": False, "code": "operation_failed", "detail": f"{type(exc).__name__}"}

def _read_line_fd(max_bytes: int, timeout_s: float) -> bytes | None:
    """Read one newline-terminated line from fd 0 with idle timeout (returns b'' on EOF)."""
    import select
    import time
    buf = bytearray()
    deadline = time.monotonic() + timeout_s
    while True:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            return None
        r, _, _ = select.select([0], [], [], remaining)
        if not r:
            return None
        ch = os.read(0, 1)
        if not ch:
            return bytes(buf) if buf else b""
        if ch == b"\n":
            return bytes(buf)
        buf.extend(ch)
        if len(buf) > max_bytes:
            return bytes(buf[: max_bytes + 1])

def run_session(music_only: bool = False) -> int:
    """Root helper session; idle timeout mirrors sudo timestamp.

    The narrow --music-session mode is spawned by the root lifecycle service
    and only accepts the three Music stream commands, never fan/battery/RGB
    profile writes.
    """
    if os.geteuid() != 0:
        _emit({"ok": False, "code": "not_root", "detail": "helper must run as root"})
        return 1
    idle_timeout = 900.0
    allowed = MUSIC_SESSION_OPS if music_only else None
    label = "music session" if music_only else "session"
    sys.stderr.write(f"lcc-helper {label} ready (allowlisted commands only; idle timeout 900s)\n")
    sys.stderr.flush()
    try:
        while True:
            line = _read_line_fd(MAX_INPUT, idle_timeout)
            if line is None:
                break
            if line == b"":
                break
            if len(line) > MAX_INPUT:
                _emit({"ok": False, "code": "invalid_request", "detail": "request too large"})
                continue
            raw = line.decode("utf-8", "replace").strip()
            if not raw:
                continue
            _emit(handle_request(raw, allowed))
    finally:
        _music_cleanup()
    return 0

def main() -> int:
    if "--music-session" in sys.argv[1:]:
        return run_session(music_only=True)
    if "--session" in sys.argv[1:]:
        return run_session()
    if os.geteuid() != 0:
        _emit({"ok": False, "code": "not_root", "detail": "helper must run as root"})
        return 1
    raw = sys.stdin.readline(MAX_INPUT + 1)
    resp = handle_request(raw)
    _emit(resp)
    if resp.get("ok"):
        return 0
    return 2 if resp.get("code") == "invalid_request" else 3

if __name__ == "__main__":
    raise SystemExit(main())
