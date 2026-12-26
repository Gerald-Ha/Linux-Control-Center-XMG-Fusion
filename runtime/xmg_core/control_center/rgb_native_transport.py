# SPDX-License-Identifier: GPL-2.0-or-later
# Copyright (c) 2026 Gerald Hasani

"""Native Linux transport abstractions for ITE 8291 RGB.

Two distinct transports are modeled:
* injected/mock device for offline tests and GUI development;
* Linux hidraw device implementing 9-byte Feature buffers and 65-byte Output
  buffers (USB wire payloads remain 8 and 64 bytes respectively).

No hardware access occurs unless hardware_execution_authorized=True is passed
explicitly.  Device lookup is by actual sysfs identity (048d:600b, usage page
0xFF03, 8-byte feature, 64-byte input/output, no numbered reports), never by a
permanently hardcoded /dev/hidrawN path.
"""
from __future__ import annotations

import errno
import fcntl
import os
import re
import signal
import stat
import threading
import time
from pathlib import Path
from typing import Any, Protocol

from xmg_core.hid_sysfs import scan_ite_devices
from xmg_core.ite_transport import HIDIOCGFEATURE, HIDIOCSFEATURE, preflight
from xmg_core.control_center import rgb_native_protocol as proto
from xmg_core.control_center.rgb_reference import (
    RgbDeviceIdentity, RgbError, RgbProtocolError, RgbOwnershipGuard,
    shared_guard_for, validate_identity,
)


class NativeRgbTransportError(RgbProtocolError):
    code = "rgb_native_transport_error"


class NativeRgbAuthorizationError(NativeRgbTransportError):
    code = "rgb_native_hardware_write_not_authorized"


class NativeRgbTimeoutError(NativeRgbTransportError):
    code = "rgb_native_io_timeout"


class NativeRgbBusyError(NativeRgbTransportError):
    code = "rgb_native_device_busy"


class NativeRgbDeviceError(NativeRgbTransportError):
    code = "rgb_native_device_identity_error"


class NativeRgbTransport(Protocol):
    def device_identity(self) -> RgbDeviceIdentity: ...
    def exchange_feature(self, payload: bytes) -> bytes: ...
    def write_feature(self, payload: bytes) -> None: ...
    def write_output(self, payload: bytes) -> None: ...


class MockNativeRgbTransport:
    """Offline transport recording full feature and interrupt-OUT transactions."""

    def __init__(self, identity: RgbDeviceIdentity | None = None,
                 *, probe_response: bytes = proto.FIRMWARE_PROBE_RESPONSE,
                 responses: list[bytes | Exception | None] | None = None,
                 fail_on_feature: int | None = None,
                 fail_on_output: int | None = None) -> None:
        from xmg_core.control_center.rgb_reference import REFERENCE_IDENTITY
        self.identity = REFERENCE_IDENTITY if identity is None else identity
        self.probe_response = bytes(probe_response)
        self.responses = list(responses) if responses is not None else None
        self.fail_on_feature = fail_on_feature
        self.fail_on_output = fail_on_output
        # feature_calls preserves wire order for all Feature payloads (SET-only
        # commands and SET+GET exchanges); feature_exchange_calls and
        # feature_write_calls distinguish the two transport paths.
        self.feature_calls: list[bytes] = []
        self.feature_exchange_calls: list[bytes] = []
        self.feature_write_calls: list[bytes] = []
        self.output_calls: list[bytes] = []
        self.feature_responses: list[bytes] = []
        self.ownership_key = self

    def device_identity(self) -> RgbDeviceIdentity:
        return self.identity

    def exchange_feature(self, payload: bytes) -> bytes:
        payload = bytes(payload)
        if len(payload) != proto.FEATURE_PAYLOAD_LEN:
            raise NativeRgbTransportError("feature payload must be 8 bytes")
        self.feature_calls.append(payload)
        self.feature_exchange_calls.append(payload)
        if self.fail_on_feature is not None and len(self.feature_calls) == self.fail_on_feature:
            raise OSError("injected feature exchange failure")
        if self.responses is not None:
            if not self.responses:
                raise OSError("scripted response queue exhausted")
            resp = self.responses.pop(0)
            if isinstance(resp, Exception):
                raise resp
            if resp is None:
                resp = bytes(proto.FEATURE_PAYLOAD_LEN)
        elif payload[:1] == bytes([proto.CMD_PROBE_FW]):
            resp = self.probe_response
        else:
            resp = bytes(proto.FEATURE_PAYLOAD_LEN)
        resp = bytes(resp)
        if len(resp) != proto.FEATURE_PAYLOAD_LEN:
            raise NativeRgbTransportError("feature response must be 8 bytes")
        self.feature_responses.append(resp)
        return resp

    def write_feature(self, payload: bytes) -> None:
        """SET_REPORT-only Feature write (matches Windows 0x26 audio stream)."""
        payload = bytes(payload)
        if len(payload) != proto.FEATURE_PAYLOAD_LEN:
            raise NativeRgbTransportError("feature payload must be 8 bytes")
        self.feature_calls.append(payload)
        self.feature_write_calls.append(payload)
        if self.fail_on_feature is not None and len(self.feature_calls) == self.fail_on_feature:
            raise OSError("injected feature write failure")

    def write_output(self, payload: bytes) -> None:
        payload = bytes(payload)
        if len(payload) != proto.OUTPUT_PAYLOAD_LEN:
            raise NativeRgbTransportError("output payload must be 64 bytes")
        self.output_calls.append(payload)
        if self.fail_on_output is not None and len(self.output_calls) == self.fail_on_output:
            raise OSError("injected output write failure")

    def ownership_key(self):  # stable weakrefable key for shared_guard_for
        return self


def resolve_ite_hidraw_node(sysfs_root: Path = Path("/sys")) -> dict[str, Any]:
    """Resolve the /dev/hidraw node for the real ITE 048d:600b device by sysfs."""
    matches = []
    for device in scan_ite_devices(Path(sysfs_root)):
        if device.usb_vid != proto.ITE_USB_VID or device.usb_pid != proto.ITE_USB_PID:
            continue
        summary = device.report_summary
        if summary is None or not device.hidraw:
            continue
        if summary.usage_page != proto.ITE_USAGE_PAGE:
            continue
        if summary.report_ids:
            continue
        if summary.feature_bytes != [proto.FEATURE_PAYLOAD_LEN]:
            continue
        if summary.input_bytes != [64] or summary.output_bytes != [64]:
            continue
        matches.append(device)
    if not matches:
        raise NativeRgbDeviceError("no matching ITE 048d:600b HID interface found")
    if len(matches) > 1:
        raise NativeRgbDeviceError("multiple matching ITE 048d:600b HID interfaces found")
    dev = matches[0]
    return {
        "hidraw": dev.hidraw,
        "dev_node": f"/dev/{dev.hidraw}",
        "hid_id": dev.hid_id,
        "name": dev.name,
        "usb_id": f"{dev.usb_vid:04x}:{dev.usb_pid:04x}",
        "usage_page": f"{dev.report_summary.usage_page:04x}",
        "feature_bytes": list(dev.report_summary.feature_bytes),
        "input_bytes": list(dev.report_summary.input_bytes),
        "output_bytes": list(dev.report_summary.output_bytes),
    }


class NativeDeviceLock:
    """Cross-process exclusive flock for one RGB controller instance."""

    def __init__(self, lock_dir: str | Path = "/run/lock") -> None:
        self.lock_dir = Path(lock_dir)
        self._fd: int | None = None
        self.path: Path | None = None

    def acquire(self, name: str) -> None:
        if self._fd is not None:
            raise NativeRgbBusyError("lock already held by this instance")
        if not isinstance(name, str) or not re.fullmatch(r"hidraw[0-9]+", name):
            raise NativeRgbTransportError("invalid hidraw device name")
        self.lock_dir.mkdir(parents=True, exist_ok=True)
        path = self.lock_dir / f"xmg-rgb-native-{name}.lock"
        fd = os.open(str(path), os.O_RDWR | os.O_CREAT | os.O_CLOEXEC | os.O_NOFOLLOW, 0o600)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError as exc:
            os.close(fd)
            raise NativeRgbBusyError("RGB controller already locked by another process") from exc
        self._fd = fd
        self.path = path

    def release(self) -> None:
        if self._fd is None:
            return
        fd, self._fd = self._fd, None
        try:
            fcntl.flock(fd, fcntl.LOCK_UN)
        finally:
            os.close(fd)


class LinuxHidrawNativeDevice:
    """Actual Linux hidraw Feature + interrupt-OUT transport.

    Construction performs read-only sysfs preflight and never opens hidraw.
    ``exchange_feature`` sends HIDIOCSFEATURE then HIDIOCGFEATURE on the 9-byte
    hidraw Feature buffer (report ID 0 + 8 payload).  ``write_feature`` sends
    only HIDIOCSFEATURE (SET_REPORT, no GET), matching the verified Windows
    0x26 audio-level stream.  ``write_output`` sends a 65-byte hidraw Output
    buffer (report ID 0 + 64 wire payload), which the Linux usbhid layer
    transmits as the 64-byte interrupt OUT report on EP 2.
    """

    def __init__(self, dev_node: str | None = None, *,
                 sysfs_root: Path = Path("/sys"),
                 hardware_execution_authorized: bool = False,
                 timeout_s: float = 2.0,
                 lock_dir: str | Path = "/run/lock",
                 lock: NativeDeviceLock | None = None,
                 io: Any | None = None) -> None:
        if type(hardware_execution_authorized) is not bool:
            raise NativeRgbAuthorizationError("hardware_execution_authorized must be strict bool")
        self.hardware_execution_authorized = hardware_execution_authorized
        self.sysfs_root = Path(sysfs_root)
        self.timeout_s = float(timeout_s)
        self.io = io
        self._lock = lock or NativeDeviceLock(lock_dir)
        self._lock_held = False
        self._fd: int | None = None
        self.log: list[dict[str, Any]] = []
        self.feature_requests = 0
        self.feature_write_requests = 0
        self.output_requests = 0
        info = None
        if dev_node is None:
            info = resolve_ite_hidraw_node(self.sysfs_root)
            dev_node = info["dev_node"]
        self.dev_node = str(dev_node)
        ok, notes, preflight_info = preflight(self.dev_node, self.sysfs_root)
        if not ok:
            raise NativeRgbDeviceError("hidraw preflight failed: " + "; ".join(notes))
        self.preflight_info = preflight_info
        self.device_info = info or preflight_info
        self._dev_name = Path(self.dev_node).name
        st = os.stat(self.dev_node, follow_symlinks=False)
        if not stat.S_ISCHR(st.st_mode):
            raise NativeRgbDeviceError("hidraw node is not a character device")
        self._rdev = st.st_rdev
        self._hid_id = self.device_info.get("hid_id")
        self._verify_sysfs_binding()
        self._identity = RgbDeviceIdentity(
            vendor_id=proto.ITE_USB_VID,
            product_id=proto.ITE_USB_PID,
            usage_page=proto.ITE_USAGE_PAGE,
            feature_report_len=proto.FEATURE_PAYLOAD_LEN,
            data_report_len=proto.OUTPUT_PAYLOAD_LEN,
            numbered_reports=False,
            separate_feature_data_reports=True,
        )
        validate_identity(self._identity)

    def ownership_key(self):
        return self

    def _verify_sysfs_binding(self) -> None:
        st = os.stat(self.dev_node, follow_symlinks=False)
        if not stat.S_ISCHR(st.st_mode) or st.st_rdev != self._rdev:
            raise NativeRgbDeviceError("hidraw node identity changed")
        node = self._dev_name
        try:
            majmin = (self.sysfs_root / "class" / "hidraw" / node / "dev").read_text().strip()
            ma, mi = majmin.split(":")
            live_rdev = os.makedev(int(ma), int(mi))
            linked = (self.sysfs_root / "class" / "hidraw" / node / "device").resolve(strict=True)
            expected = (self.sysfs_root / "bus" / "hid" / "devices" / self._hid_id).resolve(strict=True)
        except Exception as exc:
            raise NativeRgbDeviceError("hidraw sysfs binding no longer verifiable") from exc
        if live_rdev != self._rdev or linked != expected:
            raise NativeRgbDeviceError("hidraw binding changed since preflight")

    def device_identity(self) -> RgbDeviceIdentity:
        self._verify_sysfs_binding()
        return self._identity

    def _require_authorized(self) -> None:
        if self.hardware_execution_authorized is not True:
            raise NativeRgbAuthorizationError(
                "explicit hardware_execution_authorized=True required for native hidraw I/O")
        if not self._lock_held:
            raise NativeRgbBusyError("exclusive device lock not held; use session context")

    def acquire(self) -> None:
        if not self._lock_held:
            self._lock.acquire(self._dev_name)
            self._lock_held = True
            try:
                self._fd = self._open_fd()
            except Exception:
                self._fd = None
                self._lock_held = False
                self._lock.release()
                raise

    def release(self) -> None:
        fd, self._fd = self._fd, None
        if fd is not None:
            try:
                os.close(fd)
            except OSError:
                pass
        if self._lock_held:
            self._lock.release()
            self._lock_held = False

    def __enter__(self):
        self.acquire()
        return self

    def __exit__(self, exc_type, exc, tb):
        self.release()
        return False

    def _run_bounded(self, fn):
        if threading.current_thread() is not threading.main_thread():
            # Privileged helper runs on main thread; non-main threads are not used for hardware I/O.
            raise NativeRgbTransportError("bounded hidraw I/O requires main thread")
        previous = None
        timed_out = {"flag": False}
        def _handler(signum, frame):
            timed_out["flag"] = True
            raise NativeRgbTimeoutError("hidraw I/O deadline exceeded")
        try:
            previous = signal.signal(signal.SIGALRM, _handler)
            signal.setitimer(signal.ITIMER_REAL, self.timeout_s)
            result = fn()
        finally:
            signal.setitimer(signal.ITIMER_REAL, 0)
            if previous is not None:
                signal.signal(signal.SIGALRM, previous)
        if timed_out["flag"]:
            raise NativeRgbTimeoutError("hidraw I/O deadline exceeded")
        return result

    def _open_fd(self) -> int:
        try:
            fd = os.open(self.dev_node, os.O_RDWR | os.O_CLOEXEC | os.O_NOFOLLOW)
        except OSError as exc:
            raise NativeRgbDeviceError(f"cannot open {self.dev_node}: {exc}") from exc
        try:
            self._verify_sysfs_binding()
            st = os.fstat(fd)
            if not stat.S_ISCHR(st.st_mode) or st.st_rdev != self._rdev:
                raise NativeRgbDeviceError("opened hidraw fd identity mismatch")
        except Exception:
            os.close(fd)
            raise
        return fd

    def _verified_fd(self) -> int:
        """Return the session fd after re-verifying sysfs identity/binding.

        The fd is opened once per locked session (open() of this hidraw device
        takes ~50 ms on the tested Linux host; reopening per Feature/Output I/O
        previously introduced a ~52 ms gap between 0x26 SET_REPORT and the
        following 64-byte interrupt OUT trigger).  Identity is still checked
        before every I/O: sysfs rdev/symlink binding plus fstat(fd).rdev.
        """
        fd = self._fd
        if fd is None:
            raise NativeRgbBusyError("hidraw session fd not open; use session context")
        self._verify_sysfs_binding()
        try:
            st = os.fstat(fd)
        except OSError as exc:
            raise NativeRgbDeviceError(f"hidraw fd no longer valid: {exc}") from exc
        if not stat.S_ISCHR(st.st_mode) or st.st_rdev != self._rdev:
            raise NativeRgbDeviceError("hidraw fd identity changed")
        return fd

    def exchange_feature(self, payload: bytes) -> bytes:
        payload = bytes(payload)
        if len(payload) != proto.FEATURE_PAYLOAD_LEN:
            raise NativeRgbTransportError("feature payload must be 8 bytes")
        self._require_authorized()
        self.feature_requests += 1
        frame = proto.encode_hidraw_feature_buffer(payload)
        entry: dict[str, Any] = {
            "kind": "feature", "wire_payload_hex": payload.hex(),
            "hidraw_buffer_hex": frame.hex(), "hidraw_buffer_len": len(frame),
        }
        try:
            fd = self._verified_fd()
            buf = bytearray(frame)
            def _do_feature():
                sret = fcntl.ioctl(fd, HIDIOCSFEATURE(len(buf)), buf)
                if not isinstance(sret, int) or sret != len(buf):
                    raise NativeRgbTransportError(
                        f"HIDIOCSFEATURE returned {sret!r}, expected {len(buf)}")
                resp = bytearray([proto.HIDRAW_REPORT_ID] + [0] * proto.FEATURE_PAYLOAD_LEN)
                gret = fcntl.ioctl(fd, HIDIOCGFEATURE(len(resp)), resp)
                if not isinstance(gret, int) or gret != len(resp):
                    raise NativeRgbTransportError(
                        f"HIDIOCGFEATURE returned {gret!r}, expected {len(resp)}")
                return bytes(resp)
            raw_resp = self._run_bounded(_do_feature)
        except Exception as exc:
            entry["error"] = f"{type(exc).__name__}: {exc}"
            self.log.append(entry)
            raise
        payload_resp = proto.decode_hidraw_feature_response(raw_resp)
        entry["hidraw_response_hex"] = raw_resp.hex()
        entry["response_payload_hex"] = payload_resp.hex()
        self.log.append(entry)
        return payload_resp

    def write_feature(self, payload: bytes) -> None:
        """Send only HIDIOCSFEATURE (SET_REPORT), never a following GET_REPORT."""
        payload = bytes(payload)
        if len(payload) != proto.FEATURE_PAYLOAD_LEN:
            raise NativeRgbTransportError("feature payload must be 8 bytes")
        self._require_authorized()
        self.feature_write_requests += 1
        frame = proto.encode_hidraw_feature_buffer(payload)
        entry: dict[str, Any] = {
            "kind": "feature_write", "wire_payload_hex": payload.hex(),
            "hidraw_buffer_hex": frame.hex(), "hidraw_buffer_len": len(frame),
        }
        try:
            fd = self._verified_fd()
            buf = bytearray(frame)
            def _do_set():
                sret = fcntl.ioctl(fd, HIDIOCSFEATURE(len(buf)), buf)
                if not isinstance(sret, int) or sret != len(buf):
                    raise NativeRgbTransportError(
                        f"HIDIOCSFEATURE returned {sret!r}, expected {len(buf)}")
                return sret
            sret = self._run_bounded(_do_set)
            entry["bytes_set"] = sret
        except Exception as exc:
            entry["error"] = f"{type(exc).__name__}: {exc}"
            self.log.append(entry)
            raise
        self.log.append(entry)

    def write_output(self, payload: bytes) -> None:
        payload = bytes(payload)
        if len(payload) != proto.OUTPUT_PAYLOAD_LEN:
            raise NativeRgbTransportError("output payload must be 64 bytes")
        self._require_authorized()
        self.output_requests += 1
        frame = proto.encode_hidraw_output_buffer(payload)
        entry: dict[str, Any] = {
            "kind": "output", "wire_payload_hex": payload.hex(),
            "hidraw_buffer_hex": frame.hex(), "hidraw_buffer_len": len(frame),
        }
        try:
            fd = self._verified_fd()
            written = self._run_bounded(lambda: os.write(fd, frame))
            if written != len(frame):
                raise NativeRgbTransportError(
                    f"hidraw write returned {written!r}, expected {len(frame)}")
            entry["bytes_written"] = written
        except Exception as exc:
            entry["error"] = f"{type(exc).__name__}: {exc}"
            self.log.append(entry)
            raise
        self.log.append(entry)
