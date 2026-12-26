# SPDX-License-Identifier: GPL-2.0-or-later
# Copyright (c) 2026 Gerald Hasani

"""Bounded JSON-line privileged RGB service protocol and unprivileged client.

The privileged side accepts only structured high-level commands (never raw HID
frames), validates parameters via the native backend and returns structured
JSON including transmitted frames/responses/errors.  This keeps privilege
separation between the GUI/audio capture process and the hardware transport.
"""
from __future__ import annotations

from dataclasses import dataclass
import json
import os
import queue
import select
import subprocess
import threading
import time
from typing import Any, BinaryIO, TextIO


class NativeServiceError(RuntimeError):
    code = "rgb_native_service_error"


@dataclass
class NativeRgbServiceLimits:
    max_session_seconds: float = 1800.0
    max_commands: int = 4000
    max_feature_frames: int = 6000
    max_output_packets: int = 3000
    max_errors: int = 100
    max_line_bytes: int = 65536
    max_response_bytes: int = 4 * 1024 * 1024


def _estimate_frames(command: str, args: dict[str, Any]) -> tuple[int, int]:
    """Conservative pre-flight feature/output budget estimate."""
    if command == "probe":
        return 1, 0
    if command == "initialize":
        return 4, 1
    if command == "apply_effect":
        effect = str(args.get("effect", "")).lower()
        if effect in ("music", "musik"):
            return 4, 1  # commit/zero possible + 2 effect frames
        if effect == "gaming":
            return 10, 1
        if effect in ("single", "einfarbig"):
            return 8, 1
        return 12, 1
    if command == "apply_usermode":
        return 2, 8
    if command == "set_brightness":
        # May re-apply active UserMode (up to 2 feature + 8 output packets).
        return 10, 8
    if command in ("turn_off", "send_brightness"):
        return 1, 0
    if command == "music_row":
        return 1, 1
    return 1, 0


class NativeRgbLineProtocolServer:
    """Synchronous line-protocol request handler; transport/backend injected."""

    VERSION = "xmg-rgb-native-service-v1"

    def __init__(self, backend: Any, *, limits: NativeRgbServiceLimits | None = None,
                 clock=time.monotonic) -> None:
        self.backend = backend
        self.limits = limits or NativeRgbServiceLimits()
        self.clock = clock
        self.started_at = clock()
        self.commands = 0
        self.feature_frames = 0
        self.output_packets = 0
        self.errors = 0
        self.refusal_reason: str | None = None
        self.events: list[dict[str, Any]] = []

    def _error(self, code: str, detail: str = "", *, extra: dict[str, Any] | None = None) -> dict[str, Any]:
        self.errors += 1
        response = {"ok": False, "event": "error", "code": code, "detail": detail}
        if extra:
            response.update(extra)
        return response

    def _budget_check(self, command: str, args: dict[str, Any]) -> str | None:
        if self.clock() - self.started_at > self.limits.max_session_seconds:
            return "max_session_seconds_exceeded"
        if self.commands >= self.limits.max_commands:
            return "max_commands_exceeded"
        if self.errors >= self.limits.max_errors:
            return "max_errors_exceeded"
        feat, out = _estimate_frames(command, args)
        if self.feature_frames + feat > self.limits.max_feature_frames:
            return "max_feature_frames_exceeded"
        if self.output_packets + out > self.limits.max_output_packets:
            return "max_output_packets_exceeded"
        return None

    @staticmethod
    def _count_transaction_steps(result: dict[str, Any]) -> tuple[int, int]:
        steps = result.get("steps") or []
        feature = sum(1 for s in steps if isinstance(s, dict)
                      and s.get("kind") in ("feature_exchange", "feature_write_only"))
        output = sum(1 for s in steps if isinstance(s, dict) and s.get("kind") == "interrupt_out")
        return feature, output

    def handle_line(self, line: str) -> tuple[dict[str, Any], bool]:
        """Return (response, should_stop)."""
        self.commands += 1
        if len(line.encode("utf-8", errors="replace")) > self.limits.max_line_bytes:
            return self._error("line_too_long", "command line exceeds limit"), False
        try:
            request = json.loads(line)
        except Exception as exc:
            return self._error("invalid_json", f"{type(exc).__name__}: {exc}"), False
        if not isinstance(request, dict):
            return self._error("invalid_request", "JSON object required"), False
        command = request.get("command")
        args = request.get("args") or {}
        if not isinstance(command, str) or not isinstance(args, dict):
            return self._error("invalid_request", "command and args object required"), False
        if command == "hello":
            return {
                "ok": True, "event": "hello", "service_version": self.VERSION,
                "capabilities": self.backend.capabilities(),
            }, False
        if command == "ping":
            return {"ok": True, "event": "pong", "elapsed_s": self.clock() - self.started_at}, False
        if command == "stop":
            self.refusal_reason = "client_stop"
            return {"ok": True, "event": "stopped", "reason": "client_stop"}, True
        reason = self._budget_check(command, args)
        if reason:
            self.refusal_reason = reason
            return self._error("budget_exceeded", reason, extra={"reason": reason}), False
        try:
            result = self._dispatch(command, args)
            feat, out = self._count_transaction_steps(result)
            self.feature_frames += feat
            self.output_packets += out
            if not result.get("ok", False):
                self.errors += 1
            response = {"ok": bool(result.get("ok", False)), "event": "result",
                        "command": command, "result": result}
        except Exception as exc:
            # Failed operations may already have transmitted frames; count those
            # steps against the bounded service budgets as well.
            feat, out = self._count_transaction_steps({"steps": getattr(exc, "steps", []) or []})
            self.feature_frames += feat
            self.output_packets += out
            response = self._error("operation_failed", f"{type(exc).__name__}: {exc}",
                                   extra={"command": command})
        if len(json.dumps(response)) > self.limits.max_response_bytes:
            response = self._error("response_too_large", command)
        self.events.append({"t": self.clock() - self.started_at, "command": command,
                            "ok": response.get("ok"), "code": response.get("code")})
        return response, False

    def _dispatch(self, command: str, args: dict[str, Any]) -> dict[str, Any]:
        if command == "probe":
            return self.backend.probe_firmware()
        if command == "initialize":
            return self.backend.initialize_sequence(
                brightness=int(args.get("brightness", 36)))
        if command == "apply_effect":
            return self.backend.apply_effect(
                args.get("effect"),
                colors=args.get("colors"),
                brightness=int(args.get("brightness", 36)),
                speed_code=int(args.get("speed_code", 3)),
                direction_or_mode=int(args.get("direction_or_mode", 0)),
                force_commit=args.get("force_commit"),
            )
        if command == "apply_usermode":
            return self.backend.apply_usermode(
                args.get("colors", {}),
                brightness=int(args.get("brightness", 50)),
                apply_usermode_lut=bool(args.get("apply_usermode_lut", True)),
            )
        if command == "set_brightness":
            return self.backend.set_brightness(int(args.get("brightness", 36)))
        if command == "turn_off":
            return self.backend.turn_off()
        if command == "send_brightness":
            return self.backend.send_brightness_command(int(args.get("brightness", 36)))
        if command == "music_row":
            row_hex = args.get("payload_hex")
            if not isinstance(row_hex, str) or len(row_hex) != 128:
                raise NativeServiceError("music_row requires 64-byte payload_hex")
            try:
                row_payload = bytes.fromhex(row_hex)
            except ValueError as exc:
                raise NativeServiceError("music_row payload_hex is not valid hex") from exc
            if len(row_payload) != 64:
                raise NativeServiceError("music_row requires exactly 64 payload bytes")
            return self.backend.send_music_row(int(args.get("row_index", -1)), row_payload)
        raise NativeServiceError(f"unknown or unsupported command {command!r}")

    def _read_line(self, stream: TextIO, deadline: float) -> str | None:
        try:
            fd = stream.fileno()
        except Exception:
            line = stream.readline()
            return line if line != "" else None
        buf = bytearray()
        while True:
            remaining = deadline - self.clock()
            if remaining <= 0:
                return None
            ready, _, _ = select.select([fd], [], [], remaining)
            if not ready:
                return None
            chunk = os.read(fd, 1)
            if not chunk:
                return None
            if chunk == b"\n":
                return buf.decode("utf-8", errors="replace")
            buf.extend(chunk)
            if len(buf) > self.limits.max_line_bytes:
                # Drain the remainder of the oversized line so its tail is not
                # interpreted as a separate protocol command.
                while True:
                    if self.clock() >= deadline:
                        break
                    ready2, _, _ = select.select([fd], [], [], max(0.0, deadline - self.clock()))
                    if not ready2:
                        break
                    more = os.read(fd, 1)
                    if not more or more == b"\n":
                        break
                return buf.decode("utf-8", errors="replace")

    def serve(self, input_stream: TextIO, output_stream: TextIO, *,
              max_lines: int | None = None) -> dict[str, Any]:
        deadline = self.started_at + self.limits.max_session_seconds
        lines = 0
        stop = False
        while not stop:
            if max_lines is not None and lines >= max_lines:
                break
            line = self._read_line(input_stream, deadline)
            if line is None:
                if self.clock() >= deadline:
                    self.refusal_reason = self.refusal_reason or "max_session_seconds_exceeded"
                break
            line = line.strip()
            if not line:
                continue
            lines += 1
            try:
                request_obj = json.loads(line)
            except Exception:
                request_obj = None
            response, stop = self.handle_line(line)
            if isinstance(request_obj, dict) and "id" in request_obj:
                response["id"] = request_obj.get("id")
            output_stream.write(json.dumps(response, separators=(",", ":")) + "\n")
            output_stream.flush()
        return {"commands": self.commands, "feature_frames": self.feature_frames,
                "output_packets": self.output_packets, "errors": self.errors,
                "refusal_reason": self.refusal_reason}


class SubprocessNativeRgbClient:
    """Unprivileged JSON-line client talking to a privileged helper process.

    The command is fixed by the caller (e.g. pkexec + installed protected helper);
    no raw frames are ever accepted by the server protocol.
    """

    def __init__(self, argv: list[str] | None = None, *, timeout_s: float = 5.0,
                 start_timeout_s: float = 30.0) -> None:
        self.argv = argv
        self.timeout_s = float(timeout_s)
        self.start_timeout_s = float(start_timeout_s)
        self.proc: subprocess.Popen | None = None
        self.transcript: list[dict[str, Any]] = []
        self.capabilities_cache: dict[str, Any] | None = None
        self._request_lock = threading.Lock()
        self._line_queue: queue.Queue[str | None] = queue.Queue()
        self._reader_thread: threading.Thread | None = None
        self._next_request_id = 0
        self._stale_responses = 0

    def start(self) -> dict[str, Any]:
        if self.argv is None:
            raise NativeServiceError("no privileged command configured")
        self.proc = subprocess.Popen(
            self.argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL, text=True, bufsize=1, close_fds=True)
        self._line_queue = queue.Queue()

        def _reader() -> None:
            proc = self.proc
            if proc is None or proc.stdout is None:
                self._line_queue.put(None)
                return
            while True:
                try:
                    line = proc.stdout.readline()
                except Exception:
                    line = ""
                if not line:
                    self._line_queue.put(None)
                    return
                self._line_queue.put(line)

        self._reader_thread = threading.Thread(target=_reader, name="xmg-rgb-helper-reader",
                                               daemon=True)
        self._reader_thread.start()
        resp = self._request({"command": "hello", "args": {}}, timeout=self.start_timeout_s)
        self.capabilities_cache = (resp.get("result") or {}).get("capabilities") or resp.get("capabilities")
        return resp

    def _readline_timeout(self, timeout: float) -> str | None:
        try:
            line = self._line_queue.get(timeout=max(0.001, timeout))
        except queue.Empty:
            return None
        if line is None:
            # Keep EOF sentinel visible for subsequent calls.
            self._line_queue.put(None)
            return None
        return line

    def _request(self, request: dict[str, Any], *, timeout: float | None = None) -> dict[str, Any]:
        with self._request_lock:
            proc = self.proc
            if proc is None or proc.stdin is None or proc.stdout is None:
                raise NativeServiceError("client not started")
            self._next_request_id += 1
            request_id = self._next_request_id
            wire_request = dict(request)
            wire_request["id"] = request_id
            try:
                proc.stdin.write(json.dumps(wire_request, separators=(",", ":")) + "\n")
                proc.stdin.flush()
            except Exception as exc:
                raise NativeServiceError(f"cannot send command: {exc}") from exc
            deadline = time.monotonic() + float(self.timeout_s if timeout is None else timeout)
            while True:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise NativeServiceError("privileged RGB helper response timeout")
                line = self._readline_timeout(remaining)
                if line is None:
                    raise NativeServiceError("privileged RGB helper response timeout")
                try:
                    response = json.loads(line)
                except Exception as exc:
                    raise NativeServiceError("invalid JSON from privileged RGB helper") from exc
                if not isinstance(response, dict):
                    raise NativeServiceError("invalid JSON object from privileged RGB helper")
                if response.get("id") == request_id:
                    # Store transcript without duplicating the internal wire id in the
                    # caller-visible request copy.
                    self.transcript.append({"request": request, "response": response})
                    return response
                # Late/stale response for an earlier timed-out command: never
                # associate it with this request; discard and continue waiting.
                self._stale_responses += 1
                self.transcript.append({"request": request, "stale_response": response})
                if not self._line_queue.empty():
                    continue
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise NativeServiceError("privileged RGB helper response timeout")

    def call(self, command: str, **args: Any) -> dict[str, Any]:
        resp = self._request({"command": command, "args": args})
        if not resp.get("ok"):
            raise NativeServiceError(f"{resp.get('code')}: {resp.get('detail') or resp.get('reason')}")
        if "result" in resp:
            return resp["result"]
        return resp

    def capabilities(self) -> dict[str, Any]:
        if self.capabilities_cache is None:
            hello = self._request({"command": "hello", "args": {}})
            self.capabilities_cache = hello.get("capabilities")
        return self.capabilities_cache or {}

    def probe_firmware(self) -> dict[str, Any]:
        return self.call("probe")

    def initialize_sequence(self, *, brightness: int = 36) -> dict[str, Any]:
        return self.call("initialize", brightness=brightness)

    def apply_effect(self, effect: str, *, colors=None, brightness: int = 36,
                     speed_code: int = 3, direction_or_mode: int = 0,
                     force_commit=None) -> dict[str, Any]:
        return self.call("apply_effect", effect=effect, colors=colors,
                         brightness=brightness, speed_code=speed_code,
                         direction_or_mode=direction_or_mode, force_commit=force_commit)

    def apply_usermode(self, colors=None, *, brightness: int = 50,
                       apply_usermode_lut: bool = True) -> dict[str, Any]:
        return self.call("apply_usermode", colors=colors, brightness=brightness,
                         apply_usermode_lut=apply_usermode_lut)

    def set_brightness(self, brightness: int) -> dict[str, Any]:
        return self.call("set_brightness", brightness=brightness)

    def send_brightness_command(self, brightness: int) -> dict[str, Any]:
        """Send the standalone 0x09 02 brightness command (no effect reapply)."""
        return self.call("send_brightness", brightness=brightness)

    def turn_off(self) -> dict[str, Any]:
        return self.call("turn_off")

    def send_music_row(self, row_index: int, row_payload: bytes) -> dict[str, Any]:
        payload = bytes(row_payload)
        if len(payload) != 64:
            raise NativeServiceError("music row payload must be 64 bytes")
        return self.call("music_row", row_index=int(row_index), payload_hex=payload.hex())

    def stop(self) -> None:
        proc, self.proc = self.proc, None
        if proc is None:
            return
        try:
            if proc.stdin and self._next_request_id >= 0:
                self._next_request_id += 1
                proc.stdin.write(json.dumps({"id": self._next_request_id,
                                             "command": "stop", "args": {}}) + "\n")
                proc.stdin.flush()
                proc.stdin.close()
        except Exception:
            pass
        try:
            proc.wait(timeout=2.0)
        except Exception:
            try:
                proc.terminate()
                proc.wait(timeout=1.0)
            except Exception:
                proc.kill()
        reader = self._reader_thread
        self._reader_thread = None
        if reader is not None:
            reader.join(timeout=1.0)


class LocalNativeRgbClient:
    """Adapter exposing backend methods for offline/local GUI use."""

    def __init__(self, backend: Any) -> None:
        self.backend = backend

    def capabilities(self) -> dict[str, Any]:
        return self.backend.capabilities()

    def probe_firmware(self) -> dict[str, Any]:
        return self.backend.probe_firmware()

    def initialize_sequence(self, *, brightness: int = 36) -> dict[str, Any]:
        return self.backend.initialize_sequence(brightness=brightness)

    def apply_effect(self, effect: str, **kwargs: Any) -> dict[str, Any]:
        return self.backend.apply_effect(effect, **kwargs)

    def apply_usermode(self, colors=None, **kwargs: Any) -> dict[str, Any]:
        return self.backend.apply_usermode(colors, **kwargs)

    def set_brightness(self, brightness: int) -> dict[str, Any]:
        return self.backend.set_brightness(brightness)

    def send_brightness_command(self, brightness: int) -> dict[str, Any]:
        return self.backend.send_brightness_command(brightness)

    def turn_off(self) -> dict[str, Any]:
        return self.backend.turn_off()

    def send_music_row(self, row_index: int, row_payload: bytes) -> dict[str, Any]:
        return self.backend.send_music_row(row_index, row_payload)

    def stop(self) -> None:
        return None
