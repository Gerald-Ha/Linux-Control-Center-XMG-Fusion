#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
# Copyright (c) 2026 Gerald Hasani

"""Minimal unprivileged HTTPS transport for the LCC Update Center check.

Invoked as a short-lived child by the Rust application. The request payload and
the public project API key are supplied on stdin (never argv, shell, logs or
on-disk state). Standard library TLS verification stays enabled, redirects are
refused, and the response body is strictly size-limited.
"""
from __future__ import annotations

import json
import ssl
import sys
import urllib.error
import urllib.request

ENDPOINT = "https://update.gerald-hasani.com/api/updates/v1/updates/check"
MAX_INPUT = 65536
MAX_RESPONSE_BYTES = 16384
TIMEOUT_S = 5.0


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def _emit(obj: dict) -> None:
    sys.stdout.write(json.dumps(obj, separators=(",", ":")) + "\n")
    sys.stdout.flush()


def _classify_exception(exc: BaseException) -> str:
    if isinstance(exc, urllib.error.HTTPError):
        return "http_error"
    if isinstance(exc, urllib.error.URLError):
        reason = exc.reason
        if isinstance(reason, TimeoutError) or "timed out" in str(reason).lower():
            return "timeout"
        if isinstance(reason, ssl.SSLError):
            return "tls_error"
        return "network_error"
    if isinstance(exc, TimeoutError):
        return "timeout"
    if isinstance(exc, ssl.SSLError):
        return "tls_error"
    return "network_error"


def _read_limited(resp) -> bytes | None:
    data = resp.read(MAX_RESPONSE_BYTES + 1)
    if data is None:
        data = b""
    if len(data) > MAX_RESPONSE_BYTES:
        return None
    return data


def _make_opener(context):
    return urllib.request.build_opener(
        NoRedirect(),
        urllib.request.HTTPSHandler(context=context),
    )


def check(config: dict, *, opener_factory=None) -> dict:
    if not isinstance(config, dict):
        return {"ok": False, "error": "invalid_input"}
    url = config.get("url")
    api_key = config.get("api_key")
    request_id = config.get("request_id")
    payload = config.get("payload")
    if url != ENDPOINT:
        return {"ok": False, "error": "invalid_endpoint"}
    if not isinstance(api_key, str) or not api_key.startswith("upd_") or len(api_key) > 256:
        return {"ok": False, "error": "invalid_input"}
    if not isinstance(request_id, str) or not request_id or len(request_id) > 64:
        return {"ok": False, "error": "invalid_input"}
    if not isinstance(payload, dict):
        return {"ok": False, "error": "invalid_input"}
    try:
        body = json.dumps(payload, separators=(",", ":"), ensure_ascii=False).encode("utf-8")
    except Exception:
        return {"ok": False, "error": "invalid_input"}
    if len(body) > MAX_INPUT:
        return {"ok": False, "error": "request_too_large"}
    version = payload.get("current", {}).get("version") if isinstance(payload.get("current"), dict) else None
    if not isinstance(version, str) or not version or len(version) > 64 or not all(c.isalnum() or c in ".-+" for c in version):
        return {"ok": False, "error": "invalid_input"}
    headers = {
        "Authorization": f"Bearer {api_key}",
        "Content-Type": "application/json",
        "X-Request-ID": request_id,
        "User-Agent": f"LCC/{version}",
        "Accept": "application/json",
    }
    req = urllib.request.Request(url, data=body, headers=headers, method="POST")
    try:
        context = ssl.create_default_context()
        opener = (opener_factory or _make_opener)(context)
        try:
            resp = opener.open(req, timeout=TIMEOUT_S)
        except urllib.error.HTTPError as exc:
            data = _read_limited(exc) if exc.fp is not None else b""
            if data is None:
                return {"ok": False, "error": "response_too_large"}
            return {
                "ok": True,
                "http_status": int(exc.code),
                "body": data.decode("utf-8", "replace"),
            }
        try:
            status = int(resp.getcode())
            data = _read_limited(resp)
        finally:
            try:
                resp.close()
            except Exception:
                pass
        if data is None:
            return {"ok": False, "error": "response_too_large"}
        return {
            "ok": True,
            "http_status": status,
            "body": data.decode("utf-8", "replace"),
        }
    except Exception as exc:
        return {"ok": False, "error": _classify_exception(exc)}


def main() -> int:
    try:
        raw = sys.stdin.read(MAX_INPUT + 1)
        if len(raw) > MAX_INPUT:
            _emit({"ok": False, "error": "request_too_large"})
            return 0
        cfg = json.loads(raw)
    except Exception:
        _emit({"ok": False, "error": "invalid_input"})
        return 0
    _emit(check(cfg))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
