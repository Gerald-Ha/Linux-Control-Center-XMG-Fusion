#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
# Copyright (c) 2026 Gerald Hasani

"""Minimal reference CLI for the XMG productive fan lifecycle service."""
from __future__ import annotations
import argparse, json, socket, sys

DEFAULT_SOCKET = "/run/xmg-fan-lifecycle/control.sock"

def send(socket_path: str, req: dict, timeout: float = 10.0) -> dict:
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.settimeout(timeout)
    try:
        s.connect(socket_path)
        s.sendall((json.dumps(req) + "\n").encode())
        chunks = []
        while True:
            try:
                b = s.recv(65536)
            except socket.timeout:
                break
            if not b:
                break
            chunks.append(b)
            if b"\n" in b:
                break
        data = b"".join(chunks).decode().strip()
        return json.loads(data) if data else {"ok": False, "error": "empty_response"}
    except Exception as exc:
        return {"ok": False, "error": f"service_unreachable:{exc!r}"}
    finally:
        s.close()

def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description="XMG productive fan lifecycle CLI (talks only to local service)")
    ap.add_argument("--socket", default=DEFAULT_SOCKET)
    sub = ap.add_subparsers(dest="cmd", required=True)
    sub.add_parser("status")
    p = sub.add_parser("apply"); p.add_argument("profile")
    sub.add_parser("restore")
    sub.add_parser("suspend-prepare")
    sub.add_parser("suspend-cancel")
    sub.add_parser("resume-observe")
    sub.add_parser("resume-reapply-enable")
    sub.add_parser("resume-reapply-disable")
    p = sub.add_parser("recover")
    p.add_argument("--confirm", action="store_true", help="explicitly authorize reviewed fault_recovery")
    p = sub.add_parser("fault-release")
    p.add_argument("--confirm", action="store_true", help="explicitly authorize fault_release after verified automatic state")
    sub.add_parser("stop")
    a = ap.parse_args(argv)
    req = {"cmd": a.cmd}
    if a.cmd == "apply":
        req["profile"] = a.profile
    if a.cmd == "recover":
        req["confirm"] = "fault_recovery" if a.confirm else ""
    if a.cmd == "fault-release":
        req["confirm"] = "fault_release_verified_automatic" if a.confirm else ""
    res = send(a.socket, req)
    print(json.dumps(res, indent=2, sort_keys=True))
    if a.cmd == "status":
        return 0 if res.get("ok") else 1
    return 0 if res.get("ok") else 1

if __name__ == "__main__":
    raise SystemExit(main())
