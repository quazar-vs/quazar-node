#!/bin/bash
# Replace YouTube OAuth Desktop client secret and (optionally) start reauth on :8765.
# Does not print secrets. Do not commit google_*.json.
# QZ-1: remember slots, never replace a working primary via bare `reauth`.
set -euo pipefail

HOME_DIR="${QUAZAR_YOUTUBE_HOME:-/var/lib/quazar/youtube}"
SVYAZNOY_DIR="${QUAZAR_SVYAZNOY_HOME:-/var/lib/quazar/svyaznoy}"
SECRET="$HOME_DIR/google_client_secret.json"
TOKEN="$HOME_DIR/google_token.json"
INBOX_DEFAULT="$HOME_DIR/inbox/google_client_secret.json"
PY="${QUAZAR_YOUTUBE_PY:-/var/lib/quazar/venv-youtube/bin/python3}"
PORT="${OAUTH_PORT:-8765}"
STAMP="$(date +%Y%m%d%H%M%S)"

usage() {
  cat <<'U'
Usage:
  quazar-youtube-oauth-swap.sh install <path-to-downloaded.json>
  quazar-youtube-oauth-swap.sh install-inbox   # uses /var/lib/quazar/youtube/inbox/google_client_secret.json
  quazar-youtube-oauth-swap.sh reauth          # ЗАПРЕЩЕНО: затирает primary через symlink
  quazar-youtube-oauth-swap.sh reauth-to FILE EMAIL
      # отдельный слот; не трогает другие google_token-*.json
      # example: reauth-to /var/lib/quazar/svyaznoy/google_token-quazardr.json quazardr@gmail.com
  quazar-youtube-oauth-swap.sh all <json>      # только install; reauth — через reauth-to
  quazar-youtube-oauth-swap.sh all-inbox

Expect Desktop (installed) client JSON from Google Cloud.
Redirect URI in Console: http://127.0.0.1:8765/

QZ-1: новый доступ — отдельный файл. Primary symlink не переключается
на новый слот автоматически, если уже есть другие рабочие.
U
}

forbid_bare_reauth() {
  cat <<'E' >&2
ERROR: `reauth` без цели ЗАПРЕЩЁН — он затирает primary через symlink.

Используйте:
  quazar-youtube-oauth-swap.sh reauth-to FILE EMAIL

FILE — ОТДЕЛЬНЫЙ слот, например:
  /var/lib/quazar/svyaznoy/google_token-quazardr.json
  /var/lib/quazar/svyaznoy/google_token-algonizmail.json

Не указывайте google_token.json (это symlink на текущий primary).
Чужие google_token-*.json не трогаются. Primary symlink сам не переключается.
E
  exit 2
}

working_slot_count() {
  local n=0 p
  shopt -s nullglob
  for p in "$SVYAZNOY_DIR"/google_token-*.json "$HOME_DIR"/google_token-*.json; do
    [[ -f "$p" ]] || continue
    [[ "$p" == *.bak* || "$p" == *revoked* ]] && continue
    n=$((n + 1))
  done
  shopt -u nullglob
  echo "$n"
}

validate_secret() {
  local path="$1"
  "$PY" - "$path" <<'PY'
import json, sys
from pathlib import Path
p = Path(sys.argv[1])
data = json.loads(p.read_text())
if "installed" not in data:
    kinds = ", ".join(sorted(data.keys()))
    print(
        f"ERROR: expected Desktop client JSON with top-level key 'installed' (got: {kinds})",
        file=sys.stderr,
    )
    if "web" in data:
        print(
            "HINT: this looks like a Web client — create OAuth client type Desktop app.",
            file=sys.stderr,
        )
    sys.exit(2)
block = data["installed"]
pid = block.get("project_id", "?")
cid = block.get("client_id", "")
prefix = cid.split("-")[0] if cid else "?"
redirects = block.get("redirect_uris") or []
print(f"ok type=installed project_id={pid} client_id_prefix={prefix} redirect_uris={redirects}")
if not block.get("client_secret"):
    print("ERROR: missing client_secret", file=sys.stderr)
    sys.exit(2)
PY
}

do_install() {
  local src="$1"
  if [[ ! -f "$src" ]]; then
    echo "ERROR: file not found: $src" >&2
    exit 1
  fi
  validate_secret "$src"
  mkdir -p "$HOME_DIR"
  if [[ -f "$SECRET" ]]; then
    cp -a "$SECRET" "$SECRET.bak.$STAMP"
    echo "backed up secret -> $SECRET.bak.$STAMP"
  fi
  install -m 600 "$src" "$SECRET"
  echo "installed -> $SECRET"
}

do_reauth_to() {
  local dest="${1:?token.json path required}"
  local hint="${2:-}"
  if [[ ! -x "$PY" ]]; then
    echo "ERROR: python missing: $PY" >&2
    exit 1
  fi
  if [[ ! -f "$SECRET" ]]; then
    echo "ERROR: missing $SECRET — install Desktop client JSON first" >&2
    exit 1
  fi
  validate_secret "$SECRET"

  local dest_abs dest_name dest_dir
  dest_abs="$(readlink -f "$dest" 2>/dev/null || python3 -c 'import os,sys; print(os.path.abspath(sys.argv[1]))' "$dest")"
  dest_name="$(basename "$dest_abs")"
  dest_dir="$(dirname "$dest_abs")"

  if [[ "$dest_name" == "google_token.json" ]]; then
    echo "ERROR: не пишите в google_token.json — это primary symlink. Нужен ОТДЕЛЬНЫЙ слот google_token-EMAIL.json" >&2
    exit 2
  fi
  if [[ -L "$dest" ]]; then
    echo "ERROR: $dest — symlink; не буду писать поверх чужого слота. Укажите реальный файл google_token-EMAIL.json" >&2
    exit 2
  fi
  if [[ "$dest_name" != google_token-*.json ]]; then
    echo "ERROR: имя слота должно быть google_token-<local>.json (не primary, не .bak)" >&2
    exit 2
  fi
  if [[ "$dest_name" == *.bak* || "$dest_name" == *revoked* ]]; then
    echo "ERROR: backup/revoked не является рабочим слотом" >&2
    exit 2
  fi

  mkdir -p "$dest_dir"
  if [[ -f "$dest_abs" ]]; then
    cp -a "$dest_abs" "$dest_abs.bak.$STAMP"
    echo "backed up token -> $dest_abs.bak.$STAMP"
  fi

  echo "Starting OAuth on localhost:$PORT (open_browser=False)."
  echo "token_out=$dest_abs"
  echo "On your PC first: ssh -L $PORT:localhost:$PORT root@<vps>"
  echo "Then open the printed Google URL (account ${hint:-that you intend})."
  echo "Other google_token-*.json will not be touched. Primary symlink will not be retargeted."

  "$PY" - "$SECRET" "$dest_abs" "$PORT" "$hint" <<'PY'
import sys
from pathlib import Path
from google_auth_oauthlib.flow import InstalledAppFlow

secret, token_path, port = Path(sys.argv[1]), Path(sys.argv[2]), int(sys.argv[3])
hint = (sys.argv[4] if len(sys.argv) > 4 else "").strip()
SCOPES = [
    "openid",
    "https://www.googleapis.com/auth/userinfo.email",
    "https://www.googleapis.com/auth/userinfo.profile",
    "https://www.googleapis.com/auth/youtube.force-ssl",
    "https://www.googleapis.com/auth/youtube.readonly",
    "https://www.googleapis.com/auth/gmail.readonly",
]
flow = InstalledAppFlow.from_client_secrets_file(str(secret), SCOPES)
kwargs = {
    "host": "localhost",
    "port": port,
    "open_browser": False,
    "prompt": "consent",
    "authorization_prompt_message": "Open this URL in your browser:\n{url}\n",
    "success_message": "OAuth OK — можно закрыть вкладку и вернуться в чат.",
}
if hint:
    kwargs["login_hint"] = hint
creds = flow.run_local_server(**kwargs)
token_path.write_text(creds.to_json())
token_path.chmod(0o600)
print(f"wrote {token_path}")
print("scopes:", sorted(creds.scopes or []))
PY

  local others
  others="$(working_slot_count)"
  if [[ -L "$TOKEN" || -e "$TOKEN" ]]; then
    echo "primary $TOKEN left as-is (working slots including new: $others). Not retargeting symlink."
  elif [[ "$others" -le 1 ]]; then
    ln -s "$dest_abs" "$TOKEN"
    echo "primary symlink created -> $dest_abs (was missing, this is the first working slot)."
  else
    echo "primary missing but other working slots exist — not auto-switching symlink."
  fi
}

cmd="${1:-}"
case "$cmd" in
  install)
    do_install "${2:?path to JSON required}"
    ;;
  install-inbox)
    do_install "$INBOX_DEFAULT"
    ;;
  reauth)
    forbid_bare_reauth
    ;;
  reauth-to)
    do_reauth_to "${2:?token.json path required}" "${3:-}"
    ;;
  all)
    do_install "${2:?path to JSON required}"
    echo "secret installed. To add a slot: reauth-to FILE EMAIL (bare reauth forbidden)."
    ;;
  all-inbox)
    do_install "$INBOX_DEFAULT"
    echo "secret installed. To add a slot: reauth-to FILE EMAIL (bare reauth forbidden)."
    ;;
  *)
    usage
    exit 1
    ;;
esac
