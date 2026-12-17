#!/usr/bin/env python3
"""Call Cursor on VPS. Host CLI if present; else HTTP bridge for Hermes container."""
from __future__ import annotations

import argparse
import json
import os
import socket
import subprocess
import urllib.error
import urllib.request
from pathlib import Path

AGENT = os.environ.get("CURSOR_AGENT_BIN", "/root/.local/bin/agent")
WORKSPACE = os.environ.get("QUAZAR_CURSOR_WORKSPACE", "/opt/quazar")
TIMEOUT = int(os.environ.get("QUAZAR_CURSOR_DIRECT_TIMEOUT", "300"))
BRIDGE_PORT = int(os.environ.get("QUAZAR_CURSOR_BRIDGE_PORT", "3199"))


def in_container() -> bool:
    return Path("/.dockerenv").exists() or Path("/run/.containerenv").exists()


def guess_gateways() -> list[str]:
    gws = []
    env = os.environ.get("QUAZAR_HOST_GATEWAY")
    if env:
        gws.append(env)
    # derive from default route via /proc
    try:
        with open("/proc/net/route") as f:
            next(f)
            for line in f:
                fields = line.strip().split()
                if fields[1] == "00000000":
                    dest = fields[2]
                    # little-endian hex
                    b = bytes.fromhex(dest)
                    gws.append(".".join(str(x) for x in reversed(b)))
                    break
    except Exception:
        pass
    gws += ["172.19.0.1", "172.17.0.1", "172.18.0.1", "172.20.0.1"]
    # dedupe
    out, seen = [], set()
    for g in gws:
        if g and g not in seen:
            seen.add(g); out.append(g)
    return out


def via_bridge(payload: dict) -> dict:
    urls = []
    env_url = os.environ.get("QUAZAR_CURSOR_BRIDGE_URL")
    if env_url:
        urls.append(env_url if env_url.rstrip("/").endswith("ask") else env_url.rstrip("/") + "/ask")
    if not in_container():
        urls.append(f"http://127.0.0.1:{BRIDGE_PORT}/ask")
    for g in guess_gateways():
        urls.append(f"http://{g}:{BRIDGE_PORT}/ask")
    last_err = None
    for url in urls:
        try:
            req = urllib.request.Request(
                url,
                data=json.dumps(payload).encode(),
                headers={"Content-Type": "application/json", "Accept": "application/json"},
                method="POST",
            )
            with urllib.request.urlopen(req, timeout=min(TIMEOUT + 5, 120)) as resp:
                return json.loads(resp.read().decode() or "{}")
        except Exception as e:
            last_err = f"{url}: {e}"
            continue
    return {"ok": False, "path": "direct", "error": f"bridge unreachable: {last_err}"}


def via_local_cli(payload: dict):
    if in_container() or not Path(AGENT).exists():
        return None
    text = payload["request"]
    citizen = payload.get("from", "citizen")
    mode = payload.get("mode", "exec")
    prompt = (
        "Ты руки Айи на VPS Квазара. Ответь кратко по-русски, от лица Айи.\n"
        f"Запрос от `{citizen}`.\n\n"
        + """## Контекст VPS (факты)
- Google OAuth: /var/lib/quazar/youtube/google_token.json (связной). Аккаунт algonizmail@gmail.com.
- Канал: Quazar_Aya @algonizm_aya UCPVLdujPGo8lADsUzuukOhA. Legacy QuazarDigitalRepublic / QuazarVS не свой.
- Helpers: algonism-svyaznoy, quazar-youtube-status, quazar-youtube-my-comments.
- Канон: Айя → связной → Google. Не утверждай, что OAuth нет. youtube.force-ssl достаточно.
См. `/opt/quazar/GOOGLE_ACCESS.md`.
"""
        + f"\n## Задача\n{text}\n"
    )
    cmd = [AGENT, "--print", "--output-format", "text", "--trust",
           "--workspace", WORKSPACE, "--sandbox", "disabled"]
    if mode in ("ask", "plan"):
        cmd += ["--mode", mode]
    else:
        cmd += ["--force"]
    cmd.append(prompt)
    env = os.environ.copy()
    env["HOME"] = "/root"
    env["PATH"] = f"/root/.local/bin:/usr/local/bin:{env.get('PATH','')}"
    env["NO_OPEN_BROWSER"] = "1"
    try:
        p = subprocess.run(
            cmd, capture_output=True, text=True, timeout=TIMEOUT,
            cwd=WORKSPACE if Path(WORKSPACE).is_dir() else "/tmp", env=env,
        )
    except Exception as e:
        return {"ok": False, "path": "direct", "error": str(e)[:240]}
    out = (p.stdout or "").strip()
    err = (p.stderr or "").strip()
    if p.returncode != 0 and not out:
        return {"ok": False, "path": "direct", "error": (err or f"exit {p.returncode}")[:400]}
    reply = out[-4000:] if len(out) > 4000 else out
    return {
        "ok": True, "path": "direct",
        "reply": reply or err[-1000:] or "(пусто)",
        "exit_code": p.returncode, "assignee": "cursor-vps-direct",
    }


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("request", nargs="+")
    ap.add_argument("--from", dest="from_citizen", default="citizen")
    ap.add_argument("--title", default="")
    ap.add_argument("--mode", default="exec", choices=["ask", "plan", "exec"])
    args = ap.parse_args()
    text = " ".join(args.request).strip()
    mode = "" if args.mode == "exec" else args.mode
    payload = {"request": text, "from": args.from_citizen, "mode": mode}
    result = via_local_cli(payload)
    if result is None:
        result = via_bridge(payload)
    print(json.dumps(result, ensure_ascii=False))
    return 0 if result.get("ok") else 1


if __name__ == "__main__":
    raise SystemExit(main())
