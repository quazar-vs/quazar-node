#!/usr/bin/env python3
"""Aya radio hub — phone eSIM (Termux) talks to the VPS brain.

Canon: eSIM cannot live on the VPS. The phone is radio; this process is the
loopback mailbox. Bind 127.0.0.1:8765. Token from svyaznoy/radio.env.
"""
from __future__ import annotations

import hmac
import json
import os
import secrets
import sys
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlparse

SVYAZNOY = Path(os.environ.get("QUAZAR_SVYAZNOY_HOME", "/var/lib/quazar/svyaznoy"))
RADIO_ENV = Path(os.environ.get("QUAZAR_RADIO_ENV", str(SVYAZNOY / "radio.env")))
RADIO_DIR = Path(os.environ.get("QUAZAR_RADIO_DIR", str(SVYAZNOY / "radio")))
INBOX = RADIO_DIR / "inbox"
OUTBOX = RADIO_DIR / "outbox"
DONE = RADIO_DIR / "done"
HEARTBEAT = RADIO_DIR / "heartbeat.json"
BIND = os.environ.get("QUAZAR_RADIO_BIND", "127.0.0.1")
PORT = int(os.environ.get("QUAZAR_RADIO_PORT", "8765"))
ONLINE_SEC = int(os.environ.get("QUAZAR_RADIO_ONLINE_SEC", "120"))
MAX_BODY = 1_000_000
SAFE_FETCH = frozenset({"same-origin", "none"})


def now_iso() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def _parse_dotenv(path: Path) -> dict[str, str]:
    out: dict[str, str] = {}
    if not path.is_file():
        return out
    try:
        raw = path.read_text(encoding="utf-8")
    except OSError:
        return out
    for line in raw.splitlines():
        s = line.strip()
        if not s or s.startswith("#") or "=" not in s:
            continue
        key, _, val = s.partition("=")
        key = key.strip()
        val = val.strip().strip("'").strip('"')
        if key:
            out[key] = val
    return out


def load_token() -> str:
    env = _parse_dotenv(RADIO_ENV)
    return (os.environ.get("RADIO_TOKEN") or env.get("RADIO_TOKEN") or "").strip()


def ensure_dirs() -> None:
    for p in (RADIO_DIR, INBOX, OUTBOX, DONE):
        p.mkdir(parents=True, exist_ok=True)


def atomic_write(path: Path, data: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(path.name + ".tmp")
    tmp.write_text(json.dumps(data, ensure_ascii=False, indent=2), encoding="utf-8")
    tmp.replace(path)


def read_json(path: Path) -> dict | None:
    if not path.is_file():
        return None
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        return None
    return data if isinstance(data, dict) else None


def list_json_dir(folder: Path) -> list[dict]:
    items: list[dict] = []
    if not folder.is_dir():
        return items
    files = sorted(folder.glob("*.json"), key=lambda p: p.stat().st_mtime)
    for f in files:
        obj = read_json(f)
        if obj:
            obj.setdefault("id", f.stem)
            items.append(obj)
    return items


def canon_path(raw: str) -> str:
    path = urlparse(raw).path or "/"
    if path.startswith("/aya-radio"):
        path = path[len("/aya-radio") :] or "/"
    if not path.startswith("/"):
        path = "/" + path
    if len(path) > 1:
        path = path.rstrip("/")
    return path


def heartbeat_status() -> dict:
    hb = read_json(HEARTBEAT)
    if not hb:
        return {"online": False, "heartbeat": None, "ageSec": None}
    ts = str(hb.get("receivedAt") or hb.get("ts") or "")
    age: int | None = None
    if ts:
        try:
            dt = datetime.strptime(ts.replace("Z", ""), "%Y-%m-%dT%H:%M:%S").replace(
                tzinfo=timezone.utc
            )
            age = int((datetime.now(timezone.utc) - dt).total_seconds())
        except ValueError:
            age = None
    online = age is not None and 0 <= age <= ONLINE_SEC
    return {"online": online, "heartbeat": hb, "ageSec": age}


class Handler(BaseHTTPRequestHandler):
    server_version = "AyaRadio/1"

    def log_message(self, fmt: str, *args) -> None:
        sys.stderr.write("%s - %s\n" % (self.address_string(), fmt % args))

    def _send(self, code: int, body: dict) -> None:
        raw = json.dumps(body, ensure_ascii=False).encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(raw)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("X-Robots-Tag", "noindex, nofollow")
        self.end_headers()
        self.wfile.write(raw)

    def _token_ok(self) -> bool:
        want = load_token()
        if not want:
            return False
        got = ""
        auth = self.headers.get("Authorization") or ""
        if auth.lower().startswith("bearer "):
            got = auth[7:].strip()
        if not got:
            got = (self.headers.get("X-Radio-Token") or "").strip()
        if not got or len(got) != len(want):
            return False
        return hmac.compare_digest(got, want)

    def _csrf_block(self) -> bool:
        """Mutations: Sec-Fetch-Site other than same-origin/none → 403.
        Missing header is OK. Do not compare Origin to Host.
        """
        site = (self.headers.get("Sec-Fetch-Site") or "").strip().lower()
        if not site:
            return False
        return site not in SAFE_FETCH

    def _read_json(self) -> dict | list | None:
        try:
            n = int(self.headers.get("Content-Length") or "0")
        except ValueError:
            n = 0
        if n < 0 or n > MAX_BODY:
            return None
        raw = self.rfile.read(n) if n else b"{}"
        try:
            data = json.loads(raw.decode("utf-8") or "{}")
        except (UnicodeDecodeError, json.JSONDecodeError):
            return None
        return data

    def do_GET(self) -> None:
        if not self._token_ok():
            self._send(401, {"ok": False, "error": "unauthorized"})
            return
        path = canon_path(self.path)
        ensure_dirs()
        if path == "/status":
            st = heartbeat_status()
            inbox_n = len(list(INBOX.glob("*.json"))) if INBOX.is_dir() else 0
            outbox_n = len(list(OUTBOX.glob("*.json"))) if OUTBOX.is_dir() else 0
            self._send(
                200,
                {
                    "ok": True,
                    "online": st["online"],
                    "ageSec": st["ageSec"],
                    "heartbeat": st["heartbeat"],
                    "inbox": inbox_n,
                    "outbox": outbox_n,
                },
            )
            return
        if path == "/jobs":
            self._send(200, {"ok": True, "jobs": list_json_dir(OUTBOX)})
            return
        self._send(404, {"ok": False, "error": "not found"})

    def do_POST(self) -> None:
        if self._csrf_block():
            self._send(403, {"ok": False, "error": "csrf"})
            return
        if not self._token_ok():
            self._send(401, {"ok": False, "error": "unauthorized"})
            return
        path = canon_path(self.path)
        ensure_dirs()
        payload = self._read_json()
        if payload is None:
            self._send(400, {"ok": False, "error": "bad json"})
            return
        if path == "/heartbeat":
            body = payload if isinstance(payload, dict) else {"data": payload}
            body["receivedAt"] = now_iso()
            atomic_write(HEARTBEAT, body)
            self._send(200, {"ok": True, "cmd": "heartbeat"})
            return
        if path == "/inbox":
            messages: list
            if isinstance(payload, list):
                messages = payload
            elif isinstance(payload, dict) and isinstance(payload.get("messages"), list):
                messages = payload["messages"]
            elif isinstance(payload, dict):
                messages = [payload]
            else:
                self._send(400, {"ok": False, "error": "bad inbox"})
                return
            saved = 0
            for msg in messages:
                if not isinstance(msg, dict):
                    continue
                mid = str(msg.get("id") or secrets.token_hex(8))
                rec = {
                    "id": mid,
                    "from": str(msg.get("from") or msg.get("number") or ""),
                    "text": str(msg.get("text") or msg.get("body") or msg.get("message") or ""),
                    "date": msg.get("date") or now_iso(),
                    "receivedAt": now_iso(),
                }
                atomic_write(INBOX / f"{mid}.json", rec)
                saved += 1
            self._send(200, {"ok": True, "cmd": "inbox", "saved": saved})
            return
        if path == "/jobs/ack":
            ids: list[str] = []
            if isinstance(payload, dict):
                if payload.get("id"):
                    ids.append(str(payload["id"]))
                for x in payload.get("ids") or []:
                    ids.append(str(x))
            moved = 0
            for jid in ids:
                src = OUTBOX / f"{jid}.json"
                if not src.is_file():
                    continue
                dst = DONE / f"{jid}.json"
                rec = read_json(src) or {"id": jid}
                rec["ackedAt"] = now_iso()
                atomic_write(dst, rec)
                try:
                    src.unlink()
                except OSError:
                    pass
                moved += 1
            self._send(200, {"ok": True, "cmd": "ack", "acked": moved})
            return
        self._send(404, {"ok": False, "error": "not found"})

    def do_PUT(self) -> None:
        self.do_POST()


def main() -> int:
    token = load_token()
    if not token:
        sys.stderr.write("RADIO_TOKEN missing (svyaznoy/radio.env) — refuse to start\n")
        return 1
    ensure_dirs()
    httpd = ThreadingHTTPServer((BIND, PORT), Handler)
    httpd.allow_reuse_address = True
    sys.stderr.write(f"aya-radio hub {BIND}:{PORT} dir={RADIO_DIR}\n")
    try:
        httpd.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        httpd.server_close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
