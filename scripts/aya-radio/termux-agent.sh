#!/data/data/com.termux/files/usr/bin/bash
# Aya radio agent — runs on the Android phone (eSIM), not on the VPS.
# Heartbeat + SMS inbox → hub; outbox jobs → termux-sms-send / termux-telephony-call + ack.
set -euo pipefail

RADIO_URL="${RADIO_URL:-https://quazar.website/aya-radio}"
STATE_DIR="${AYA_RADIO_STATE:-$HOME/.aya-radio}"
ENV_FILE="${AYA_RADIO_ENV:-$HOME/radio.env}"
INTERVAL="${AYA_RADIO_INTERVAL:-20}"

if [[ -f "$ENV_FILE" ]]; then
  set -a
  # shellcheck disable=SC1090
  source "$ENV_FILE"
  set +a
fi

if [[ -z "${RADIO_TOKEN:-}" ]]; then
  echo "RADIO_TOKEN missing. Put it in $ENV_FILE (chmod 600). Never commit it." >&2
  exit 1
fi

mkdir -p "$STATE_DIR"
SEEN="$STATE_DIR/seen-sms.txt"
touch "$SEEN"

auth() {
  curl -fsS --max-time 25 \
    -H "Authorization: Bearer ${RADIO_TOKEN}" \
    -H "Content-Type: application/json" \
    "$@"
}

heartbeat() {
  local bat="{}"
  if command -v termux-battery-status >/dev/null 2>&1; then
    bat="$(termux-battery-status 2>/dev/null || echo '{}')"
  fi
  auth -X POST "${RADIO_URL}/heartbeat" -d "{\"battery\":${bat}}" >/dev/null || true
}

push_inbox() {
  if ! command -v termux-sms-list >/dev/null 2>&1; then
    return 0
  fi
  local list
  list="$(termux-sms-list -t inbox -l 20 2>/dev/null || echo '[]')"
  python3 - "$SEEN" "$list" << 'PY' | while IFS= read -r payload; do
import json, sys
seen_path, raw = sys.argv[1], sys.argv[2]
try:
    seen = set(open(seen_path, encoding="utf-8").read().splitlines())
except OSError:
    seen = set()
try:
    data = json.loads(raw or "[]")
except json.JSONDecodeError:
    data = []
if not isinstance(data, list):
    data = []
for m in data:
    if not isinstance(m, dict):
        continue
    mid = str(m.get("_id") or m.get("id") or "")
    if not mid or mid in seen:
        continue
    rec = {
        "id": mid,
        "from": str(m.get("number") or m.get("from") or ""),
        "text": str(m.get("body") or m.get("text") or ""),
        "date": m.get("received") or m.get("date") or "",
    }
    print(json.dumps(rec, ensure_ascii=False))
PY
    [[ -z "$payload" ]] && continue
    if auth -X POST "${RADIO_URL}/inbox" -d "$payload" >/dev/null; then
      python3 - "$SEEN" "$payload" << 'PY'
import json, sys
seen_path = sys.argv[1]
rec = json.loads(sys.argv[2])
mid = str(rec.get("id") or "")
if mid:
    with open(seen_path, "a", encoding="utf-8") as f:
        f.write(mid + "\n")
PY
    fi
  done
}

run_jobs() {
  local jobs
  jobs="$(auth "${RADIO_URL}/jobs" || echo '{"jobs":[]}')"
  python3 - "$jobs" << 'PY'
import json, sys
raw = sys.argv[1]
try:
    data = json.loads(raw)
except json.JSONDecodeError:
    data = {}
jobs = data.get("jobs") if isinstance(data, dict) else []
if not isinstance(jobs, list):
    jobs = []
for j in jobs:
    if isinstance(j, dict) and j.get("id"):
        print(json.dumps(j, ensure_ascii=False))
PY
}

ack_job() {
  local jid="$1"
  auth -X POST "${RADIO_URL}/jobs/ack" -d "{\"id\":\"${jid}\"}" >/dev/null || true
}

echo "aya-radio termux agent → ${RADIO_URL}"
while true; do
  heartbeat
  push_inbox
  while IFS= read -r job; do
    [[ -z "$job" ]] && continue
    jtype="$(python3 -c 'import json,sys; print(json.loads(sys.argv[1]).get("type") or "sms")' "$job")"
    jto="$(python3 -c 'import json,sys; print(json.loads(sys.argv[1]).get("to") or "")' "$job")"
    jtext="$(python3 -c 'import json,sys; print(json.loads(sys.argv[1]).get("text") or "")' "$job")"
    jid="$(python3 -c 'import json,sys; print(json.loads(sys.argv[1]).get("id") or "")' "$job")"
    if [[ -z "$jid" || -z "$jto" ]]; then
      continue
    fi
    ok=0
    if [[ "$jtype" == "call" ]]; then
      if command -v termux-telephony-call >/dev/null 2>&1; then
        termux-telephony-call "$jto" && ok=1 || true
      fi
    else
      if command -v termux-sms-send >/dev/null 2>&1; then
        termux-sms-send -n "$jto" "$jtext" && ok=1 || true
      fi
    fi
    if [[ "$ok" == 1 ]]; then
      ack_job "$jid"
    fi
  done < <(run_jobs)
  sleep "$INTERVAL"
done
