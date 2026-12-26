#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-or-later
# Copyright (c) 2026 Gerald Hasani

"""Minimal productive XMG battery profile CLI; talks only to the existing
XMG hardware lifecycle service socket (never accesses EC/sysfs directly)."""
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
    ap = argparse.ArgumentParser(description="XMG productive native battery profile CLI")
    ap.add_argument("--socket", default=DEFAULT_SOCKET)
    sub = ap.add_subparsers(dest="cmd", required=True)
    sub.add_parser("status")
    p = sub.add_parser("set-profile"); p.add_argument("profile", choices=["high_capacity", "high", "balanced", "eco"])
    sub.add_parser("restore-default")
    p = sub.add_parser("recover-default"); p.add_argument("--confirm", action="store_true")
    p = sub.add_parser("persistence")
    p.add_argument("--persist-after-boot", choices=["true", "false"])
    p.add_argument("--reapply-after-resume", choices=["true", "false"])
    a = ap.parse_args(argv)
    if a.cmd == "status":
        req = {"cmd": "battery-status"}
    elif a.cmd == "set-profile":
        req = {"cmd": "battery-set-profile", "profile": "high_capacity" if a.profile == "high" else a.profile}
    elif a.cmd == "restore-default":
        req = {"cmd": "battery-restore-default"}
    elif a.cmd == "recover-default":
        req = {"cmd": "battery-recover-default", "confirm": "restore_default" if a.confirm else ""}
    else:
        req = {"cmd": "battery-persistence"}
        if a.persist_after_boot is not None: req["persist_after_boot"] = a.persist_after_boot == "true"
        if a.reapply_after_resume is not None: req["reapply_after_resume"] = a.reapply_after_resume == "true"
    res = send(a.socket, req)
    print(json.dumps(res, indent=2, sort_keys=True))
    return 0 if res.get("ok") else 1

if __name__ == "__main__":
    raise SystemExit(main())
