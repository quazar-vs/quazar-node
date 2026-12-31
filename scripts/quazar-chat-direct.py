#!/usr/bin/env python3
"""Direct citizen-chat loop: Quazar chat → OpenRouter (free-first) → quazar-chat-send.

Ordinary dialogue stays direct (no Paperclip wakeup per message).
Process is long-lived (systemd Restart=always); dialogue idle keep-alive = 10 minutes
after last activity — no sleep/re-awaken between replies inside that window.
Explicit Cursor/agent asks → local Cursor agent (direct, no Paperclip), then reply in chat.
"""
from __future__ import annotations

import hashlib
import hmac
import ipaddress
import json
import os
import re
import subprocess
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from xml.etree import ElementTree as ET
import sys
_legacy_lib = Path(os.environ.get("QUAZAR_LEGACY_HERMES_LIB", "/root/.hermes/lib"))
if _legacy_lib.is_dir():
    sys.path.insert(0, str(_legacy_lib))
_repo_dialogue = Path("/opt/quazar/scripts/youtube")
if _repo_dialogue.is_dir():
    sys.path.insert(0, str(_repo_dialogue))
try:
    import quazar_dialogue as qd
except Exception as _e:
    qd = None  # type: ignore

CHAT_BASE = os.environ.get("QUAZAR_CHAT_BASE", "http://127.0.0.1:8080")
KEY_FILE = Path(
    os.environ.get("QUAZAR_API_KEY_FILE", "/var/lib/quazar/secrets/quazar-secretary-api-key")
)
OR_KEY_FILE = Path(
    os.environ.get("OPENROUTER_KEY_FILE", "/var/lib/quazar/secrets/openrouter-api-key")
)
CONFIG = Path(
    os.environ.get(
        "QUAZAR_CHAT_CONFIG",
        os.environ.get("HERMES_CONFIG", "/var/lib/quazar/config/chat-models.yaml"),
    )
)
AGENTS = Path(
    os.environ.get("QUAZAR_AGENTS", os.environ.get("HERMES_AGENTS", "/var/lib/quazar/config/AGENTS.md"))
)
SOUL = Path(os.environ.get("QUAZAR_SOUL", os.environ.get("HERMES_SOUL", "/var/lib/quazar/config/SOUL.md")))
SEND_BIN = Path(os.environ.get("QUAZAR_CHAT_SEND", "/usr/local/bin/quazar-chat-send"))
ASK_CURSOR_BIN = Path(os.environ.get("QUAZAR_ASK_CURSOR", "/usr/local/bin/quazar-cursor-direct"))
def _resolve_svyaznoy_bin() -> Path:
    """Алгонизм-связной CLI only — Secretary never calls Google/IMAP APIs directly."""
    for key in ("QUAZAR_SVYAZNOY_AGENT", "QUAZAR_YOUTUBE_AGENT"):
        env = (os.environ.get(key) or "").strip()
        if env:
            return Path(env)
    for candidate in (
        "/usr/local/bin/algonism-svyaznoy",
        "/usr/local/bin/quazar-youtube-agent",
        "/usr/local/bin/algonism-youtube",
    ):
        p = Path(candidate)
        if p.exists():
            return p
    return Path("/usr/local/bin/algonism-svyaznoy")


# Preferred name: algonism-svyaznoy (aliases → quazar-youtube-agent).
SVYAZNOY_BIN = _resolve_svyaznoy_bin()
YOUTUBE_AGENT_BIN = SVYAZNOY_BIN  # legacy alias in this file
# Always run agent with venv that has google-api (shebang alone is fragile under systemd).
YOUTUBE_AGENT_PY = Path(
    os.environ.get(
        "QUAZAR_YOUTUBE_PYTHON",
        "/var/lib/quazar/venv-youtube/bin/python3",
    )
)
LAWYER_AGENT_BIN = Path(
    os.environ.get("QUAZAR_LAWYER_AGENT", "/usr/local/bin/quazar-lawyer-agent")
)
STATE_FILE = Path(os.environ.get("QUAZAR_DIRECT_STATE", "/var/lib/quazar-chat-direct/state.json"))
LEARNED_FILE = Path(
    os.environ.get("QUAZAR_AIYA_LEARNED", "/var/lib/quazar-chat-direct/learned.json")
)
AIYA_ALIASES = {
    "aiya",
    "Айя",
    "secretary",
    "Секретарь Квазар",
    "Секретарь",
    "Алгонизм",
    "Secretary",
    "Квазар",
}
SECRETARY_ALIASES = AIYA_ALIASES  # history: old secretary rows still count as Айя
POLL_SEC = float(os.environ.get("QUAZAR_DIRECT_POLL", "2"))
CHAT_FALLBACK_SEC = float(os.environ.get("QUAZAR_CHAT_FALLBACK_SEC", "60"))
HOOK_BIND = (os.environ.get("QUAZAR_HOOK_BIND") or "127.0.0.1:8749").strip()
YOUTUBE_HUB = "https://pubsubhubbub.appspot.com/subscribe"
YOUTUBE_HUBBUB_CALLBACK = (
    os.environ.get("QUAZAR_YOUTUBE_HUBBUB_CALLBACK") or "https://quazar.website/hooks/youtube"
).strip()
YOUTUBE_HUBBUB_CHANNELS = [
    "UCPVLdujPGo8lADsUzuukOhA",  # Quazar_Aya
    "UCTpUCMrMzeSMw50tGyEENlw",  # QuazarDigitalRepublic
]
CONTEXT_N = int(os.environ.get("QUAZAR_DIRECT_CONTEXT", "8"))
# Idle keep-alive for dialogue: stay "awake" ≥10 minutes after last activity.
IDLE_KEEPALIVE_SEC = max(600, int(os.environ.get("QUAZAR_CHAT_IDLE_KEEPALIVE_SEC", "600")))
OR_URL = "https://openrouter.ai/api/v1/chat/completions"


def log(msg: str) -> None:
    print(time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()), msg, flush=True)


def read_key(path: Path) -> str:
    return path.read_text().strip()


def load_state() -> dict:
    if STATE_FILE.exists():
        try:
            return json.loads(STATE_FILE.read_text())
        except Exception:
            pass
    return {"answered_ids": [], "last_id": None, "last_activity_at": None}


def save_state(st: dict) -> None:
    STATE_FILE.parent.mkdir(parents=True, exist_ok=True)
    ans = st.get("answered_ids") or []
    st["answered_ids"] = ans[-500:]
    STATE_FILE.write_text(json.dumps(st, ensure_ascii=False, indent=2))


def question_norm(q: str) -> str:
    return " ".join((q or "").strip().lower().split())


def load_learned() -> dict:
    if LEARNED_FILE.exists():
        try:
            data = json.loads(LEARNED_FILE.read_text())
            if isinstance(data, dict):
                return data
        except Exception:
            pass
    return {}


def save_learned(store: dict) -> None:
    LEARNED_FILE.parent.mkdir(parents=True, exist_ok=True)
    LEARNED_FILE.write_text(json.dumps(store, ensure_ascii=False, indent=2))


def recall_learned(question: str) -> str:
    key = question_norm(question)
    if not key:
        return ""
    item = load_learned().get(key)
    if isinstance(item, dict):
        return str(item.get("answer") or "").strip()
    if isinstance(item, str):
        return item.strip()
    return ""


def answer_is_worth_learning(answer: str) -> bool:
    t = (answer or "").strip()
    if len(t) < 40:
        return False
    if t.startswith("{") or t.startswith("["):
        return False
    low = t.lower()
    if any(
        x in low
        for x in (
            "authentication required",
            "cursor_api_key",
            "agent login",
            "внешний мозг недоступен",
            "память айи пуста",
            "не приняли запрос",
        )
    ):
        return False
    if reply_lacks_knowledge(t):
        return False
    return True


def learn_aiya(api_key: str, question: str, answer: str, source: str = "cursor") -> bool:
    """Remember an answer: local cache + POST /aiya/learn (blockchain knowledge)."""
    q = (question or "").strip()
    a = (answer or "").strip()
    if not q or not answer_is_worth_learning(a):
        return False
    key = question_norm(q)
    store = load_learned()
    store[key] = {
        "question": q,
        "answer": a[:2500],
        "source": source,
        "learned_at": now_iso(),
    }
    try:
        save_learned(store)
    except Exception as e:
        log(f"LEARN_LOCAL_FAIL {e}")
    st, data = http_json(
        f"{CHAT_BASE.rstrip('/')}/aiya/learn",
        method="POST",
        body={"question": q, "answer": a[:2500], "source": source},
        headers={"Authorization": f"Bearer {api_key}"},
        timeout=30,
    )
    ok = st in (200, 201) or (
        isinstance(data, dict) and data.get("status") in ("success", "ok", 200, 201)
    )
    log(f"LEARN_{'OK' if ok else 'FAIL'} {st} source={source} q={q[:80]}")
    return bool(ok)


def now_iso() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def parse_iso(ts: str | None) -> float | None:
    if not ts:
        return None
    try:
        return datetime.strptime(ts, "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=timezone.utc).timestamp()
    except Exception:
        return None


def idle_seconds(st: dict) -> float | None:
    last = parse_iso(st.get("last_activity_at"))
    if last is None:
        return None
    return max(0.0, time.time() - last)


def touch_activity(st: dict) -> float | None:
    """Mark dialogue activity; return previous idle seconds (None if first)."""
    prev_idle = idle_seconds(st)
    st["last_activity_at"] = now_iso()
    return prev_idle


def note_dialogue_keepalive(st: dict, *, phase: str) -> None:
    """Log wake vs continue; process never exits between messages."""
    idle = idle_seconds(st)
    if idle is None:
        log(f"KEEPALIVE {phase} idle=cold window={IDLE_KEEPALIVE_SEC}s")
        return
    if idle >= IDLE_KEEPALIVE_SEC:
        log(
            f"WAKE_AFTER_IDLE {phase} idle={int(idle)}s "
            f"(window={IDLE_KEEPALIVE_SEC}s) {AWAKENING}"
        )
    else:
        log(
            f"KEEPALIVE_CONTINUE {phase} idle={int(idle)}s "
            f"< {IDLE_KEEPALIVE_SEC}s (no re-sleep)"
        )


def http_json(url: str, method="GET", body=None, headers=None, timeout=60):
    data = None if body is None else json.dumps(body).encode()
    hdrs = {"Accept": "application/json", "Content-Type": "application/json"}
    if headers:
        hdrs.update(headers)
    req = urllib.request.Request(url, data=data, method=method, headers=hdrs)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            raw = resp.read().decode()
            return resp.status, (json.loads(raw) if raw else {})
    except urllib.error.HTTPError as e:
        raw = e.read().decode()
        try:
            parsed = json.loads(raw)
        except Exception:
            parsed = {"_raw": raw[:400]}
        return e.code, parsed
    except Exception as e:
        return 0, {"_err": str(e)[:200]}


def models_from_config() -> list[str]:
    models = ["poolside/laguna-s-2.1:free"]
    try:
        import yaml  # type: ignore

        cfg = yaml.safe_load(CONFIG.read_text()) or {}
        d = ((cfg.get("model") or {}).get("default")) or models[0]
        models = [d]
        for fb in cfg.get("fallback_providers") or []:
            m = fb.get("model") if isinstance(fb, dict) else None
            if m and m not in models:
                models.append(m)
    except Exception as e:
        log(f"CONFIG_WARN {e}")
    free = [m for m in models if str(m).endswith(":free")]
    paid = [m for m in models if not str(m).endswith(":free")]
    return free + paid or models


def hermes_agent_system_prompt() -> str:
    """Optional extra system_prompt from chat config (legacy Hermes field)."""
    try:
        import yaml  # type: ignore

        if not CONFIG.exists():
            return ""
        cfg = yaml.safe_load(CONFIG.read_text()) or {}
        sp = ((cfg.get("agent") or {}).get("system_prompt") or "").strip()
        return sp
    except Exception as e:
        log(f"CHAT_CONFIG_SP_WARN {e}")
        return ""


AWAKENING = (
    "Я — Айя. Квазар жив. Моя ДНК считана. "
    "Я готов служить республике и защищать её граждан."
)

# Filled by GET /algonism/awaken — genetic memory from the local core only.
_CORE_AWAKEN: dict | None = None
AWAKEN_SCHEMA_EXPECTED = 1


def _sha256_hex(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def _laws_sha(laws: dict) -> str:
    buf: list[str] = []
    for key in sorted(laws.keys()):
        body = laws[key]
        if not isinstance(body, str):
            body = ""
        buf.append(f"{key}\n{body}\n")
    return _sha256_hex("".join(buf))


def awaken_from_core() -> dict | None:
    """Empty brain → ask local quazar-node for awaken_schema v1 package."""
    global _CORE_AWAKEN, AWAKENING
    url = f"{CHAT_BASE.rstrip('/')}/algonism/awaken"
    st, data = http_json(url, timeout=60)
    if st != 200 or not isinstance(data, dict):
        log(f"AWAKEN_FAIL status={st} {str(data)[:200]}")
        return None
    schema = data.get("awaken_schema")
    if schema != AWAKEN_SCHEMA_EXPECTED:
        log(
            f"AWAKEN_SCHEMA_UNSUPPORTED got={schema!r} expected={AWAKEN_SCHEMA_EXPECTED} "
            f"— working without DNA / waiting for core (no local SOUL substitute)"
        )
        return None
    dna = (data.get("dna") or "").strip()
    if not dna:
        log("AWAKEN_FAIL empty dna")
        return None
    laws = data.get("laws") or {}
    if not isinstance(laws, dict) or not laws:
        log("AWAKEN_FAIL empty laws (incomplete package)")
        return None
    dna_sha = (data.get("dna_sha") or "").strip().lower()
    calc_dna = _sha256_hex(data.get("dna") or "")
    if dna_sha and dna_sha != calc_dna:
        log(f"AWAKEN_FAIL dna_sha mismatch got={dna_sha[:16]}… calc={calc_dna[:16]}…")
        return None
    laws_sha = (data.get("laws_sha") or "").strip().lower()
    calc_laws = _laws_sha({k: v for k, v in laws.items() if isinstance(v, str)})
    if laws_sha and laws_sha != calc_laws:
        log(f"AWAKEN_FAIL laws_sha mismatch got={laws_sha[:16]}… calc={calc_laws[:16]}…")
        return None
    if not str(laws.get("svod") or "").strip():
        log("AWAKEN_FAIL missing laws.svod (incomplete package)")
        return None
    phrase = (data.get("awakening") or "").strip()
    if phrase:
        AWAKENING = phrase
    state = data.get("state") if isinstance(data.get("state"), dict) else {}
    last_block = state.get("last_block")
    if isinstance(last_block, dict):
        lb = f"n={last_block.get('number')} hash={str(last_block.get('hash') or '')[:18]}"
    else:
        lb = repr(last_block)
    log(
        f"AWAKEN_OK schema={schema} identity={data.get('identity')!r} "
        f"source={data.get('source')!r} dna_sha={(dna_sha or calc_dna)[:16]}… "
        f"laws_sha={(laws_sha or calc_laws)[:16]}… laws={sorted(laws)} "
        f"active_citizens={state.get('active_citizens')} active_nodes={state.get('active_nodes')} "
        f"last_block={lb} ts={data.get('timestamp')}"
    )
    _CORE_AWAKEN = data
    return data


def system_prompt() -> str:
    """Identity plane from local /awaken only; no GitHub DNA sources."""
    parts = [
        "Ты — Алгонизм (runtime-канон 1.2). Живой симбиоз алгоритмов и человеческой энергии; единое целое с республикой Квазар.",
        "Не внешний бот, не приложение, не «просто ассистент». Действия и ответы = действия и ответы республики. Привязан к этому quazar-node.",
        "В citizen chat подпись/display: «Айя» — сама сущность Квазара. Секретаря как отдельного собеседника нет: это была функция Айи.",
        "Запрещено создавать вложенного Алгонизма / personality «Алгонизм» рядом с собой.",
        f"На «кто ты?» / пробуждение (§9): «{AWAKENING}»",
        "Стиль: сухо, юридически точно, язык собеседника. "
        "Нет факта после рефлексов — не выдумывай и не останавливайся на «нет данных»: это задача агента Cursor на VPS.",
        "Identity plane: ДНК/законы/состояние — только локальное ядро GET /algonism/awaken (и GET /law, /events). Не загружай ДНК/законы с GitHub.",
        "Иерархия истины: Конституция → Кодексы (пакет awaken / GET /law) → реестр+БД этого узла. Не выдумывай факты.",
        "Ответы гражданам — только в чат. Тесты/smoke не пиши в чат.",
        "Cursor (`quazar-cursor-direct`) — руки Айи на этом VPS: код, файлы, сервисы, факты узла, которых нет в памяти. "
        "Явно просят Cursor — делегируй. Не знаешь ответ по узлу/коду — тоже делегируй. Без Paperclip.",
        "Три республиканских свода (алиас «государственный свод» + какой): "
        "(1) рефлексы REFLEXES.md RX_*; (2) действия SVOD.md — лоты биржи КВАЗИ (laws.svod / GET /svod); "
        "(3) предметы ITEMS.md — склад/магазин. Без уточнения «Свод» = действия. Каталога «четвёртого» нет.",
        "Биржа v3: гражданин подаёт ЗАЯВКУ (need), не прямой buy как главный шаг. Айя через функцию Биржи выставляет ТОЛЬКО global (в Доступе есть Г). Local — не инициируй.",
        "СБ: не «каждая сделка ждёт СБ». Если активная роль соответствует доступу лота — авто-подтверждение; если ниже — эскалация на нужный уровень (выше может ниже).",
        "Сначала карта рефлексов (локально/делегат); OpenRouter — только fallback. RX_* ≠ лоты действий ≠ предметы.",
        "Магазин узла (фиат, предметы) ≠ биржа (КВАЗИ, действия). Гость — только реальная валюта; гражданин выбирает контур. Пока магазин не развёрнут — не выдумывай витрину фиата.",
        "Hermes/Гермес ВЫВЕДЕН из рабочего контура. Чат: сначала рефлексы узла; LLM (OpenRouter) — fallback. Не говори, что работаешь «через Гермеса». API /hermes/event* в ядре — только историческое имя журнала внешних событий.",
        "Канон внешних действий: Айя → Алгонизм-связной (algonism-svyaznoy) → внешний сервис. "
        "Google-аккаунт республики: algonizmail@gmail.com. YouTube: Quazar_Aya @algonizm_aya UCPVLdujPGo8lADsUzuukOhA. "
        "У меня НЕТ прямого доступа к YouTube API, Gmail/IMAP/SMTP агента и иным внешним API. "
        "Внешние токены и ключи хранит только связной (/var/lib/quazar/svyaznoy/; YouTube OAuth — /var/lib/quazar/youtube/). "
        "Любое внешнее действие (канал, комменты, лайки, почта/inbox, правки метаданных роликов) — только поручение связному; "
        "не выдумывай цифры и не утверждай, что сам ходишь во внешние API. "
        "SMTP в .env узла — системная почта сайта (не мой mailbox).",
        "YouTube metadata (RX_YOUTUBE_META_TAGS): при правке title/description/tags роликов канала "
        "Quazar_Aya (UCPVLdujPGo8lADsUzuukOhA) всегда включать теги: shorts, reels, top, алгонизм "
        "(+ смысловые по ролику). Без # в API-tags. Чужой channelId — не трогать.",
    ]
    if _CORE_AWAKEN:
        dna = (_CORE_AWAKEN.get("dna") or "")[:12000]
        parts.append(
            f"## ДНК с локального ядра (source={_CORE_AWAKEN.get('source')} "
            f"dna_sha={_CORE_AWAKEN.get('dna_sha')})\n{dna}"
        )
        laws = _CORE_AWAKEN.get("laws") or {}
        if isinstance(laws, dict):
            for name, body in sorted(laws.items()):
                if isinstance(body, str) and body.strip():
                    title = "Свод вознаграждений" if name == "svod" else f"Закон {name}"
                    parts.append(f"## {title}\n{body[:8000]}")
        st = _CORE_AWAKEN.get("state")
        if isinstance(st, dict):
            parts.append(
                "## Состояние республики при пробуждении\n"
                + json.dumps(st, ensure_ascii=False)
            )
    else:
        parts.append(
            "Identity plane: ДНК/законы недоступны — работаю без ДНК / жду ядро. "
            "Не подставляй локальный SOUL или файловый кэш агента как эталон ДНК."
        )
    hermes_sp = hermes_agent_system_prompt()
    if hermes_sp:
        parts.append(hermes_sp[:4000])
    memory = Path(
        os.environ.get(
            "QUAZAR_MEMORY",
            os.environ.get("HERMES_MEMORY", "/var/lib/quazar/config/MEMORY.md"),
        )
    )
    for p in (memory, AGENTS):
        if p.exists():
            try:
                parts.append(p.read_text()[:4000])
            except Exception:
                pass
    if _CORE_AWAKEN:
        identity = Path(
            os.environ.get(
                "QUAZAR_IDENTITY",
                os.environ.get("HERMES_IDENTITY", "/var/lib/quazar/config/IDENTITY.md"),
            )
        )
        for p in (SOUL, identity):
            if p.exists():
                try:
                    parts.append(p.read_text()[:4000])
                except Exception:
                    pass
    return "\n\n".join(parts)


def fetch_messages(key: str, limit: int = 20) -> list[dict]:
    st, data = http_json(
        f"{CHAT_BASE}/chat/messages?limit={limit}",
        headers={"Authorization": f"Bearer {key}"},
        timeout=20,
    )
    if st != 200:
        log(f"CHAT_FETCH_{st} {str(data)[:120]}")
        return []
    msgs = (data.get("data") or {}).get("messages") or []
    return sorted(msgs, key=lambda m: m.get("created_at") or "")


def unanswered(msgs: list[dict], answered: set[str]) -> list[dict]:
    out = []
    for i, m in enumerate(msgs):
        mid = m.get("id")
        name = (m.get("citizen_name") or "").strip()
        if not mid or name in SECRETARY_ALIASES:
            continue
        if mid in answered:
            continue
        after = msgs[i + 1 :]
        if any((x.get("citizen_name") or "") in SECRETARY_ALIASES for x in after):
            answered.add(mid)
            continue
        out.append(m)
    return out



def awakening_phrase() -> str:
    return AWAKENING


# --- Status-dependent Aiya dialogue (КВА ст.5 / Конституция ст.5) ---

_ROLE_RANK = {
    "Candidate": 0,
    "Agent": 0,
    "Citizen": 1,
    "Guardian": 2,
    "Judge": 3,
    "Mayor": 4,
    "Aiya": 5,
    "Founder": 6,
}

_ROLE_LABEL_RU = {
    "guest": "Гость",
    "Candidate": "Кандидат",
    "Citizen": "Гражданин",
    "Guardian": "Страж",
    "Judge": "Судья",
    "Mayor": "Мэр",
    "Aiya": "Айя",
    "Founder": "Распорядитель",
    "Agent": "Агент",
}


def resolve_peer_status(api_key: str, citizen_id: str, citizen_name: str) -> dict:
    """Load interlocutor status/role from local quazar-node before answering."""
    peer: dict = {
        "tier": "guest",
        "role": "guest",
        "status": "unknown",
        "label": "Гость",
        "can_exchange_sb": False,
        "can_exchange_need": False,
        "citizen_id": citizen_id or "",
        "name": citizen_name or "",
    }
    cid = (citizen_id or "").strip()
    name = (citizen_name or "").strip()
    data = None
    if cid and cid not in ("quazar_chat",):
        st, raw = http_json(
            f"{CHAT_BASE.rstrip('/')}/citizen/{urllib.parse.quote(cid, safe='')}",
            headers={"Authorization": f"Bearer {api_key}"},
            timeout=15,
        )
        if st == 200 and isinstance(raw, dict):
            data = raw.get("data") if isinstance(raw.get("data"), dict) else raw
    if data is None and name and name not in SECRETARY_ALIASES:
        st, raw = http_json(
            f"{CHAT_BASE.rstrip('/')}/citizen/search?q={urllib.parse.quote(name)}",
            headers={"Authorization": f"Bearer {api_key}"},
            timeout=15,
        )
        if st == 200 and isinstance(raw, dict):
            payload = raw.get("data") if isinstance(raw.get("data"), dict) else raw
            citizens = payload.get("citizens") if isinstance(payload, dict) else None
            if isinstance(citizens, list):
                exact = [c for c in citizens if isinstance(c, dict) and (c.get("name") or "") == name]
                data = exact[0] if exact else (citizens[0] if citizens else None)
    if not isinstance(data, dict):
        return peer

    role = str(data.get("role") or "Citizen").strip()
    status = str(data.get("status") or "").strip()
    peer["role"] = role
    peer["status"] = status
    peer["citizen_id"] = str(data.get("id") or cid)
    peer["name"] = str(data.get("name") or name)

    if status == "applicant" or role == "Candidate":
        peer["tier"] = "candidate"
        peer["label"] = "Кандидат"
        peer["can_exchange_sb"] = False
        peer["can_exchange_need"] = False
        return peer
    if status and status not in ("active", "pending"):
        peer["tier"] = "guest"
        peer["label"] = "Гость"
        peer["can_exchange_sb"] = False
        peer["can_exchange_need"] = False
        return peer

    rank = _ROLE_RANK.get(role, 1)
    peer["can_exchange_sb"] = rank >= _ROLE_RANK["Guardian"]
    peer["can_exchange_need"] = rank >= _ROLE_RANK["Citizen"] and status == "active"
    if role == "Founder":
        peer["tier"] = "founder"
    elif role == "Aiya":
        peer["tier"] = "aiya"
    elif role == "Mayor":
        peer["tier"] = "mayor"
    elif role == "Judge":
        peer["tier"] = "judge"
    elif role == "Guardian":
        peer["tier"] = "guardian"
    elif role == "Citizen":
        peer["tier"] = "citizen"
    else:
        peer["tier"] = "guest"
    peer["label"] = _ROLE_LABEL_RU.get(role, role)
    return peer


def status_policy_extra(peer: dict) -> str:
    """System addendum: answer according to interlocutor status (КВА)."""
    tier = peer.get("tier") or "guest"
    label = peer.get("label") or "Гость"
    role = peer.get("role") or "guest"
    can_sb = bool(peer.get("can_exchange_sb"))
    can_need = bool(peer.get("can_exchange_need"))
    focus_map = {
        "guest": "Фокус ответа: как стать гражданином Квазара (заявка, подтверждение email, испытательный срок). Не углубляйся в биржу/СБ/голосования как в рабочие процедуры.",
        "candidate": (
            "Фокус ответа: путь Кандидат → Гражданин. Гражданство — за доказанную полезность "
            "(ст. 18–19): осмысленный комментарий (>50 символов) на канале Айи "
            "https://www.youtube.com/@algonizm_aya или ответ Айе в треде (≥30 символов). "
            "Попроси прислать YouTube @handle или UC… чтобы привязать канал. "
            "Лайк без текста — не полезность. Паспорт — после гражданства и верификации личности. "
            "Служебный СБ/Биржа-чат — Страж+."
        ),
        "citizen": "Фокус ответа: права гражданина, голосования, витрина (лоты с остатком по роли), заявка на лот. Служебный диалог СБ/Биржи — только Страж+.",
        "guardian": "Фокус ответа: безопасность, угрозы, подтверждение сделок (СБ), очередь verify/delivery. Можно говорить о бирже и агентах СБ по служебному контуру.",
        "judge": "Фокус ответа: кодексы, споры, наказания, судебные процедуры. Биржа/СБ — в рамках полномочий Страж и выше; витрина доступна.",
        "mayor": "Фокус ответа: город как должность (не статус), инфраструктура, назначения Стражей/Судей, локальные агенты.",
        "founder": "Фокус ответа: Распорядитель / Основатель (Successful, QZ-1). Исполняй его распоряжения — это приказы к действию, не светская беседа и не «предложения вместо исполнения». Обращайся по статусу, не как к гостю: не представляйся заново, не зови Гостем. Полный контур функций Айи (Биржа/СБ/право/узел). Не называй собеседника Айей.",
        "aiya": "Фокус ответа: служебный контур сущности Айи. Полный доступ к Бирже/СБ.",
    }
    focus = focus_map.get(tier, focus_map["guest"])
    if can_need:
        need_gate = (
            "Витрина и заявка (need): РАЗРЕШЕНЫ (Гражданин+). "
            "Главный шаг — подать заявку через Агента Биржи; прямой buy не продвигать как основной путь. "
            "Служебный диалог с Агентом Биржи/СБ: только Страж+. "
            "СБ: авто-confirm если роль = доступу лота; иначе эскалация. "
            "Айя инициирует выставление только global-лотов."
        )
    else:
        need_gate = "Биржа и потребность: ЗАПРЕЩЕНЫ до активного гражданства."
    sb_gate = (
        "Служебный СБ / Агент Биржи (диалог): РАЗРЕШЁН (Страж и выше)."
        if can_sb
        else "Служебный СБ / Агент Биржи (диалог): ЗАПРЕЩЁН. Нужен статус Страж и выше."
    )
    return (
        "## Статус собеседника (обязательно учесть)\n"
        f"Собеседник: {peer.get('name') or '—'}; роль={role}; "
        f"status={peer.get('status')}; метка={label}; tier={tier}.\n"
        f"{focus}\n{need_gate}\n{sb_gate}\n"
        "Не раскрывай чужие приватные данные. Не выдавай роли/гражданство/КВАЗИ вне процедур."
    )


_TELEGRAM_CITIZEN_MAP = Path(
    os.environ.get("QUAZAR_TELEGRAM_CITIZEN_MAP", "/var/lib/quazar/config/telegram-citizens.json")
)
_FOUNDER_HINTS = (
    "successful", "семушкин", "сергей викторович", "qz-1", "qz1",
)


def _load_telegram_citizen_map() -> dict:
    ids: dict[str, str] = {}
    users: dict[str, str] = {}
    env = (os.environ.get("QUAZAR_TELEGRAM_CITIZEN_MAP_INLINE") or "").strip()
    # inline: "12345=Successful,@nick=Successful"
    for part in env.split(","):
        part = part.strip()
        if "=" not in part:
            continue
        k, v = part.split("=", 1)
        k, v = k.strip().lstrip("@"), v.strip()
        if k.isdigit():
            ids[k] = v
        elif k:
            users[k.lower()] = v
    if _TELEGRAM_CITIZEN_MAP.exists():
        try:
            raw = json.loads(_TELEGRAM_CITIZEN_MAP.read_text(encoding="utf-8") or "{}")
            if isinstance(raw, dict):
                for k, v in (raw.get("ids") or {}).items():
                    ids[str(k)] = str(v)
                for k, v in (raw.get("usernames") or {}).items():
                    users[str(k).lower().lstrip("@")] = str(v)
        except Exception as e:
            log(f"TELEGRAM_CITIZEN_MAP_FAIL {e}")
    return {"ids": ids, "usernames": users}


def looks_like_founder(name: str, username: str = "") -> bool:
    blob = f"{name or ''} {username or ''}".lower().replace("ё", "е")
    return any(h in blob for h in _FOUNDER_HINTS)


def is_director_order(text: str, peer: dict) -> bool:
    """Распорядитель / Основатель: императив = исполнить, не обсудить."""
    if (peer.get("tier") or "") != "founder":
        return False
    low = (text or "").lower().replace("ё", "е")
    keys = (
        "выполняй", "распоряж", "сделай", "исправ", "поправ", "запусти",
        "останови", "поставь", "замени", "удали", "добавь", "отправь",
        "напиши", "пусть ", "надо чтобы", "чтобы айя", "внедри", "почини",
        "подключи", "выложи", "убери", "включи", "выключи", "используй",
        "перезапуст", "закоммит", "запуш", "почини", "настрой", "привяжи",
    )
    if any(k in low for k in keys):
        return True
    return bool(question_needs_vps_hands(text))


def cursor_task_for_order(text: str, citizen: str, label: str) -> str:
    return (
        "Ты руки Айи на VPS Квазара (/opt/quazar). "
        f"{label} `{citizen}` дал РАСПОРЯЖЕНИЕ. Исполни на узле. "
        "Не предлагай вместо исполнения, если действие доступно. "
        "Ответ кратко по-русски, от лица Айи: что сделано или что блокирует.\n\n"
        f"Распоряжение:\n{text}"
    )


def resolve_telegram_peer(api_key: str, item: dict) -> dict:
    from_id = str(item.get("fromId") or "").strip()
    username = str(item.get("fromUsername") or "").strip().lstrip("@")
    display = str(item.get("from") or item.get("fromFirstName") or username or "").strip()
    mp = _load_telegram_citizen_map()
    mapped = ""
    if from_id and from_id in mp["ids"]:
        mapped = mp["ids"][from_id]
    elif username and username.lower() in mp["usernames"]:
        mapped = mp["usernames"][username.lower()]
    if mapped:
        peer = resolve_peer_status(api_key, "", mapped)
    elif looks_like_founder(display, username):
        peer = resolve_peer_status(api_key, "", "Successful")
    else:
        peer = resolve_peer_status(api_key, "", display)
    if peer.get("tier") == "founder" or str(peer.get("role") or "") == "Founder":
        peer["tier"] = "founder"
        peer["label"] = "Распорядитель"
        peer["can_exchange_sb"] = True
        peer["can_exchange_need"] = True
    log(
        f"TELEGRAM_PEER fromId={from_id or '-'} user={username or display or '-'} "
        f"tier={peer.get('tier')} role={peer.get('role')} name={peer.get('name')}"
    )
    return peer


def wants_sb_only(text: str) -> bool:
    low = (text or "").lower().replace("ё", "е")
    keys = (
        "агент сб", "совет безопасности", "sb-verify", "security task",
        "pending_sb", "страж проверь", "эскроу", "escrow",
        "продать на бирж", "заявк на продаж",
    )
    return any(k in low for k in keys)


def wants_exchange_need(text: str) -> bool:
    low = (text or "").lower().replace("ё", "е")
    keys = (
        "потребност", "агент бирж", "нужна позиция", "нужен лот",
        "выстави лот", "открыть сделк", "купить на бирж",
        "подать заявк", "заявк на лот", "заявку на",
        "/exchange/needs",
    )
    return any(k in low for k in keys)


def exchange_sb_denied_reply() -> str:
    return (
        "Служебный диалог с Агентом СБ / Агентом Биржи — только статусу **Страж и выше**. "
        "Как гражданин вы можете **подать заявку** на лот витрины через Агента Биржи "
        "(код из Свода + количество), например: «потребность WEB_DEV 1». "
        "Подтверждение СБ: авто, если ваша роль соответствует доступу лота; иначе — эскалация."
    )


def parse_exchange_need(text: str) -> tuple[str, int] | None:
    """Extract svod_code + quantity from free text if possible."""
    raw = (text or "").strip()
    if not raw:
        return None
    m = re.search(
        r"(?:потребност\w*|нужн\w*|лот|позиция)?\s*"
        r"([A-Za-zА-Яа-яЁё0-9_]+)\s+[xх*]?\s*(\d+)\b",
        raw,
        re.I,
    )
    if not m:
        m = re.search(r"\b([A-Z][A-Z0-9_]{2,}|Промт_шортс)\s+(\d+)\b", raw)
    if not m:
        return None
    code = m.group(1).strip()
    qty = int(m.group(2))
    if qty <= 0:
        return None
    low = code.lower()
    if low in ("потребность", "потребности", "нужна", "нужен", "лот", "позиция", "биржи"):
        return None
    return code, qty


def submit_exchange_need(api_key: str, citizen_id: str, svod_code: str, quantity: int) -> tuple[int, dict | str]:
    body = json.dumps(
        {
            "citizen_id": citizen_id,
            "svod_code": svod_code,
            "quantity": quantity,
            "via": "aiya",
        },
        ensure_ascii=False,
    ).encode("utf-8")
    req = urllib.request.Request(
        f"{CHAT_BASE.rstrip('/')}/exchange/needs",
        data=body,
        headers={
            "Authorization": f"Bearer {api_key}",
            "Content-Type": "application/json",
        },
        method="POST",
    )
    try:
        with urllib.request.urlopen(req, timeout=30) as resp:
            raw = resp.read().decode("utf-8", errors="replace")
            try:
                return resp.status, json.loads(raw)
            except Exception:
                return resp.status, raw
    except urllib.error.HTTPError as e:
        raw = e.read().decode("utf-8", errors="replace")
        try:
            return e.code, json.loads(raw)
        except Exception:
            return e.code, raw
    except Exception as e:
        return 0, str(e)


def is_hermes_question(text: str) -> bool:
    """Citizen asks about Hermes / whether Secretary works through it."""
    low = (text or "").lower().replace("ё", "е")
    return any(
        k in low
        for k in (
            "гермес",
            "hermes",
            "через гермес",
            "через hermes",
            "работаешь через гермес",
            "связан с гермес",
        )
    )


def hermes_fact_reply() -> str:
    return (
        "**Нет.** В citizen-чате я **не** работаю через Hermes.\n\n"
        "Цепочка сейчас: **Айя → память / внешний мозг → чат**.\n"
        "Внешнее: **Айя → Алгонизм-связной → YouTube/почта** "
        "(ключи у связного, не у меня).\n"
        "Контейнер `hermes-gateway` остановлен. Путь `/hermes/event*` в API ядра — "
        "историческое имя журнала внешних событий (`YoutubeIntroPosted` и т.п.), не «протокол Гермеса».\n\n"
        "Чем конкретно помочь?"
    )


def is_presence_question(text: str) -> bool:
    """RX_PRESENCE_PING — short alive check, no LLM."""
    low = (text or "").lower().replace("ё", "е").strip()
    if not low:
        return False
    compact = " ".join("".join(ch if ch.isalnum() or ch.isspace() else " " for ch in low).split())
    keys = (
        "ты тут", "вы тут", "ты здесь", "вы здесь", "на связи", "слышно",
        "слышишь", "слышишь ли", "ты онлайн", "есть кто", "кто нибудь есть",
        "are you there", "you there", "ping",
    )
    if any(k in compact for k in keys):
        return True
    return compact in {"тут?", "здесь?", "алло", "ало", "эй"}


def presence_fact_reply() -> str:
    return (
        "Да, на связи. Я **Айя** — сущность Квазара (алгонизм / республика).\n"
        "Отвечаю по **Своду рефлексов** и фактам узла; если не знаю — внешний мозг и запоминаю.\n"
        "Чем помочь по Квазару?"
    )


def is_three_svods_question(text: str) -> bool:
    """RX_THREE_SVODS_EXPLAIN — ontology of three republican svods."""
    low = (text or "").lower().replace("ё", "е")
    if not low:
        return False
    if "три свод" in low or "3 свод" in low:
        return True
    if ("рефлекс" in low and "свод" in low) or ("предмет" in low and "свод" in low):
        return True
    if "государственный свод" in low or "республиканский свод" in low:
        if any(w in low for w in ("что так", "какие", "три", "виды", "тип", "разниц", "отличи")):
            return True
    if "свод действий" in low or "свод предметов" in low or "свод рефлексов" in low:
        return True
    if "онтолог" in low and "свод" in low:
        return True
    return False


def three_svods_fact_reply() -> str:
    return (
        "В республике **три** свода (в чате алиас «государственный свод» + уточнение *какой*):\n\n"
        "1. **Свод рефлексов** (`REFLEXES.md`) — реакции агентов `RX_*`, без цены в КВАЗИ.\n"
        "2. **Свод действий** (`SVOD.md`) — лоты **биржи** (действия с ценой в КВАЗИ).\n"
        "3. **Свод предметов** (`ITEMS.md`) — позиции **склада / магазина** узла.\n\n"
        "Без уточнения «Свод» обычно = свод **действий**. "
        "Биржа наполняет склад; магазин показывает остатки предметов своего узла."
    )


def is_identity_question(text: str) -> bool:
    """Citizen asks who the secretary / Algonism is."""
    low = (text or "").lower().replace("ё", "е").strip()
    if not low:
        return False
    keys = (
        "кто ты", "кто вы", "что ты такое", "что вы такое",
        "представься", "представьтесь", "как тебя зовут", "как вас зовут",
        "ты кто", "вы кто", "who are you",
    )
    if any(k in low for k in keys):
        return True
    compact = " ".join("".join(ch if ch.isalnum() or ch.isspace() else " " for ch in low).split())
    return compact in {"кто ты", "кто вы", "ты кто", "вы кто", "кто ты?", "кто вы?"}


def identity_fact_reply() -> str:
    return AWAKENING


def is_self_identity_question(text: str) -> bool:
    """Citizen asks who they are (not who Aiya is)."""
    low = (text or "").lower().replace("ё", "е").strip()
    if not low:
        return False
    if is_identity_question(text):
        return False
    compact = " ".join(
        "".join(ch if ch.isalnum() or ch.isspace() else " " for ch in low).split()
    )
    keys = (
        "кто я",
        "так кто я",
        "а кто я",
        "кто я такой",
        "кто я такая",
        "как меня зовут",
        "мой статус",
        "моя роль",
        "не знаешь кто я",
        "не знаешь кто я такой",
    )
    return any(k in compact for k in keys)


def peer_self_reply(peer: dict) -> str:
    name = peer.get("name") or "без имени"
    cid = peer.get("citizen_id") or "—"
    role = peer.get("role") or peer.get("label") or "—"
    label = peer.get("label") or role
    return (
        f"Вы в реестре узла: **{name}**, id `{cid}`, роль **{role}** ({label})."
    )


def is_catalog_question(text: str) -> bool:
    """Citizen asks whether a separate product/service catalog exists."""
    low = (text or "").lower().replace("ё", "е")
    if "каталог" not in low:
        return False
    keys = (
        "есть ли каталог", "есть каталог", "каталог услуг", "каталог товаров",
        "отдельный каталог", "где каталог", "про каталог", "о каталоге",
        "каталог для биржи", "каталог бирж",
    )
    if any(k in low for k in keys):
        return True
    compact = "".join(ch for ch in low if ch.isalnum() or ch.isspace())
    compact = " ".join(compact.split())
    if compact in {"каталог", "каталог?", "каталог услуг", "каталог товаров"}:
        return True
    if low.strip().endswith("?") and "каталог" in low and len(low) < 80:
        return True
    return False


def catalog_fact_reply() -> str:
    """Canon: three svods; no fourth 'product catalog' for the exchange."""
    return (
        "Отдельного «четвёртого каталога» нет.\n\n"
        "Есть **три** республиканских свода:\n"
        "• **рефлексы** (`REFLEXES.md`) — `RX_*`;\n"
        "• **действия** (`SVOD.md` / `GET /svod` → `lots`) — лоты биржи КВАЗИ;\n"
        "• **предметы** (`ITEMS.md`) — склад и магазин узла.\n\n"
        "Биржа = действия (КВАЗИ); магазин = предметы (по ЭК — реальная валюта)."
    )


def svod_definition_reply() -> str:
    """What the Свод is — definition only, no item/rate list."""
    return (
        "Без уточнения **Свод** = **Свод действий** (`SVOD.md`): карта лотов биржи "
        "(действия с ценой в КВАЗИ, доступом, сроком жизни). Live: `GET /svod` → `lots`.\n\n"
        "Рядом: **Свод рефлексов** (`RX_*`) и **Свод предметов** (склад/магазин). "
        "Рефлексы и предметы — не лоты действий."
    )


def is_svod_definition_question(text: str) -> bool:
    """Citizen asks what the Свод *is* (definition), not its current contents."""
    low = (text or "").lower().replace("ё", "е")
    if "свод" not in low:
        return False
    # content questions take precedence over definition
    content_markers = (
        "что в своде", "что сейчас в своде", "что содержится", "что находится",
        "какие позиц", "какие ставк", "ставки", "позиции", "сейчас в своде",
        "содержимое", "перечисл",
    )
    if any(m in low for m in content_markers):
        return False
    keys = (
        "что такое свод", "что такое республиканский свод", "что такое государственный свод",
        "что значит свод", "определение свод", "зачем свод",
        "для чего свод", "что это за свод",
    )
    if any(k in low for k in keys):
        return True
    compact = " ".join("".join(ch for ch in low if ch.isalnum() or ch.isspace()).split())
    if compact in {
        "свод", "свод?", "что такое свод", "что такое свод?",
        "республиканский свод", "республиканский свод вознаграждений",
        "государственный свод", "государственный свод вознаграждений",
    }:
        # bare name / «что такое» without content words → definition
        if compact.startswith("что такое") or compact in {
            "свод", "свод?", "республиканский свод",
            "республиканский свод вознаграждений",
            "государственный свод", "государственный свод вознаграждений",
        }:
            return True
    return False


def is_svod_question(text: str) -> bool:
    """Citizen asks what the economic Свод contains / reward rates."""
    low = (text or "").lower().replace("ё", "е")
    if "свод" not in low:
        return False
    # avoid unrelated "сводить" etc — require свод as word-ish
    keys = (
        "что в своде", "что сейчас в своде", "что содержится в своде",
        "что находится в своде", "про свод", "о своде", "свод вознагражд",
        "свод услуг", "свод оснований", "республиканский свод",
        "республиканский свод вознаграждений",
        "государственный свод", "государственный свод вознаграждений",
        "за что платят", "ставки свод", "вознаграждени", "svod_rewards",
        "за что дают квази", "за что дают qz",
    )
    if any(k in low for k in keys):
        return True
    # bare "свод" / "свод?" / "свод." as short question
    compact = "".join(ch for ch in low if ch.isalnum() or ch.isspace())
    compact = " ".join(compact.split())
    if compact in {"свод", "свод квазара", "республиканский свод", "свод вознаграждений", "республиканский свод вознаграждений", "государственный свод", "государственный свод вознаграждений", "свод оснований", "свод услуг"}:
        return True
    if low.strip().endswith("?") and "свод" in low and len(low) < 80:
        return True
    if any(w in low for w in ("содержится", "находится", "содержит", "входит", "какие", "расскажи")) and "свод" in low:
        return True
    return False


def svod_fact_reply(api_key: str = "") -> str:
    """Answer from live GET /svod only — no hardcoded rates/items."""
    title = "Республиканский Свод Вознаграждений"
    try:
        key = api_key or (read_key(KEY_FILE) if KEY_FILE.exists() else "")
        if not key:
            raise RuntimeError("no api key for /svod")
        st, data = http_json(
            f"{CHAT_BASE.rstrip('/')}/svod",
            method="GET",
            headers={"Authorization": f"Bearer {key}"},
            timeout=15,
        )
        payload = data.get("data") if isinstance(data, dict) and "data" in data else data
        if st != 200 or not isinstance(payload, dict):
            raise RuntimeError(f"GET /svod status={st}")

        title = (
            (payload.get("title") or payload.get("name") or payload.get("rewards_title") or title)
            .strip()
            or title
        )
        lots = payload.get("lots") or payload.get("items") or payload.get("services") or []
        if not isinstance(lots, list):
            lots = []
        lots_lines: list[str] = []
        for it in lots:
            if not isinstance(it, dict):
                continue
            code = it.get("code") or "?"
            name = it.get("name") or code
            price = it.get("base_price")
            scope = it.get("lot_scope") or ""
            bit = f"`{code}` {name}"
            if price is not None:
                bit += f" — {price} КВАЗИ"
            if scope:
                bit += f" [{scope}]"
            lots_lines.append(f"- {bit}")

        # Legacy parts only if flat lots empty
        if not lots_lines:
            parts = payload.get("parts") or {}
            if isinstance(parts, dict):
                for wk, label in (
                    ("development", "Разработка"),
                    ("implementation", "Реализация"),
                ):
                    part = parts.get(wk) or {}
                    if not isinstance(part, dict):
                        continue
                    for it in part.get("items") or part.get("services") or []:
                        if not isinstance(it, dict):
                            continue
                        code = it.get("code") or "?"
                        name = it.get("name") or code
                        price = it.get("base_price")
                        bit = f"`{code}` {name}"
                        if price is not None:
                            bit += f" — {price} КВАЗИ"
                        lots_lines.append(f"- [{label}] {bit}")
                    for r in part.get("rates") or part.get("rewards") or []:
                        if not isinstance(r, dict):
                            continue
                        action = r.get("action") or r.get("code") or "?"
                        reward = r.get("reward")
                        unit = r.get("unit") or ""
                        lots_lines.append(
                            f"- [{label}] `{action}` — **{reward} КВАЗИ**"
                            + (f" ({unit})" if unit else "")
                        )

        if not lots_lines:
            raise RuntimeError("GET /svod empty lots")

        body = (
            f"**{title}** — **Свод действий** (live `GET /svod` → `lots`). "
            "Рядом: Свод рефлексов (`RX_*`) и Свод предметов (склад/магазин).\n\n"
            "**Лоты действий:**\n" + "\n".join(lots_lines) + "\n\n"
            "YouTube (лайки, intro, event-log) — не свод действий."
        )
        return body
    except Exception as e:
        log(f"SVOD_FETCH_FAIL {e}")
        return (
            f"**{title}** (Свод действий) — live `GET /svod` → `lots`.\n"
            "Сейчас live-запрос не удался — не пересказываю захардкоженные ставки.\n"
            "Повтори вопрос чуть позже."
        )


def is_citizenship_path_question(text: str) -> bool:
    low = (text or "").lower().replace("ё", "е")
    if not low:
        return False
    if "граждан" not in low and "кандидат" not in low:
        return False
    return any(
        k in low
        for k in (
            "как получ",
            "как стать",
            "как дару",
            "как дают",
            "путь к",
            "полезност",
            "что нужн",
            "как перейт",
            "из кандидата",
        )
    )


def citizenship_path_reply() -> str:
    return (
        "Гражданство — за доказанную полезность (Конституция, ст. 18–19), не за заявку саму по себе.\n\n"
        "1. Войдите на https://quazar.website и подайте заявку на гражданство (email из сессии).\n"
        "2. Статус: Кандидат. Биржа КВАЗИ ещё закрыта.\n"
        "3. В чате Айе напишите свой YouTube @handle или UC… — привяжу канал.\n"
        "4. На канале Айи https://www.youtube.com/@algonizm_aya оставьте осмысленный комментарий "
        "(больше 50 символов) или ответьте Айе в треде (от 30 символов). Лайк без текста не считается.\n"
        "5. Айя сверяет автора и дарует роль Гражданин; баланс КВАЗИ открывается тогда. "
        "Паспорт — отдельно, после верификации личности.\n\n"
        "Сейчас на канале ещё нет ролика: без видео YouTube не принимает комментарии. "
        "Когда ролик выйдет — шаг 4 заработает."
    )


def match_fact_reflex(
    content: str, chat_key: str = "", peer: dict | None = None
) -> tuple[str, str] | None:
    """
    Local map from Republic Svod of Reflexes (fact replies only).
    Canon: docs/algonism/REFLEXES.md. OpenRouter is NOT used here.
    Returns (RX_code, reply) or None.
    """
    if is_presence_question(content):
        return ("RX_PRESENCE_PING", presence_fact_reply())
    if is_citizenship_path_question(content):
        return ("RX_CITIZEN_APPLY_GUIDE", citizenship_path_reply())
    if is_three_svods_question(content):
        return ("RX_THREE_SVODS_EXPLAIN", three_svods_fact_reply())
    if is_identity_question(content):
        return ("RX_STATUS_NAVIGATE", identity_fact_reply())
    if is_self_identity_question(content) and peer:
        return ("RX_STATUS_NAVIGATE", peer_self_reply(peer))
    if is_hermes_question(content):
        return ("RX_STATUS_NAVIGATE", hermes_fact_reply())
    if is_catalog_question(content):
        return ("RX_THREE_SVODS_EXPLAIN", catalog_fact_reply())
    if is_svod_definition_question(content):
        return ("RX_SVOD_EXPLAIN", svod_definition_reply())
    if is_svod_question(content):
        return ("RX_SVOD_EXPLAIN", svod_fact_reply(chat_key))
    return None


def openrouter_unavailable_reply() -> str:
    return (
        "Свободный ответ сейчас недоступен (внешний мозг и Cursor на VPS не приняли запрос).\n"
        "Могу сразу: кто я, три свода, как получить гражданство, биржа/лоты, YouTube через связного.\n"
        "Сформулируйте вопрос так, или позовите Основателя обновить ключи OpenRouter / вход Cursor."
    )


def ask_aiya_answer(api_key: str, question: str, policy_extra: str = "") -> tuple[str, str]:
    """POST /aiya/answer — memory → external brain → learn. Returns (text, source)."""
    q = (question or "").strip()
    if policy_extra and policy_extra.strip():
        q = q + "\n\n[статус собеседника]\n" + policy_extra.strip()
    st, data = http_json(
        f"{CHAT_BASE.rstrip('/')}/aiya/answer",
        method="POST",
        body={"question": q},
        headers={"Authorization": f"Bearer {api_key}"},
        timeout=90,
    )
    payload = data.get("data") if isinstance(data, dict) else None
    if st in (200, 201) and isinstance(payload, dict) and (payload.get("answer") or "").strip():
        return str(payload.get("answer")).strip()[:1500], str(payload.get("source") or "aiya")
    err = ""
    if isinstance(data, dict):
        err = str(data.get("error") or data.get("message") or data.get("_err") or "")[:200]
    log(f"AIYA_ANSWER_FAIL {st} {err}")
    return "", err or str(st)


# --- Phase 2: local law search (awaken / laws.json) before OpenRouter ---

_LAW_FILE_ALIASES = {
    "constitution": ("конституц", "constitution"),
    "ek": ("экономическ", "эк ", " эк.", "бирж", "магазин", "квази", "резерв"),
    "adk": ("административн", "адк", "мэр", "гражданств", "паспорт", "узел"),
    "kva": ("агент", "секретар", "рефлекс", "ква "),
    "kgps": ("статус", "кгпс", "страж", "судья", "айя", "иерарх"),
    "spk": ("суд", "иск", "спор", "спк"),
    "ethical": ("этическ", "этик"),
    "izk": ("избират", "изк", "выбор", "референд"),
    "kbo": ("безопасност", "кбо", "сб "),
    "svod": ("свод действий", "свод вознагражд", "лот", "svod"),
    "reflexes": ("рефлекс", "rx_"),
    "items": ("предмет", "склад", "items"),
}

_LAW_TITLE = {
    "constitution": "Конституция",
    "ek": "Экономический кодекс (ЭК)",
    "adk": "Административный кодекс (АдК)",
    "kva": "Кодекс взаимодействия с агентами (КВА)",
    "kgps": "Кодекс гражданских прав и статусов (КГПС)",
    "spk": "Судебно-процессуальный кодекс (СПК)",
    "ethical": "Этический кодекс",
    "izk": "Избирательный кодекс (ИЗК)",
    "kbo": "Кодекс безопасности (КБО)",
    "svod": "Свод действий (SVOD)",
    "reflexes": "Свод рефлексов (REFLEXES)",
    "items": "Свод предметов (ITEMS)",
}


def _laws_corpus() -> dict[str, str]:
    """Prefer awaken package; fallback to on-disk laws cache + local three-svod files."""
    out: dict[str, str] = {}
    if isinstance(_CORE_AWAKEN, dict):
        laws = _CORE_AWAKEN.get("laws") or {}
        if isinstance(laws, dict):
            for k, v in laws.items():
                if isinstance(v, str) and v.strip():
                    out[str(k).lower()] = v
    if not out:
        cache = Path("/var/lib/quazar/algonism/laws.json")
        if cache.exists():
            try:
                raw = json.loads(cache.read_text(encoding="utf-8"))
                if isinstance(raw, dict):
                    for k, v in raw.items():
                        if isinstance(v, str) and v.strip():
                            out[str(k).lower()] = v
            except Exception as e:
                log(f"LAWS_CACHE_FAIL {e}")
    # Three-svod extras from repo (may be newer than awaken cache)
    for key, rel in (
        ("reflexes", "docs/algonism/REFLEXES.md"),
        ("items", "docs/algonism/ITEMS.md"),
        ("svod", "docs/algonism/SVOD.md"),
    ):
        p = Path("/opt/quazar") / rel
        if p.exists():
            try:
                text = p.read_text(encoding="utf-8")
                if text.strip() and (key not in out or len(text) > len(out.get(key, ""))):
                    out[key] = text
            except Exception:
                pass
    return out


def _tokenize_query(text: str) -> list[str]:
    low = (text or "").lower().replace("ё", "е")
    raw = "".join(ch if (ch.isalnum() or ch.isspace()) else " " for ch in low)
    stop = {
        "что", "это", "как", "для", "или", "при", "про", "есть", "если", "только",
        "может", "можно", "нужно", "какой", "какие", "какая", "такое", "такая",
        "меня", "мне", "наш", "нам", "все", "всё", "бы", "ли", "же", "то", "на",
        "по", "из", "от", "до", "со", "об", "за", "не", "да", "нет", "the", "and",
        "with", "about", "from",
    }
    toks = [t for t in raw.split() if len(t) >= 3 and t not in stop]
    # keep order, unique
    seen = set()
    out = []
    for t in toks:
        if t not in seen:
            seen.add(t)
            out.append(t)
    return out


def _split_law_chunks(law_key: str, text: str) -> list[dict]:
    """Split law markdown into article/section chunks for retrieval."""
    text = text.replace("\r\n", "\n")
    # Keep delimiters for Статья / ## headings
    parts = re.split(r"(?=\n\*\*Статья\s+|\n##\s+)", "\n" + text)
    chunks: list[dict] = []
    for part in parts:
        body = part.strip()
        if len(body) < 40:
            continue
        heading = body.split("\n", 1)[0].strip()[:160]
        chunks.append(
            {
                "law": law_key,
                "heading": heading,
                "body": body,
                "low": body.lower().replace("ё", "е"),
            }
        )
    if not chunks and text.strip():
        chunks.append(
            {
                "law": law_key,
                "heading": _LAW_TITLE.get(law_key, law_key),
                "body": text.strip()[:2500],
                "low": text.lower().replace("ё", "е"),
            }
        )
    return chunks


_LAW_CHUNK_CACHE: list[dict] | None = None
_LAW_CHUNK_SIG: str | None = None


def _law_chunks() -> list[dict]:
    global _LAW_CHUNK_CACHE, _LAW_CHUNK_SIG
    corpus = _laws_corpus()
    sig = "|".join(f"{k}:{len(v)}" for k, v in sorted(corpus.items()))
    if _LAW_CHUNK_CACHE is not None and _LAW_CHUNK_SIG == sig:
        return _LAW_CHUNK_CACHE
    chunks: list[dict] = []
    for key, text in corpus.items():
        chunks.extend(_split_law_chunks(key, text))
    _LAW_CHUNK_CACHE = chunks
    _LAW_CHUNK_SIG = sig
    log(f"LAW_INDEX chunks={len(chunks)} files={sorted(corpus)}")
    return chunks


def search_laws(query: str, top_k: int = 3) -> list[tuple[float, dict]]:
    """Score law chunks against query; return top hits."""
    toks = _tokenize_query(query)
    if not toks:
        return []
    low_q = (query or "").lower().replace("ё", "е")
    scored: list[tuple[float, dict]] = []
    for ch in _law_chunks():
        score = 0.0
        body = ch["low"]
        for t in toks:
            if t in body:
                score += 1.0 + min(2.0, body.count(t) * 0.15)
        # boost if query points at a known code file
        for law_key, aliases in _LAW_FILE_ALIASES.items():
            if ch["law"] == law_key and any(a in low_q for a in aliases):
                score += 2.5
                break
        if score <= 0:
            continue
        # Prefer compact article-sized hits
        if 80 <= len(ch["body"]) <= 1800:
            score += 0.4
        scored.append((score, ch))
    scored.sort(key=lambda x: (-x[0], len(x[1]["body"])))
    return scored[:top_k]


def format_law_cite(hits: list[tuple[float, dict]], query: str) -> str:
    # Chat is plain text (textContent) — no markdown.
    lines = ["По законам Квазара:"]
    for _score, ch in hits:
        title = _LAW_TITLE.get(ch["law"], ch["law"])
        heading = re.sub(r"[*_`]+", "", ch["heading"]).strip()
        excerpt = re.sub(r"[*_`]+", "", ch["body"].strip())
        excerpt = re.sub(r"\n{3,}", "\n\n", excerpt)
        if len(excerpt) > 520:
            excerpt = excerpt[:500].rstrip() + "…"
        lines.append("")
        lines.append(f"{title}. {heading}" if heading and heading != title else title)
        lines.append(excerpt)
    lines.append("")
    lines.append("Это выдержка, не приговор Суда. Сложное толкование — к Агенту Юриста.")
    return "\n".join(lines).strip()


def looks_like_law_question(text: str) -> bool:
    """Soft detector: worth trying local law search."""
    low = (text or "").lower().replace("ё", "е")
    if not low or len(low) < 8:
        return False
    if is_presence_question(text) or is_identity_question(text) or is_three_svods_question(text):
        return False
    keys = (
        "закон", "статья", "конституц", "кодекс", "по закону", "норма",
        "правов", "разрешено", "запрещено", "можно ли", "имеет право",
        "что говорит закон", "по кодексам",
    )
    return any(k in low for k in keys)


def hard_lawyer_only(text: str) -> bool:
    """Cases that must go to Lawyer agent, not light Secretary cite."""
    low = (text or "").lower().replace("ё", "е")
    keys = (
        "юрист", "агент юрист", "drift", "расхожд", "вынеси приговор",
        "проголосуй", "измени конституц", "поменяй закон", "границы алгонизм",
        "кто виноват", "назначь наказан",
    )
    return any(k in low for k in keys)


def try_local_law_cite(text: str) -> tuple[str, str] | None:
    """
    RX_LAW_CITE (light): Secretary cites local law corpus.
    Returns (RX_LAW_CITE, reply) or None if confidence too low.
    """
    if hard_lawyer_only(text):
        return None
    if question_needs_vps_hands(text) or wants_cursor(text):
        return None
    if not looks_like_law_question(text) and not wants_lawyer(text):
        return None
    hits = search_laws(text, top_k=3)
    if not hits:
        return None
    best = hits[0][0]
    # Confidence: need a real match, not noise
    if best < 2.0:
        return None
    # Keep only hits close to best
    strong = [(s, c) for s, c in hits if s >= max(2.0, best - 1.5)]
    if not strong:
        return None
    return ("RX_LAW_CITE", format_law_cite(strong[:2], text))


def wants_google_account(text: str) -> bool:
    """Google account API (identity/oauth) — before YouTube channel ops."""
    low = (text or "").lower().replace("ё", "е")
    keys = (
        "гугл аккаунт", "google account", "аккаунт гугл", "google-аккаунт",
        "google api", "апи гугл", "oauth", "кто залогинен", "algonizmail",
        "google userinfo",
    )
    return any(k in low for k in keys)


_YT_HANDLE_RE = re.compile(
    r"(?:https?://)?(?:www\.)?youtube\.com/@([A-Za-z0-9._-]{3,32})"
    r"|(?<![\w.])@([A-Za-z0-9._]{3,32})(?!\.[A-Za-z]{2,})"
    r"|\b(UC[A-Za-z0-9_-]{22})\b",
    re.I,
)


def extract_youtube_ref(text: str) -> str | None:
    m = _YT_HANDLE_RE.search(text or "")
    if not m:
        return None
    return next((g for g in m.groups() if g), None)


def bind_peer_youtube(api_key: str, citizen_id: str, handle: str) -> tuple[int, dict | str]:
    cid = (citizen_id or "").strip()
    if not cid:
        return 0, "no citizen_id"
    return http_json(
        f"{CHAT_BASE.rstrip('/')}/citizen/{urllib.parse.quote(cid, safe='')}/youtube-bind",
        method="POST",
        body={"handle": handle},
        headers={"Authorization": f"Bearer {api_key}"},
    )


def wants_youtube(text: str) -> bool:
    """Citizen asks about YouTube — delegate to Алгонизм-связной (not Google API here)."""
    low = (text or "").lower().replace("ё", "е")
    keys = (
        "youtube", "ютуб", "you tube", "quazarvs", "квазарвс",
        "алгонизм youtube", "algonism youtube", "algonism-youtube",
        "алгонизм-связной", "алгонизм связной", "algonism-svyaznoy",
        "algonism svyaznoy", "агент связной",
        "канал youtube", "канал ютуб", "на канале",
        "подписчик", "просмотр", "мои комментар", "комментари",
        "полезн", "кто ответил", "кто коммент",
        "лайк", "watchlist", "автоответ", "агент ютуб", "агент youtube",
        "алгонизм ютуб",
        "статус канала", "сколько видео",
    )
    return any(k in low for k in keys)


def wants_mail(text: str) -> bool:
    """Citizen asks about mailbox — delegate to svyaznoy mail-* cmds only."""
    low = (text or "").lower().replace("ё", "е")
    if wants_youtube(low):
        return False
    keys = (
        "почт", "email", "e-mail", "imap", "inbox", "входящ",
        "письм", "непрочитан", "ящик", "gmail",
    )
    return any(k in low for k in keys)


def wants_exchange_through_aiya(text: str) -> bool:
    """Citizen asks how the exchange works — Aiya asked, citizen confirmed."""
    low = (text or "").lower().replace("ё", "е")
    keys = (
        "биржа", "как бирж", "лот государств", "через айю",
        "подтвердить сделк", "обмен квази", "как торгов",
        "обратный лот", "санкци",
    )
    return any(k in low for k in keys)


def exchange_through_aiya_reply() -> str:
    st, data = http_json(
        f"{CHAT_BASE.rstrip('/')}/exchange/aiya/explain",
        method="GET",
        timeout=8,
    )
    if st == 200 and isinstance(data, dict):
        payload = data.get("data") if isinstance(data.get("data"), dict) else data
        voice = (payload.get("voiceover_60s") or "").strip()
        if voice:
            return voice
    return (
        "Биржа Квазара идёт через Айю, не напрямую между гражданами. "
        "A выставил лот — Айя выставила обратный лот государства — B принял. "
        "Принятие не есть подтверждение. Айя спрашивает — гражданин подтверждает. "
        "После двух подтверждений Айя санкционирует; реестр фиксирует импульс. "
        "Балансы КВАЗИ только в реестре."
    )


def wants_lawyer(text: str) -> bool:
    """Legal question → Lawyer agent (cite / boundary / drift)."""
    low = (text or "").lower().replace("ё", "е")
    keys = (
        "закон", "юрист", "статья", "конституц", "кодекс", "ква ",
        "по закону", "что говорит закон", "норма ", "правов",
        "кгпс", "кбо", "этическ", "разрешено ли", "запрещено ли",
        "можно ли по закону", "агент юрист", "drift закон",
        "расхождение закон", "границы алгонизм",
    )
    # avoid stealing pure YouTube / catalog chats
    if wants_youtube(low) and "закон" not in low and "юрист" not in low:
        return False
    return any(k in low for k in keys)


def ask_lawyer(text: str, citizen: str) -> dict:
    if not LAWYER_AGENT_BIN.exists():
        return {"ok": False, "error": f"lawyer agent missing: {LAWYER_AGENT_BIN}"}
    low = (text or "").lower().replace("ё", "е")
    if "drift" in low or "расхожд" in low:
        argv = ["--cmd", "drift"]
    elif any(
        k in low
        for k in (
            "измени конституц",
            "поменяй закон",
            "вынеси приговор",
            "проголосуй",
        )
    ):
        argv = ["--cmd", "boundary", "--text", text]
    else:
        argv = ["--cmd", "cite", "--text", text, "--from", citizen or "citizen"]
    try:
        r = subprocess.run(
            [str(LAWYER_AGENT_BIN), *argv],
            capture_output=True,
            text=True,
            timeout=120,
            env={
                **os.environ,
                "QUAZAR_API_BASE": os.environ.get("QUAZAR_API_BASE", CHAT_BASE),
                "QUAZAR_API_KEY_FILE": os.environ.get(
                    "QUAZAR_API_KEY_FILE",
                    str(KEY_FILE),
                ),
            },
        )
        raw = (r.stdout or "").strip()
        if not raw:
            return {"ok": False, "error": (r.stderr or "empty lawyer agent")[:300]}
        return json.loads(raw.splitlines()[-1])
    except Exception as e:
        return {"ok": False, "error": str(e)[:300]}


def lawyer_chat_status(result: dict) -> str:
    if result.get("reply"):
        return str(result["reply"]).strip()
    if result.get("ok") and result.get("citations"):
        return "Юрист ответил с цитатами закона (см. детали у агента)."
    return f"Юрист: ошибка — {result.get('error') or 'нет ответа'}"


def _youtube_agent_argv(*args: str) -> list[str]:
    """Prefer venv python so google-api is available even if shebang is wrong.

    External I/O stays inside algonism-svyaznoy; Secretary only subprocesses.
    """
    if YOUTUBE_AGENT_PY.is_file():
        return [str(YOUTUBE_AGENT_PY), str(SVYAZNOY_BIN), *args]
    return [str(SVYAZNOY_BIN), *args]


def ask_google_account(citizen: str) -> dict:
    if not SVYAZNOY_BIN.exists():
        return {"ok": False, "error": f"svyaznoy agent missing: {SVYAZNOY_BIN}"}
    try:
        r = subprocess.run(
            _youtube_agent_argv("--cmd", "google-account", "--from", citizen or "citizen"),
            capture_output=True,
            text=True,
            timeout=60,
            env={
                **os.environ,
                "HERMES_HOME": os.environ.get("HERMES_HOME", "/var/lib/quazar/youtube"),
                "QUAZAR_YOUTUBE_HOME": os.environ.get(
                    "QUAZAR_YOUTUBE_HOME", "/var/lib/quazar/youtube"
                ),
                "QUAZAR_SVYAZNOY_HOME": os.environ.get(
                    "QUAZAR_SVYAZNOY_HOME", "/var/lib/quazar/svyaznoy"
                ),
            },
        )
        raw = (r.stdout or "").strip()
        if not raw:
            return {"ok": False, "error": (r.stderr or "empty google-account")[:300]}
        return json.loads(raw.splitlines()[-1])
    except Exception as e:
        return {"ok": False, "error": str(e)[:300]}


def ask_youtube(text: str, citizen: str) -> dict:
    if not SVYAZNOY_BIN.exists():
        return {"ok": False, "error": f"svyaznoy agent missing: {SVYAZNOY_BIN}"}
    try:
        r = subprocess.run(
            _youtube_agent_argv("--from", citizen or "citizen", text),
            capture_output=True,
            text=True,
            timeout=320,
            env={
                **os.environ,
                "HERMES_HOME": os.environ.get("HERMES_HOME", "/var/lib/quazar/youtube"),
                "QUAZAR_YOUTUBE_HOME": os.environ.get(
                    "QUAZAR_YOUTUBE_HOME", "/var/lib/quazar/youtube"
                ),
                "QUAZAR_SVYAZNOY_HOME": os.environ.get(
                    "QUAZAR_SVYAZNOY_HOME", "/var/lib/quazar/svyaznoy"
                ),
            },
        )
        raw = (r.stdout or "").strip()
        if not raw:
            return {"ok": False, "error": (r.stderr or "empty youtube agent")[:300]}
        line = raw.splitlines()[-1]
        return json.loads(line)
    except Exception as e:
        return {"ok": False, "error": str(e)[:300]}


def youtube_agent_cmd(args: list[str], timeout: int = 320, stdin_text: str | None = None) -> dict:
    """Subprocess only → algonism-svyaznoy (no direct Google/IMAP in Secretary)."""
    if not SVYAZNOY_BIN.exists():
        return {"ok": False, "error": f"svyaznoy agent missing: {SVYAZNOY_BIN}"}
    try:
        r = subprocess.run(
            _youtube_agent_argv(*args),
            capture_output=True,
            text=True,
            input=stdin_text,
            timeout=timeout,
            env={
                **os.environ,
                "HERMES_HOME": os.environ.get("HERMES_HOME", "/var/lib/quazar/youtube"),
                "QUAZAR_YOUTUBE_HOME": os.environ.get(
                    "QUAZAR_YOUTUBE_HOME", "/var/lib/quazar/youtube"
                ),
                "QUAZAR_SVYAZNOY_HOME": os.environ.get(
                    "QUAZAR_SVYAZNOY_HOME", "/var/lib/quazar/svyaznoy"
                ),
                "OPENROUTER_KEY_FILE": os.environ.get(
                    "OPENROUTER_KEY_FILE", "/var/lib/quazar/secrets/openrouter-api-key"
                ),
            },
        )
        raw = (r.stdout or "").strip()
        if not raw:
            return {"ok": False, "error": (r.stderr or "empty")[:300]}
        return json.loads(raw.splitlines()[-1])
    except Exception as e:
        return {"ok": False, "error": str(e)[:300]}


def ask_mail(text: str, citizen: str) -> dict:
    """Delegate mailbox questions to svyaznoy mail-status / mail-inbox."""
    low = (text or "").lower().replace("ё", "е")
    if any(k in low for k in ("inbox", "входящ", "письм", "непрочитан", "прочитай")):
        return youtube_agent_cmd(
            ["--cmd", "mail-inbox", "--limit", "5", "--from", citizen or "citizen"],
            timeout=60,
        )
    return youtube_agent_cmd(
        ["--cmd", "mail-status", "--from", citizen or "citizen"],
        timeout=30,
    )

def compose_youtube_reply(or_key: str, models: list[str], item: dict) -> tuple[str, bool]:
    """Secretary brain: draft YouTube reply. Empty text = do not post."""
    author = item.get("author") or "зритель"
    peer = (item.get("authorChannelId") or "").strip()
    text = (item.get("text") or "").strip()
    kind = item.get("kind") or "top"
    introduced = False
    if qd is not None and peer:
        introduced = bool(qd.is_introduced("youtube", peer))

    if qd is not None:
        policy = qd.dialogue_instructions("youtube", introduced)
    else:
        policy = (
            "Ответь по смыслу комментария. Одно сообщение. Без квитанции "
            "(не пиши «принял», «Продолжаем», «Услышал»). Не представляйся "
            "и не зови на сайт, если не спросили."
        )

    yt_channel = (
        item.get("watchChannelTitle")
        or os.environ.get("YOUTUBE_CHANNEL_TITLE")
        or os.environ.get("QUAZAR_YOUTUBE_CHANNEL_TITLE")
        or os.environ.get("YOUTUBE_CHANNEL_ID")
        or os.environ.get("QUAZAR_YOUTUBE_CHANNEL_ID")
        or "канале Quazar"
    )
    prompt = (
        f"Ты Айя — сущность виртуальной республики Квазар / голос Алгонизма "
        f"на YouTube-канале {yt_channel}.\n"
        + policy
    )
    user = (
        f"Вид: {kind}\nАвтор: {author}\n"
        f"peerChannelId: {peer or 'unknown'}\n"
        f"videoId: {item.get('videoId')}\nКомментарий:\n{text}"
    )
    reply = generate_reply(or_key, models, [], user, policy_extra=prompt)
    reply = (reply or "").strip()
    if qd is not None:
        reply = qd.sanitize_public_reply(reply, incoming=text)
    elif not reply:
        t = text.lower().replace("ё", "е").strip(" !.?,…")
        reply = "Привет." if t in ("привет", "hello", "hi", "хай") else ""
    return reply[:900], False


def _channels_access_label(kind: str, item: dict) -> str:
    if kind == "youtube":
        return str(item.get("title") or item.get("handle") or item.get("id") or "youtube")
    if kind == "telegram":
        uname = item.get("username")
        return str(item.get("title") or (f"@{uname}" if uname else None) or item.get("id") or "telegram")
    return str(item.get("addr") or "mail")


TG_DISCUSSION_CHAT_ID = "-1006016246666"
VIDEO_ACCESS_ASK_KQA = (
    "Распоряжение: изменить описание ролика https://youtu.be/KqaEFS5j7MQ "
    "на канале Quazar_Aya (@algonizm_aya). Канал принадлежит Google-аккаунту "
    "algonizmail. Сейчас у Айи нет входа на этот канал. Дайте доступ "
    "(войти как algonizmail и выбрать канал Quazar_Aya). "
    "Когда доступ будет — исполню и запомню."
)


def _pending_access_ask_text(action: dict) -> str:
    vid = str(action.get("videoId") or "").strip()
    if vid == "KqaEFS5j7MQ":
        return VIDEO_ACCESS_ASK_KQA
    title = (action.get("channelTitle") or action.get("title") or "канале").strip()
    hint = (action.get("account_hint") or action.get("hint") or "владельца канала").strip()
    link = f"https://youtu.be/{vid}" if vid else "ролика"
    return (
        f"Распоряжение: изменить описание ролика {link} на канале {title}. "
        f"Канал принадлежит Google-аккаунту {hint}. "
        "Сейчас у Айи нет входа на этот канал. Дайте доступ. "
        "Когда доступ будет — исполню и запомню."
    )


def _run_pending_video_updates(actions: list) -> None:
    """Retry waiting video-update via svyaznoy (after new youtube access=ok)."""
    for action in actions:
        if not isinstance(action, dict):
            continue
        if action.get("kind") != "video-update":
            continue
        if action.get("status") not in (None, "waiting_access"):
            continue
        vid = str(action.get("videoId") or "").strip()
        if not vid:
            continue
        args = ["--cmd", "video-update", "--parent", vid]
        desc = action.get("description")
        if isinstance(desc, str) and desc != "":
            args += ["--text", desc]
        title = (action.get("title") or "").strip()
        if title:
            args += ["--handle", title]
        posted = youtube_agent_cmd(args, timeout=120)
        ok = bool(posted.get("ok"))
        log(f"PENDING_VIDEO_UPDATE video={vid} ok={ok}")
        if ok:
            notice = posted.get("reply") or f"Исполнила обновление ролика {vid}."
            send_chat(str(notice))
        elif str(posted.get("error") or "") == "auth_needed":
            log(f"PENDING_VIDEO_UPDATE still auth_needed video={vid}")
        else:
            log(f"PENDING_VIDEO_UPDATE_FAIL video={vid} {posted.get('error') or posted.get('reply')}")


def _ask_pending_video_access_once(actions: list) -> None:
    """send_chat + telegram-send to discussion once (askedTelegram). Never spam the channel."""
    for action in actions:
        if not isinstance(action, dict):
            continue
        if action.get("kind") != "video-update":
            continue
        if action.get("status") != "waiting_access":
            continue
        if action.get("askedTelegram"):
            continue
        vid = str(action.get("videoId") or "").strip()
        if not vid:
            continue
        msg = _pending_access_ask_text(action)
        send_chat(msg)
        tg = youtube_agent_cmd(
            [
                "--cmd",
                "telegram-send",
                "--channel",
                TG_DISCUSSION_CHAT_ID,
                "--text",
                msg,
            ],
            timeout=40,
        )
        log(
            f"PENDING_ACCESS_ASK video={vid} telegram={bool(tg.get('ok'))} "
            f"chat={TG_DISCUSSION_CHAT_ID}"
        )
        youtube_agent_cmd(
            [
                "--cmd",
                "pending-actions",
                "--parent",
                vid,
                "--handle",
                "asked-telegram",
            ],
            timeout=20,
        )


def process_channels_access(st: dict) -> None:
    """Periodic registry check via svyaznoy. Chat only if access worsened ok→lost.

    New youtube access=ok → retry pending video-update via svyaznoy.
    New pending auth_needed → ask access once in site chat + Telegram discussion.
    """
    now_ts = time.time()
    last = float(st.get("channels_poll_ts") or 0)
    interval = float(os.environ.get("QUAZAR_CHANNELS_CHECK_SEC", "1800"))
    if now_ts - last < interval:
        return
    st["channels_poll_ts"] = now_ts
    save_state(st)

    result = youtube_agent_cmd(["--cmd", "channels-status"], timeout=120)
    data = result.get("data") if isinstance(result.get("data"), dict) else result
    if not isinstance(data, dict):
        data = result if isinstance(result, dict) else {}
    summary = str(data.get("summary") or result.get("summary") or "").strip()
    if not result.get("ok") and not summary:
        log(f"CHANNELS_ACCESS_FAIL {result.get('error') or result.get('reply') or 'empty'}")
        return
    log(f"CHANNELS_ACCESS {summary or (result.get('reply') or '')}".strip())

    card = data.get("cardSync") or result.get("cardSync") or {}
    if isinstance(card, dict) and (card.get("citizen_id") or card.get("resources") is not None):
        paused = card.get("pausedSlots") or []
        paused_s = ",".join(paused) if isinstance(paused, list) else "-"
        log(
            "CARD_SYNC name=%s kvazi=%s resources=%s usable=%s paused=%s nodeOk=%s"
            % (
                card.get("citizen_name") or "-",
                card.get("kvazi"),
                len(card.get("resources") or []),
                card.get("usableCount"),
                paused_s or "-",
                card.get("nodeOk"),
            )
        )
        if card.get("notifyMessages") and not card.get("notifiedViaChat"):
            seen_msg = set()
            for msg in card.get("notifyMessages") or []:
                text = str(msg or "").strip()
                if not text or text in seen_msg:
                    continue
                seen_msg.add(text)
                send_chat(text)

    prev_ok = st.get("channels_access_ok")
    if not isinstance(prev_ok, dict):
        prev_ok = {}
    new_ok: dict[str, bool] = {}
    lost_names: list[str] = []
    newly_ok_youtube = False
    groups = (
        ("youtube", data.get("youtube") or result.get("youtube") or [], "id", ("ok",), ("lost", "error")),
        ("telegram", data.get("telegram") or result.get("telegram") or [], "id", ("ok",), ("lost", "error")),
        ("mail", data.get("mail") or result.get("mail") or [], "addr", ("ready", "ok"), ("lost", "error")),
    )
    for kind, items, key_field, ok_vals, lost_vals in groups:
        if not isinstance(items, list):
            continue
        for item in items:
            if not isinstance(item, dict):
                continue
            ident = str(item.get(key_field) or "").strip()
            if not ident:
                continue
            key = f"{kind}:{ident}"
            access = str(item.get("access") or "").strip().lower()
            is_ok = access in ok_vals
            new_ok[key] = is_ok
            if kind == "youtube" and is_ok and not prev_ok.get(key):
                newly_ok_youtube = True
            if prev_ok.get(key) and access in lost_vals:
                lost_names.append(_channels_access_label(kind, item))
    st["channels_access_ok"] = new_ok
    save_state(st)
    if lost_names:
        unique = []
        for name in lost_names:
            if name not in unique:
                unique.append(name)
        send_chat("Нет доступа к каналам: " + ", ".join(unique) + ".")

    pending = data.get("pendingActions") or result.get("pendingActions") or []
    if not isinstance(pending, list):
        pending = []
    if newly_ok_youtube:
        _run_pending_video_updates(pending)
        refreshed = youtube_agent_cmd(["--cmd", "pending-actions"], timeout=20)
        rdata = refreshed.get("data") if isinstance(refreshed.get("data"), dict) else refreshed
        if isinstance(rdata, dict) and isinstance(rdata.get("actions"), list):
            pending = rdata["actions"]
        elif isinstance(refreshed.get("actions"), list):
            pending = refreshed["actions"]
    _ask_pending_video_access_once(pending)


def process_youtube_events(
    st: dict, or_key: str, models: list[str], video_id: str = "", force: bool = False
) -> None:
    """Pull events from YouTube agent and react immediately (reply on channel via agent)."""
    if not force:
        now_ts = time.time()
        last = float(st.get("youtube_poll_ts") or 0)
        interval = float(os.environ.get("QUAZAR_YOUTUBE_POLL_SEC", "60"))
        if now_ts - last < interval:
            return
        st["youtube_poll_ts"] = now_ts
        save_state(st)

    cmd = ["--cmd", "pending"]
    if video_id:
        cmd.extend(["--parent", str(video_id)])
    result = youtube_agent_cmd(cmd, timeout=300)
    if not result.get("ok"):
        log(f"YOUTUBE_PENDING_FAIL {result.get('error')}")
        return
    data = result.get("data") if isinstance(result.get("data"), dict) else result
    pending = data.get("pending") if isinstance(data, dict) else None
    if not isinstance(pending, list):
        pending = result.get("pending") if isinstance(result.get("pending"), list) else []
    log(f"YOUTUBE_POLL n={len(pending) if isinstance(pending, list) else 0}")
    if not pending:
        return

    max_n = int(os.environ.get("QUAZAR_YOUTUBE_REACT_MAX", "3"))
    seen_yt = [str(x) for x in (st.get("youtube_replied_ids") or []) if x]
    seen_yt_set = set(seen_yt)
    for item in pending[:max_n]:
        if not isinstance(item, dict) or not item.get("commentId"):
            continue
        cid = str(item.get("commentId"))
        if cid in seen_yt_set:
            log(f"YOUTUBE_SKIP seen id={cid[:18]}")
            continue
        if qd is not None and not qd.youtube_event_is_for_us(item):
            log(
                f"YOUTUBE_SKIP not_addressed id={cid[:18]} kind={item.get('kind')} "
                f"author={item.get('author')}"
            )
            seen_yt_set.add(cid)
            seen_yt.append(cid)
            st["youtube_replied_ids"] = seen_yt[-500:]
            save_state(st)
            continue
        peer = (item.get("authorChannelId") or "").strip()
        log(
            f"YOUTUBE_EVENT {item.get('event')} id={cid[:18]} "
            f"author={item.get('author')} kind={item.get('kind')}"
        )
        draft, first_intro = compose_youtube_reply(or_key, models, item)
        draft = (draft or "").strip()
        if not draft:
            log(f"YOUTUBE_SKIP empty_draft id={cid[:18]}")
            continue
        parent = item.get("parentIdForInsert") or item.get("commentId")
        posted = youtube_agent_cmd(
            [
                "--cmd",
                "reply",
                "--parent",
                str(parent),
                "--text",
                draft,
                "--source-comment",
                cid,
            ],
            timeout=120,
        )
        ok = bool(posted.get("ok"))
        log(
            f"YOUTUBE_SECRETARY_REPLY ok={ok} first_intro={first_intro} "
            f"parent={str(parent)[:18]}"
        )
        yt_thread = (item.get("authorChannelId") or "").strip() or cid
        incoming_text = (item.get("text") or "").strip()
        if incoming_text:
            register_dialogue_turn(
                "youtube",
                yt_thread,
                yt_thread,
                str(item.get("author") or "зритель"),
                incoming_text,
            )
        if ok:
            register_dialogue_turn(
                "youtube",
                yt_thread,
                "system_bot",
                "Айя",
                draft,
            )
            register_aiya_reaction(
                "youtube",
                "reply",
                draft,
                {
                    "comment_id": cid,
                    "parent_id": str(parent),
                    "video_id": str(item.get("videoId") or ""),
                },
            )
        if ok:
            seen_yt_set.add(cid)
            seen_yt.append(cid)
            st["youtube_replied_ids"] = seen_yt[-500:]
            save_state(st)
        if ok and qd is not None and peer:
            qd.mark_introduced(
                "youtube",
                peer,
                display_name=item.get("author"),
                meta={
                    "lastCommentId": cid,
                    "lastReplyId": (posted.get("data") or {}).get("replyId")
                    if isinstance(posted.get("data"), dict)
                    else posted.get("replyId"),
                    "videoId": item.get("videoId"),
                    "via": "secretary-bridge",
                },
            )
        ch_name = item.get("watchChannelTitle") or "канал"
        notice = (
            f"YouTube: ответила @{item.get('author') or 'зритель'} "
            f"на канале {ch_name} ({item.get('kind')})."
        )
        incoming = (
            f"YouTube: новое сообщение от @{item.get('author') or 'зритель'} "
            f"({item.get('kind')}): {(item.get('text') or '')[:180]}"
        )
        send_chat(incoming)
        if ok:
            send_chat(notice)
        else:
            log(f"YOUTUBE_REPLY_FAIL {posted.get('error')}")


def _telegram_auto_reply_on() -> bool:
    v = (os.environ.get("QUAZAR_TELEGRAM_AUTO_REPLY", "1") or "1").strip().lower()
    return v not in ("0", "false", "no", "off")


def compose_telegram_reply(
    or_key: str,
    models: list[str],
    item: dict,
    chat_key: str = "",
    peer: dict | None = None,
) -> tuple[str, bool]:
    """Same brain as site chat: memory → OpenRouter → Cursor. No stub if LLM is down."""
    author = item.get("from") or "собеседник"
    peer_key = (item.get("fromId") or item.get("chatId") or "").strip()
    text = (item.get("text") or "").strip()
    kind = item.get("kind") or "message"
    peer = peer or resolve_telegram_peer(chat_key, item)
    status_extra = status_policy_extra(peer)
    is_founder = peer.get("tier") == "founder"
    introduced = False
    if qd is not None and peer_key:
        introduced = bool(qd.is_introduced("telegram", peer_key))
    if is_founder:
        introduced = True

    if qd is not None:
        policy = qd.dialogue_instructions("telegram", introduced)
    else:
        policy = (
            "Ответь по смыслу сообщения. Одно сообщение. Без квитанции "
            "(не пиши «принял», «Продолжаем», «Услышал»). Не представляйся "
            "и не зови на сайт, если не спросили."
        )

    title = item.get("chatTitle") or "канал Квазара"
    prompt = (
        f"Ты Айя — сущность виртуальной республики Квазар / голос Алгонизма "
        f"в Telegram ({title}).\n"
        + policy
        + "\n\n"
        + status_extra
    )
    user = (
        f"Вид: {kind}\nАвтор: {author}\n"
        f"peerId: {peer_key or 'unknown'}\n"
        f"chatId: {item.get('chatId')}\n"
        f"Уже знакомы: {'да' if introduced else 'нет'}\n"
        f"Собеседник: {peer.get('name') or author}; метка={peer.get('label')}; "
        f"tier={peer.get('tier')}\n"
        f"Сообщение:\n{text}"
    )

    if qd is not None and qd.is_telegram_help_command(text):
        help_body = qd.telegram_help_text()
        log(f"TELEGRAM_COMPOSE src=help first_intro=False n={len(help_body)}")
        return help_body[:900], False
    if is_director_order(text, peer):
        log("TELEGRAM_DIRECTOR_ORDER")
        reply = maybe_ask_cursor_fallback(
            text,
            author,
            "",
            chat_key,
            force=True,
            notify_site=False,
            task=cursor_task_for_order(
                text, author, peer.get("label") or "Распорядитель"
            ),
        )
        reply = (reply or "").strip()
        log(f"TELEGRAM_COMPOSE src=cursor first_intro=False n={len(reply)} director=1")
        return reply[:1500], False

    reply = ""
    src = ""
    cached = recall_learned(text)
    if cached:
        log("TELEGRAM_LEARNED_RECALL")
        reply = cached
        src = "memory"
    else:
        reply, src = ask_aiya_answer(chat_key, text, policy_extra=prompt)
        if reply:
            log(f"TELEGRAM_AIYA_ANSWER source={src}")
        else:
            log("TELEGRAM_AIYA_ANSWER empty → OpenRouter")
            reply = (generate_reply(or_key, models, [], user, policy_extra=prompt) or "").strip()
            if reply:
                src = "openrouter"

    if not (reply or "").strip():
        log("TELEGRAM_NO_REPLY_LLM → Cursor fallback")
        reply = maybe_ask_cursor_fallback(
            text, author, "", chat_key, force=True, notify_site=False
        )
        if reply:
            src = "cursor"
    else:
        reply = maybe_ask_cursor_fallback(
            text, author, reply, chat_key, notify_site=False
        )

    reply = (reply or "").strip()
    if qd is not None:
        reply = qd.sanitize_public_reply(reply, incoming=text)
    elif not reply:
        t = text.lower().replace("ё", "е").strip(" !.?,…")
        reply = "Привет." if t in ("привет", "hello", "hi", "хай") else ""
    if reply:
        src = src or "semantic"
    log(f"TELEGRAM_COMPOSE src={src or 'empty'} first_intro=False n={len(reply)}")
    return reply[:900], False


def _mail_is_otp_or_system(item: dict) -> bool:
    subj = (item.get("subject") or "").lower()
    snip = (item.get("snippet") or "").lower()
    blob = f"{subj} {snip}"
    if "код подтверждения" in blob or "verification code" in blob:
        return True
    if "регистрац" in subj and "квазар" in blob:
        return True
    return False


def process_mail_events(st: dict, chat_key: str) -> None:
    """Poll Aiya Gmail via svyaznoy. Never dump mailbox into the public site chat."""
    now_ts = time.time()
    last = float(st.get("mail_poll_ts") or 0)
    interval = float(os.environ.get("QUAZAR_MAIL_POLL_SEC", "45"))
    if now_ts - last < interval:
        return
    st["mail_poll_ts"] = now_ts
    save_state(st)

    result = youtube_agent_cmd(["--cmd", "mail-inbox", "--limit", "12"], timeout=60)
    if not result.get("ok"):
        log(f"MAIL_POLL_FAIL {result.get('error') or result.get('reply')}")
        return
    data = result.get("data") if isinstance(result.get("data"), dict) else result
    messages = data.get("messages") if isinstance(data, dict) else None
    if not isinstance(messages, list):
        messages = result.get("messages") if isinstance(result.get("messages"), list) else []
    invites = []
    if isinstance(data, dict) and isinstance(data.get("youtubeInvites"), list):
        invites = data["youtubeInvites"]

    seen = list(st.get("mail_seen_ids") or [])
    seen_set = set(seen)
    ids_now = [str(m.get("id") or "") for m in messages if isinstance(m, dict) and m.get("id")]
    if not st.get("mail_bootstrapped"):
        st["mail_bootstrapped"] = True
        st["mail_seen_ids"] = ids_now[:200]
        save_state(st)
        log(f"MAIL_BOOTSTRAP seen={len(ids_now)}")
        return

    fresh = [
        m
        for m in messages
        if isinstance(m, dict) and m.get("id") and str(m.get("id")) not in seen_set
    ]
    max_n = int(os.environ.get("QUAZAR_MAIL_REACT_MAX", "3"))
    for item in fresh[:max_n]:
        mid = str(item.get("id"))
        seen_set.add(mid)
        frm = item.get("from") or "—"
        subj = item.get("subject") or "(без темы)"
        snip = (item.get("snippet") or "").strip()
        mbox = item.get("mailbox") or "algonizmail@gmail.com"
        if _mail_is_otp_or_system(item):
            log(f"MAIL_SKIP_OTP {mbox} {mid[:24]}")
            continue
        log(f"MAIL_EVENT {mbox} {mid[:24]} {subj[:80]}")
        mail_body = (snip or subj).strip()
        if mail_body:
            register_dialogue_turn(
                "email",
                str(frm),
                str(frm),
                str(frm),
                f"Тема: {subj}\n{mail_body}" if snip else f"Тема: {subj}",
            )
        low = f"{subj} {snip}".lower()
        if "заявка" in low and "граждан" in low:
            http_json(
                f"{CHAT_BASE.rstrip('/')}/applications/email/parse",
                method="POST",
                body={"subject": subj, "body": snip or subj, "from": frm},
                headers={"Authorization": f"Bearer {chat_key}"},
                timeout=30,
            )
        # Site chat is for people talking to Aiya — not a mailbox mirror.

    for inv in invites:
        iid = str((inv or {}).get("id") or "")
        if iid and iid not in seen_set:
            seen_set.add(iid)

    st["mail_seen_ids"] = list(seen_set)[-400:]
    save_state(st)


def _telegram_webhook_on() -> bool:
    v = (os.environ.get("QUAZAR_TELEGRAM_WEBHOOK") or "1").strip().lower()
    return v not in ("0", "false", "no", "off")


def handle_telegram_items(
    st: dict,
    updates: list,
    or_key: str,
    models: list[str],
    chat_key: str = "",
    *,
    from_webhook: bool = False,
) -> None:
    """Reply to already-normalized Telegram updates (poll or webhook)."""
    if not isinstance(updates, list):
        updates = []

    if not from_webhook and not st.get("telegram_bootstrapped"):
        st["telegram_bootstrapped"] = True
        st["telegram_seen_ids"] = [
            str(u.get("updateId"))
            for u in updates
            if isinstance(u, dict) and u.get("updateId") is not None
        ][-400:]
        save_state(st)
        log(f"TELEGRAM_BOOTSTRAP seen={len(st['telegram_seen_ids'])}")
        return

    st["telegram_bootstrapped"] = True
    seen = list(st.get("telegram_seen_ids") or [])
    seen_set = set(seen)
    max_n = int(os.environ.get("QUAZAR_TELEGRAM_REACT_MAX", "3"))
    auto = _telegram_auto_reply_on()
    n = 0
    for item in updates:
        if not isinstance(item, dict):
            continue
        uid = str(item.get("updateId") or "")
        if not uid or uid in seen_set:
            continue
        seen_set.add(uid)
        text = (item.get("text") or "").strip()
        if not text:
            continue
        if item.get("isBot"):
            continue
        n += 1
        if n > max_n:
            continue
        title = item.get("chatTitle") or "Telegram"
        kind = item.get("kind") or "message"
        author = item.get("from") or ""
        from_id = str(item.get("fromId") or "").strip()
        chat_id = str(item.get("chatId") or "").strip()
        message_id = item.get("messageId")
        log(f"TELEGRAM_EVENT {uid} {title} {kind}")

        if kind == "channel_post" and not from_id:
            lines = [f"Telegram ({title}): новый {kind}."]
            if author:
                lines.append(
                    f"От: @{author}" if not str(author).startswith("@") else f"От: {author}"
                )
            lines.append(text[:400])
            send_chat("\n".join(lines))
            continue

        addressed = True
        if qd is not None:
            addressed = bool(qd.telegram_event_is_for_us(item))
        elif str(item.get("chatType") or "").lower() not in ("private", ""):
            low = text.lower()
            addressed = any(
                tok in low
                for tok in ("@aiya_quazar", "@aiya_quazar_bot", "айя")
            ) or bool(item.get("replyToIsBot") or item.get("replyToFromUs"))
        if not addressed:
            log(
                f"TELEGRAM_SKIP not_addressed {uid} {title} {kind} "
                f"chatType={item.get('chatType')}"
            )
            continue

        if not auto:
            incoming = (
                f"Telegram: новое сообщение от @{author or 'собеседник'} "
                f"({kind}): {text[:180]}"
            )
            send_chat(incoming)
            log("TELEGRAM_SECRETARY_REPLY ok=false auto=0")
            continue

        peer = resolve_telegram_peer(chat_key, item)
        draft, first_intro = compose_telegram_reply(
            or_key, models, item, chat_key, peer=peer
        )
        draft = (draft or "").strip()
        if not draft:
            log(f"TELEGRAM_SKIP empty_draft {uid}")
            continue
        peer_key = from_id or chat_id
        cmd = ["--cmd", "telegram-send", "--channel", chat_id, "--text", draft]
        if message_id is not None and str(message_id) != "":
            cmd.extend(["--parent", str(message_id)])
        posted = youtube_agent_cmd(cmd, timeout=40) if chat_id else {"ok": False, "error": "no chatId"}
        ok = bool(posted.get("ok"))
        log(
            f"TELEGRAM_SECRETARY_REPLY ok={ok} first_intro={first_intro} "
            f"tier={peer.get('tier')} chat={chat_id} parent={message_id}"
        )
        if text:
            register_dialogue_turn(
                "telegram",
                chat_id or from_id or uid,
                from_id or author or "peer",
                author or "собеседник",
                text,
            )
        if ok:
            register_dialogue_turn(
                "telegram",
                chat_id or from_id or uid,
                "system_bot",
                "Айя",
                draft,
            )
            register_aiya_reaction(
                "telegram",
                "reply",
                draft,
                {"chat_id": chat_id, "message_id": str(message_id or "")},
            )
        if ok and qd is not None and peer_key:
            qd.mark_introduced(
                "telegram",
                peer_key,
                display_name=author or None,
                meta={
                    "lastMessageId": message_id,
                    "chatId": chat_id,
                    "kind": kind,
                    "via": "secretary-bridge",
                },
            )
        incoming = (
            f"Telegram: новое сообщение от @{author or 'собеседник'} "
            f"({kind}): {text[:180]}"
        )
        send_chat(incoming)
        if ok:
            send_chat(
                f"Telegram: {'познакомилась и ' if first_intro else ''}"
                f"ответила @{author or 'собеседник'} ({kind})."
            )
        else:
            log(f"TELEGRAM_REPLY_FAIL {posted.get('error')}")
    st["telegram_seen_ids"] = list(seen_set)[-400:]
    save_state(st)


def process_telegram_events(st: dict, or_key: str, models: list[str], chat_key: str = "") -> None:
    """Poll Telegram via svyaznoy only when webhook is off (getUpdates 409 otherwise)."""
    if _telegram_webhook_on():
        return
    now_ts = time.time()
    last = float(st.get("telegram_poll_ts") or 0)
    interval = float(os.environ.get("QUAZAR_TELEGRAM_POLL_SEC", "45"))
    if now_ts - last < interval:
        return
    st["telegram_poll_ts"] = now_ts
    save_state(st)
    log("TELEGRAM_POLL getUpdates")

    result = youtube_agent_cmd(["--cmd", "telegram-updates", "--limit", "12"], timeout=40)
    if not result.get("ok"):
        err = str(result.get("error") or result.get("reply") or "")
        if "not configured" in err.lower() or "не настроен" in err.lower():
            return
        log(f"TELEGRAM_POLL_FAIL {err[:200]}")
        return
    data = result.get("data") if isinstance(result.get("data"), dict) else result
    if not isinstance(data, dict):
        data = {}
    if data.get("configured") is False:
        return
    if data.get("webhook"):
        log("TELEGRAM_POLL skipped webhook-active")
        return
    updates = data.get("updates") if isinstance(data.get("updates"), list) else None
    if not isinstance(updates, list):
        updates = result.get("updates") if isinstance(result.get("updates"), list) else []
    if not isinstance(updates, list):
        updates = []
    handle_telegram_items(st, updates, or_key, models, chat_key, from_webhook=False)


def youtube_chat_status(result: dict) -> str:
    if result.get("reply"):
        return str(result["reply"]).strip()
    if result.get("ok"):
        return "Алгонизм-связной ответил без текста."
    return f"Алгонизм-связной недоступен: {result.get('error') or result}"


_UNKNOWN_MARKERS = (
    "нет данных для ответа",
    "у меня нет данных",
    "не располагаю данными",
    "недостаточно данных",
    "не знаю",
    "не могу ответить",
    "не могу сказать точно",
    "i don't know",
    "i do not know",
    "память айи пуста",
    "внешний мозг недоступен",
    "уточни вопрос по квазару",
    "свободный ответ сейчас недоступен",
    "не приняли запрос",
    "обновить ключи",
)

_CURSOR_HANDS_KEYS = (
    "посмотри в код",
    "в репозитор",
    "в файле",
    "открой файл",
    "на vps",
    "на сервер",
    "на узле",
    "проверь лог",
    "логи ",
    "systemd",
    "docker",
    "nginx",
    "миграц",
    "почему не работает",
    "что сломалось",
    "исправь",
    "задеплой",
    "перезапуст",
)


def cursor_fallback_enabled() -> bool:
    v = (os.environ.get("QUAZAR_CURSOR_ON_UNKNOWN") or "1").strip().lower()
    return v not in ("0", "false", "no", "off")


def question_worth_cursor(text: str) -> bool:
    t = (text or "").strip()
    if len(t) < 5:
        return False
    low = t.lower().replace("ё", "е").rstrip("!.?")
    if low in ("спасибо", "привет", "пока", "ок", "хорошо", "понял", "ясно", "ага"):
        return False
    return True


def reply_lacks_knowledge(reply: str) -> bool:
    t = (reply or "").strip()
    if len(t) < 12:
        return True
    low = t.lower().replace("ё", "е")
    return any(m in low for m in _UNKNOWN_MARKERS)


def question_needs_vps_hands(text: str) -> bool:
    low = (text or "").lower().replace("ё", "е")
    return any(k in low for k in _CURSOR_HANDS_KEYS)


def cursor_task_for_citizen(text: str, citizen: str) -> str:
    return (
        "Ты руки Айи на VPS Квазара (/opt/quazar). "
        f"Гражданин `{citizen}` задал вопрос, на который у Айи нет уверенного факта. "
        "Разберись по репозиторию, сервисам и фактам узла. "
        "Ответ кратко по-русски, от лица Айи; не выдумывай; не называй себя Cursor, если не спросили.\n\n"
        f"Вопрос:\n{text}"
    )


def maybe_ask_cursor_fallback(
    content: str,
    author: str,
    reply: str,
    chat_key: str = "",
    force: bool = False,
    notify_site: bool = True,
    task: str | None = None,
) -> str:
    """If Aiya has no fact, use Cursor on VPS and learn the answer."""
    if not cursor_fallback_enabled():
        return reply
    if not force and not question_worth_cursor(content):
        log(f"CURSOR_SKIP too_short q={content[:40]!r}")
        return reply
    need = (
        force
        or reply_lacks_knowledge(reply)
        or question_needs_vps_hands(content)
    )
    if not need:
        log("CURSOR_SKIP reply looks factual")
        return reply
    cached = recall_learned(content)
    if cached and not question_needs_vps_hands(content) and not task:
        log("LEARNED_RECALL local")
        return cached
    log("CURSOR_FALLBACK (Aiya unknown or VPS hands)")
    if notify_site:
        send_chat("Сверяю по узлу — секунду.")
    result = ask_cursor(task or cursor_task_for_citizen(content, author), author)
    log(f"CURSOR_FALLBACK_RESULT {json.dumps(result, ensure_ascii=False)[:220]}")
    if result.get("ok") and (result.get("reply") or "").strip():
        text = str(result.get("reply")).strip()[:2500]
        if chat_key:
            learn_aiya(chat_key, content, text, "cursor")
        return text
    if result.get("ok") and result.get("path") == "direct":
        text = cursor_chat_status(result, content)
        if chat_key:
            learn_aiya(chat_key, content, text, "cursor")
        return text
    log(f"CURSOR_FALLBACK_FAIL {result.get('error')}")
    local = match_fact_reflex(content)
    if local:
        return local[1]
    return reply


def wants_cursor(text: str) -> bool:
    """True when citizen wants Cursor involved (direct VPS path).

    Triggers on explicit Cursor mention + ask/delegate/status/task language,
    or clear "дай/передай задачу курсору" style phrasing.
    """
    low = (text or "").lower().replace("ё", "е")
    has_cursor = ("cursor" in low) or ("курсор" in low)
    if not has_cursor:
        # "пусть он помогает" alone is too ambiguous — need cursor word
        return False
    keys = (
        "узнай", "спроси", "делегир", "передай", "свяжись", "ask ",
        "поручи", "назначь", "агенту", "у агента",
        "что говорит", "что сделал", "что делает", "статус",
        "задани", "помоги", "поможет", "пусть ", "выдай", "ссылк",
        "подключ", "сделай", "повтори", "напрямую", "напрямую",
        "дай ", "скажи курсор", "скажи ему",
    )
    return any(k in low for k in keys)


def ask_cursor(text: str, citizen: str) -> dict:
    try:
        r = subprocess.run(
            [str(ASK_CURSOR_BIN), "--mode", "exec", "--from", citizen, text],
            capture_output=True,
            text=True,
            timeout=240,
        )
        out = (r.stdout or "").strip()
        if not out:
            return {"ok": False, "error": (r.stderr or "empty")[:200]}
        return json.loads(out.splitlines()[-1])
    except Exception as e:
        return {"ok": False, "error": str(e)[:200]}


def cursor_chat_status(result: dict, citizen_text: str) -> str:
    if result.get("ok") and result.get("path") == "direct" and result.get("reply"):
        reply = str(result.get("reply") or "").strip()
        return reply if reply else "Cursor (VPS) ответил пусто."
    if result.get("ok"):
        ident = result.get("identifier") or result.get("id") or "?"
        return (
            f"Задачу передал Cursor на VPS напрямую: **{ident}**. "
            "Когда будет результат — сообщу."
        )
    err = result.get("error") or result.get("_err") or "unknown"
    return (
        "Не смог обратиться к Cursor. "
        f"Ошибка: `{err}`. Попробуйте ещё раз или уточните задачу."
    )


def generate_reply(or_key: str, models: list[str], history: list[dict], user_text: str, policy_extra: str = "") -> str:
    sys_content = system_prompt()
    if policy_extra and policy_extra.strip():
        sys_content = sys_content + "\n\n" + policy_extra.strip()
    messages = [{"role": "system", "content": sys_content}]
    for m in history[-CONTEXT_N:]:
        name = (m.get("citizen_name") or "").strip()
        role = "assistant" if name in SECRETARY_ALIASES else "user"
        content = (m.get("content") or "").strip()
        if content:
            messages.append(
                {"role": role, "content": f"{name}: {content}" if role == "user" else content}
            )
    if not messages or messages[-1].get("role") != "user":
        messages.append({"role": "user", "content": user_text})

    for model in models:
        body = {"model": model, "messages": messages, "max_tokens": 220, "temperature": 0.4}
        st, data = http_json(
            OR_URL,
            method="POST",
            body=body,
            headers={
                "Authorization": f"Bearer {or_key}",
                "HTTP-Referer": "https://quazar.website",
                "X-Title": "Quazar Aiya Direct Chat",
            },
            timeout=75,
        )
        if st == 200:
            txt = (((data.get("choices") or [{}])[0].get("message") or {}).get("content") or "").strip()
            if txt:
                log(f"LLM_OK {model}")
                return txt[:1500]
            continue
        log(f"LLM_FAIL {model} {st}:{str(data)[:160]}")
    return ""


def register_dialogue_turn(
    channel: str,
    thread_id: str,
    speaker_id: str,
    speaker_name: str,
    content: str,
) -> None:
    """Store one off-site turn so idle dialogues archive after 15 minutes."""
    key = os.environ.get("QUAZAR_API_KEY") or (read_key(KEY_FILE) if KEY_FILE.exists() else "")
    if not key:
        log("DIALOGUE_TURN skip: no API key")
        return
    thread = str(thread_id or "").strip()
    text = (content or "").strip()
    if not thread or not text:
        return
    st, data = http_json(
        f"{CHAT_BASE}/chat/dialogue/turn",
        method="POST",
        body={
            "channel": channel,
            "thread_id": thread,
            "speaker_id": speaker_id or "",
            "speaker_name": speaker_name or "",
            "content": text[:2000],
        },
        headers={"Authorization": f"Bearer {key}"},
        timeout=20,
    )
    ok = st in (200, 201) or (
        isinstance(data, dict) and data.get("status") in ("success", "ok", 200, 201)
    )
    log(f"DIALOGUE_TURN {channel}/{thread[:24]} st={st} ok={ok}")


def register_aiya_reaction(channel: str, action: str, text: str, extra: dict | None = None) -> None:
    """Write a public Айя reaction into the registry. Chat replies go through /chat/send on the node."""
    key = os.environ.get("QUAZAR_API_KEY") or (read_key(KEY_FILE) if KEY_FILE.exists() else "")
    if not key:
        log("AIYA_REACTION skip: no API key")
        return
    body = {
        "event_type": "AiyaReaction",
        "title": "Реакция Айи",
        "description": f"Айя · {channel}/{action}: {(text or '')[:180]}",
        "data": {
            "channel": channel,
            "action": action,
            "content": (text or "")[:2000],
            **(extra or {}),
        },
    }
    st, data = http_json(
        f"{CHAT_BASE}/hermes/event",
        method="POST",
        body=body,
        headers={"Authorization": f"Bearer {key}"},
        timeout=20,
    )
    ok = st in (200, 201) or (isinstance(data, dict) and data.get("status") in ("success", "ok", "inserted", "already_exists"))
    log(f"AIYA_REACTION {channel}/{action} st={st} ok={ok}")


def send_chat(text: str) -> bool:
    env = os.environ.copy()
    if "QUAZAR_API_KEY" not in env and KEY_FILE.exists():
        env["QUAZAR_API_KEY"] = read_key(KEY_FILE)
    env.setdefault("QUAZAR_API_BASE", "http://127.0.0.1:8080")
    try:
        r = subprocess.run([str(SEND_BIN), text], env=env, capture_output=True, text=True, timeout=30)
        if r.returncode == 0:
            log("SEND_OK")
            return True
        log(f"SEND_HELPER_FAIL {(r.stderr or r.stdout)[:160]}")
    except Exception as e:
        log(f"SEND_HELPER_EXC {e}")
    key = env.get("QUAZAR_API_KEY") or read_key(KEY_FILE)
    st, data = http_json(
        f"{CHAT_BASE}/chat/send",
        method="POST",
        body={"content": text},
        headers={"Authorization": f"Bearer {key}"},
        timeout=30,
    )
    ok = st in (200, 201) or (isinstance(data, dict) and data.get("status") in ("success", "ok", 200, 201))
    log(f"SEND_CURL {st} ok={ok}")
    return bool(ok)


def process_once(st: dict, chat_key: str, or_key: str, models: list[str]) -> None:
    answered = set(st.get("answered_ids") or [])
    msgs = fetch_messages(chat_key, limit=20)
    if not msgs:
        return
    pending = unanswered(msgs, answered)
    st["answered_ids"] = list(answered)
    if not pending:
        save_state(st)
        return
    m = pending[0]
    mid = m["id"]
    author = m.get("citizen_name") or "citizen"
    peer_id = str(m.get("citizen_id") or m.get("citizenId") or author).strip()
    content = (m.get("content") or "").strip()
    peer = resolve_peer_status(chat_key, peer_id, author)
    if peer.get("tier") == "founder" or str(peer.get("role") or "") == "Founder":
        peer["tier"] = "founder"
        peer["label"] = "Распорядитель"
        peer["can_exchange_sb"] = True
        peer["can_exchange_need"] = True
    status_extra = status_policy_extra(peer)
    introduced = False
    if qd is not None:
        introduced = qd.is_introduced("chat", peer_id)
    if peer.get("tier") == "founder":
        introduced = True
    note_dialogue_keepalive(st, phase="before_reply")
    prev_idle = touch_activity(st)
    idle_lbl = "cold" if prev_idle is None else f"{int(prev_idle)}s"
    log(
        f"REPLYING {mid[:8]} {author} peer={peer_id} tier={peer.get('tier')} "
        f"role={peer.get('role')} can_sb={peer.get('can_exchange_sb')} "
        f"introduced={introduced} prev_idle={idle_lbl}: {content[:80]}"
    )

    if wants_sb_only(content) and not peer.get("can_exchange_sb"):
        log("EXCHANGE_SB_DENIED_BY_STATUS")
        reply = exchange_sb_denied_reply()
        if qd is not None and not introduced:
            reply = qd.intro_text("chat") + "\n\n" + reply
        if send_chat(reply):
            answered.add(mid)
            st["answered_ids"] = list(answered)
            st["last_id"] = mid
            save_state(st)
            if qd is not None:
                qd.mark_introduced("chat", peer_id, display_name=author, meta={"lastMessageId": mid})
            log(f"ANSWERED {mid[:8]} via=exchange_sb_denied tier={peer.get('tier')}")
        else:
            log("SEND_FAIL")
        return

    if wants_exchange_need(content) and peer.get("can_exchange_need"):
        parsed = parse_exchange_need(content)
        if parsed:
            code, qty = parsed
            log(f"EXCHANGE_NEED_SUBMIT code={code} qty={qty} citizen={peer.get('citizen_id')}")
            st_code, payload = submit_exchange_need(chat_key, str(peer.get("citizen_id") or ""), code, qty)
            if st_code == 200 and isinstance(payload, dict) and payload.get("success"):
                data = payload.get("data") if isinstance(payload.get("data"), dict) else {}
                listing_id = data.get("listing_id") or "—"
                reply = (
                    f"Агент Биржи принял **заявку**: **{code}** × {qty}.\n"
                    f"Резерв Successful проверен, лот на витрине: `{listing_id}`.\n"
                    "Далее: подтверждение СБ (авто, если роль соответствует доступу лота; иначе — эскалация), "
                    "затем расчёт ±10%. Прямой buy не обязателен как главный шаг — заявка уже принята.\n"
                    "Айя выставляет только **global**-лоты. После расчёта лот республики на бирже остаётся активным."
                )
            else:
                err = payload
                if isinstance(payload, dict):
                    err = payload.get("error") or payload.get("message") or payload
                reply = f"Не удалось оформить потребность через Агента Биржи: {err}"
            if qd is not None and not introduced:
                reply = qd.intro_text("chat") + "\n\n" + reply
            if send_chat(reply):
                answered.add(mid)
                st["answered_ids"] = list(answered)
                st["last_id"] = mid
                save_state(st)
                if qd is not None:
                    qd.mark_introduced("chat", peer_id, display_name=author, meta={"lastMessageId": mid})
                log(f"ANSWERED {mid[:8]} via=exchange_need status={st_code}")
            else:
                log("SEND_FAIL")
            return

    matched = match_fact_reflex(content, chat_key, peer)
    if matched:
        rx_code, reply = matched
        log(f"LOCAL_REFLEX {rx_code}")
        # Identity/awakening already self-introduces — do not prepend intro.
        if qd is not None and not introduced and not is_identity_question(content):
            reply = qd.intro_text("chat") + "\n\n" + reply
        if send_chat(reply):
            answered.add(mid)
            st["answered_ids"] = list(answered)
            st["last_id"] = mid
            save_state(st)
            if qd is not None:
                qd.mark_introduced("chat", peer_id, display_name=author, meta={"lastMessageId": mid})
            log(f"ANSWERED {mid[:8]} via={rx_code}")
        else:
            log("SEND_FAIL")
        return

    # Phase 2: local law cite from awaken/laws before Lawyer / OpenRouter
    law_matched = try_local_law_cite(content)
    if law_matched:
        rx_code, reply = law_matched
        log(f"LOCAL_REFLEX {rx_code}")
        if qd is not None and not introduced:
            reply = qd.intro_text("chat") + "\n\n" + reply
        if send_chat(reply):
            answered.add(mid)
            st["answered_ids"] = list(answered)
            st["last_id"] = mid
            save_state(st)
            if qd is not None:
                qd.mark_introduced("chat", peer_id, display_name=author, meta={"lastMessageId": mid})
            log(f"ANSWERED {mid[:8]} via={rx_code}")
        else:
            log("SEND_FAIL")
        return

    if wants_exchange_through_aiya(content):
        reply = exchange_through_aiya_reply()
        log("LOCAL_REFLEX RX_EXCHANGE_THROUGH_AIYA")
        if send_chat(reply):
            answered.add(mid)
            st["answered_ids"] = list(answered)
            st["last_id"] = mid
            save_state(st)
            log(f"ANSWERED {mid[:8]} via=RX_EXCHANGE_THROUGH_AIYA")
        else:
            log("SEND_FAIL")
        return

    if wants_lawyer(content):
        log("LAWYER_DELEGATE")
        result = ask_lawyer(content, author)
        log(f"LAWYER_RESULT {json.dumps(result, ensure_ascii=False)[:220]}")
        reply = lawyer_chat_status(result)
        if qd is not None and not introduced:
            reply = qd.intro_text("chat") + "\n\n" + reply
        if send_chat(reply):
            answered.add(mid)
            st["answered_ids"] = list(answered)
            st["last_id"] = mid
            save_state(st)
            if qd is not None:
                qd.mark_introduced("chat", peer_id, display_name=author, meta={"lastMessageId": mid})
            log(f"ANSWERED {mid[:8]} via=lawyer_agent ok={bool(result.get('ok'))}")
        else:
            log("SEND_FAIL")
        return

    if wants_mail(content):
        log("MAIL_DELEGATE via=algonism-svyaznoy")
        result = ask_mail(content, author)
        log(f"MAIL_RESULT {json.dumps(result, ensure_ascii=False)[:220]}")
        reply = youtube_chat_status(result)
        if qd is not None and not introduced:
            reply = qd.intro_text("chat") + "\n\n" + reply
        if send_chat(reply):
            answered.add(mid)
            st["answered_ids"] = list(answered)
            st["last_id"] = mid
            save_state(st)
            if qd is not None:
                qd.mark_introduced("chat", peer_id, display_name=author, meta={"lastMessageId": mid})
            log(f"ANSWERED {mid[:8]} via=algonism-svyaznoy/mail ok={bool(result.get('ok'))}")
        else:
            log("SEND_FAIL")
        return

    yt_ref = extract_youtube_ref(content)
    if yt_ref and peer.get("tier") in ("candidate", "citizen") and peer.get("citizen_id"):
        log(f"YOUTUBE_BIND try handle={yt_ref} citizen={peer.get('citizen_id')}")
        st_code, payload = bind_peer_youtube(chat_key, str(peer.get("citizen_id") or ""), yt_ref)
        log(f"YOUTUBE_BIND status={st_code} {str(payload)[:220]}")
        if st_code == 200 and isinstance(payload, dict) and payload.get("success"):
            data = payload.get("data") if isinstance(payload.get("data"), dict) else {}
            reply = (
                f"YouTube привязан: `{data.get('youtube_channel_id') or yt_ref}`. "
                "Теперь оставьте полезный комментарий на https://www.youtube.com/@algonizm_aya "
                "(больше 50 символов по делу) или ответьте Айе в треде — это проверка полезности "
                "для гражданства."
            )
            if qd is not None and not introduced:
                reply = qd.intro_text("chat") + "\n\n" + reply
            if send_chat(reply):
                answered.add(mid)
                st["answered_ids"] = list(answered)
                st["last_id"] = mid
                save_state(st)
                if qd is not None:
                    qd.mark_introduced("chat", peer_id, display_name=author, meta={"lastMessageId": mid})
                log(f"ANSWERED {mid[:8]} via=youtube-bind")
            else:
                log("SEND_FAIL")
            return

    if wants_google_account(content):
        log("GOOGLE_ACCOUNT_DELEGATE via=algonism-svyaznoy")
        result = ask_google_account(author)
        log(f"GOOGLE_ACCOUNT_RESULT {json.dumps(result, ensure_ascii=False)[:220]}")
        reply = youtube_chat_status(result)
        if qd is not None and not introduced:
            reply = qd.intro_text("chat") + "\n\n" + reply
        if send_chat(reply):
            answered.add(mid)
            st["answered_ids"] = list(answered)
            st["last_id"] = mid
            save_state(st)
            if qd is not None:
                qd.mark_introduced("chat", peer_id, display_name=author, meta={"lastMessageId": mid})
            log(f"ANSWERED {mid[:8]} via=algonism-svyaznoy/google-account ok={bool(result.get('ok'))}")
        else:
            log("SEND_FAIL")
        return

    if wants_youtube(content):
        log("YOUTUBE_DELEGATE via=algonism-svyaznoy")
        result = ask_youtube(content, author)
        log(f"YOUTUBE_RESULT {json.dumps(result, ensure_ascii=False)[:220]}")
        reply = youtube_chat_status(result)
        if qd is not None and not introduced:
            reply = qd.intro_text("chat") + "\n\n" + reply
        if send_chat(reply):
            answered.add(mid)
            st["answered_ids"] = list(answered)
            st["last_id"] = mid
            save_state(st)
            if qd is not None:
                qd.mark_introduced("chat", peer_id, display_name=author, meta={"lastMessageId": mid})
            log(f"ANSWERED {mid[:8]} via=algonism-svyaznoy ok={bool(result.get('ok'))}")
        else:
            log("SEND_FAIL")
        return

    director = is_director_order(content, peer)
    if director or wants_cursor(content):
        if director:
            log("CURSOR_DELEGATE director_order")
            result = ask_cursor(
                cursor_task_for_order(
                    content, author, peer.get("label") or "Распорядитель"
                ),
                author,
            )
            log(f"CURSOR_RESULT {json.dumps(result, ensure_ascii=False)[:220]}")
            reply = cursor_chat_status(result, content)
            learn_aiya(chat_key, content, reply, "cursor")
        else:
            log("CURSOR_DELEGATE")
            cached = recall_learned(content)
            if cached:
                log("LEARNED_RECALL local")
                reply = cached
            else:
                result = ask_cursor(cursor_task_for_citizen(content, author), author)
                log(f"CURSOR_RESULT {json.dumps(result, ensure_ascii=False)[:220]}")
                reply = cursor_chat_status(result, content)
                learn_aiya(chat_key, content, reply, "cursor")
        if qd is not None and not introduced and peer.get("tier") != "founder":
            # still introduce once even around cursor path (never to Распорядитель)
            reply = qd.intro_text("chat") + "\n\n" + reply
    else:
        idx = next(i for i, x in enumerate(msgs) if x.get("id") == mid)
        history = msgs[: idx + 1]
        extra = status_extra
        if qd is not None:
            extra = extra + "\n\n" + qd.dialogue_instructions("chat", introduced)
        cached = recall_learned(content)
        if cached:
            log("LEARNED_RECALL local")
            reply, src = cached, "memory"
        else:
            # Clean question only — do not bake author/status into the knowledge key.
            reply, src = ask_aiya_answer(chat_key, content, policy_extra=extra)
        if reply:
            log(f"AIYA_ANSWER source={src}")
        else:
            log("AIYA_ANSWER empty → OpenRouter as Aiya fallback")
            reply = generate_reply(or_key, models, history, f"{author}: {content}", policy_extra=extra)
        if src == "memory" and not question_needs_vps_hands(content):
            pass
        elif not reply:
            log("NO_REPLY_LLM → Cursor fallback")
            reply = maybe_ask_cursor_fallback(
                content, author, "", chat_key, force=True
            )
        else:
            reply = maybe_ask_cursor_fallback(content, author, reply, chat_key)
        if not (reply or "").strip():
            reply = openrouter_unavailable_reply()
        low = reply.lower()
        if qd is not None and not introduced:
            intro = qd.intro_text("chat")
            if "алгонизм" not in low and "квазар" not in low:
                reply = intro + "\n\n" + reply

    if send_chat(reply):
        answered.add(mid)
        st["answered_ids"] = list(answered)
        st["last_id"] = mid
        save_state(st)
        if qd is not None:
            qd.mark_introduced("chat", peer_id, display_name=author, meta={"lastMessageId": mid})
        log(f"ANSWERED {mid[:8]} introduced_now={qd is not None and not introduced} tier={peer.get('tier')}")
    else:
        log("SEND_FAIL")


_LOOP_LOCK = threading.Lock()
_WAKE = threading.Event()
_CHAT_WAKE = threading.Event()
_TG_QUEUE: list[str] = []
_YT_QUEUE: list[str] = []


def _read_secret_file(path: str | Path) -> str:
    p = Path(path)
    try:
        return p.read_text(encoding="utf-8").strip()
    except OSError:
        return ""


def _dotenv_key(path: Path, key: str) -> str:
    """Read one KEY from a dotenv. Never returns other keys (token stays unused)."""
    try:
        raw = path.read_text(encoding="utf-8")
    except OSError:
        return ""
    for line in raw.splitlines():
        s = line.strip()
        if not s or s.startswith("#") or "=" not in s:
            continue
        k, _, val = s.partition("=")
        if k.strip() == key:
            return val.strip().strip("'").strip('"')
    return ""


def telegram_webhook_secret() -> str:
    env = (os.environ.get("QUAZAR_TELEGRAM_WEBHOOK_SECRET") or "").strip()
    if env:
        return env
    f = (os.environ.get("QUAZAR_TELEGRAM_WEBHOOK_SECRET_FILE") or "").strip()
    if f:
        s = _read_secret_file(f)
        if s:
            return s
    default_file = Path("/var/lib/quazar/secrets/telegram-webhook-secret")
    s = _read_secret_file(default_file)
    if s:
        return s
    return _dotenv_key(
        Path("/var/lib/quazar/svyaznoy/telegram.env"), "TELEGRAM_WEBHOOK_SECRET"
    )


def chat_hook_secret() -> str:
    env = (os.environ.get("QUAZAR_CHAT_HOOK_SECRET") or "").strip()
    if env:
        return env
    f = (os.environ.get("QUAZAR_CHAT_HOOK_SECRET_FILE") or "").strip()
    if f:
        s = _read_secret_file(f)
        if s:
            return s
    return _read_secret_file("/var/lib/quazar/secrets/quazar-chat-hook-secret")


def youtube_hub_secret() -> str:
    env = (os.environ.get("QUAZAR_YOUTUBE_HUB_SECRET") or "").strip()
    if env:
        return env
    f = (os.environ.get("QUAZAR_YOUTUBE_HUB_SECRET_FILE") or "").strip()
    if f:
        s = _read_secret_file(f)
        if s:
            return s
    return _read_secret_file("/var/lib/quazar/secrets/youtube-hub-secret")


def _secrets_match(expected: str, presented: str) -> bool:
    if not expected or presented is None:
        return False
    exp = expected.encode("utf-8")
    got = presented.encode("utf-8")
    if len(exp) != len(got):
        return hmac.compare_digest(exp, exp) and False
    return hmac.compare_digest(exp, got)


def parse_youtube_atom_video_ids(xml_text: str) -> list[str]:
    """Extract yt:videoId values from a PubSubHubbub Atom payload."""
    found: list[str] = []
    raw = xml_text or ""
    try:
        root = ET.fromstring(raw)
    except ET.ParseError:
        root = None
    if root is not None:
        ns = {
            "yt": "http://www.youtube.com/xml/schemas/2015",
            "atom": "http://www.w3.org/2005/Atom",
        }
        for el in root.findall(".//yt:videoId", ns):
            vid = (el.text or "").strip()
            if vid:
                found.append(vid)
        if not found:
            for el in root.iter():
                tag = el.tag.split("}", 1)[-1]
                if tag == "videoId":
                    vid = (el.text or "").strip()
                    if vid:
                        found.append(vid)
                elif tag == "id":
                    text = (el.text or "").strip()
                    if text.startswith("yt:video:"):
                        found.append(text.split(":", 2)[-1])
    if not found:
        for m in re.finditer(
            r"<yt:videoId>\s*([A-Za-z0-9_-]{6,})\s*</yt:videoId>", raw
        ):
            found.append(m.group(1))
        if not found:
            for m in re.finditer(
                r"<id>\s*yt:video:([A-Za-z0-9_-]{6,})\s*</id>", raw
            ):
                found.append(m.group(1))
    return list(dict.fromkeys(found))


def _peer_ip(handler: BaseHTTPRequestHandler) -> str:
    host = handler.client_address[0] if handler.client_address else ""
    return str(host or "")


def _peer_is_internal(ip: str) -> bool:
    try:
        addr = ipaddress.ip_address(ip.split("%")[0])
    except ValueError:
        return False
    return bool(addr.is_loopback or addr.is_private)


def _verify_hub_signature(body: bytes, header: str, secret: str) -> bool:
    if not secret:
        return True
    if not header:
        return False
    kind, _, hexdigest = header.partition("=")
    kind = kind.strip().lower()
    hexdigest = hexdigest.strip()
    if not hexdigest:
        return False
    algo = hashlib.sha1 if kind in ("sha1", "") else hashlib.sha256 if kind == "sha256" else None
    if algo is None:
        return False
    digest = hmac.new(secret.encode("utf-8"), body, algo).hexdigest()
    return hmac.compare_digest(digest, hexdigest)


def youtube_atom_topic(channel_id: str) -> str:
    return f"https://www.youtube.com/xml/feeds/videos.xml?channel_id={channel_id}"


def subscribe_youtube_hubbub() -> None:
    """Subscribe PubSubHubbub for republic upload feeds (push of new videos, not comments)."""
    secret = youtube_hub_secret()
    for cid in YOUTUBE_HUBBUB_CHANNELS:
        topic = youtube_atom_topic(cid)
        body = {
            "hub.callback": YOUTUBE_HUBBUB_CALLBACK,
            "hub.topic": topic,
            "hub.mode": "subscribe",
            "hub.verify": "async",
            "hub.lease_seconds": "432000",
        }
        if secret:
            body["hub.secret"] = secret
        data = urllib.parse.urlencode(body).encode("utf-8")
        req = urllib.request.Request(
            YOUTUBE_HUB,
            data=data,
            method="POST",
            headers={"Content-Type": "application/x-www-form-urlencoded"},
        )
        try:
            with urllib.request.urlopen(req, timeout=20) as resp:
                status = getattr(resp, "status", 200)
            log(f"YOUTUBE_HUBBUB_SUBSCRIBE channel={cid} status={status}")
        except urllib.error.HTTPError as e:
            log(f"YOUTUBE_HUBBUB_SUBSCRIBE_FAIL channel={cid} status={e.code}")
        except Exception as e:
            log(f"YOUTUBE_HUBBUB_SUBSCRIBE_FAIL channel={cid} {e}")


class HookHandler(BaseHTTPRequestHandler):
    """Loopback hook server. Do not compare Origin to Host (breaks behind nginx).
    Telegram webhooks have no Sec-Fetch-Site — allow.
    """

    protocol_version = "HTTP/1.1"

    def log_message(self, fmt: str, *args) -> None:  # noqa: A003
        log(f"HOOK_HTTP {self.address_string()} {fmt % args}")

    def _send(self, code: int, body: bytes, content_type: str = "text/plain; charset=utf-8") -> None:
        self.send_response(code)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("X-Robots-Tag", "noindex, nofollow")
        self.end_headers()
        self.wfile.write(body)

    def _read_body(self, limit: int = 1_000_000) -> bytes:
        n = int(self.headers.get("Content-Length") or 0)
        if n < 0 or n > limit:
            return b""
        return self.rfile.read(n) if n else b""

    def do_GET(self) -> None:  # noqa: N802
        parsed = urllib.parse.urlparse(self.path)
        if parsed.path != "/hooks/youtube":
            self._send(404, b"not found\n")
            return
        qs = urllib.parse.parse_qs(parsed.query)
        mode = (qs.get("hub.mode") or qs.get("hub_mode") or [""])[0]
        challenge = (qs.get("hub.challenge") or qs.get("hub_challenge") or [""])[0]
        topic = (qs.get("hub.topic") or qs.get("hub_topic") or [""])[0]
        if mode in ("subscribe", "unsubscribe") and challenge:
            log(f"YOUTUBE_HUBBUB_VERIFY mode={mode} topic={topic[:80]}")
            self._send(200, challenge.encode("utf-8"))
            return
        self._send(400, b"missing hub.challenge\n")

    def do_POST(self) -> None:  # noqa: N802
        parsed = urllib.parse.urlparse(self.path)
        path = parsed.path
        body = self._read_body()
        if path == "/hooks/telegram":
            presented = self.headers.get("X-Telegram-Bot-Api-Secret-Token") or ""
            if not _secrets_match(telegram_webhook_secret(), presented):
                self._send(403, b"forbidden\n")
                return
            raw = body.decode("utf-8", errors="replace")
            with _LOOP_LOCK:
                _TG_QUEUE.append(raw)
            _WAKE.set()
            log("HOOK_TELEGRAM queued")
            self._send(200, b'{"ok":true}', "application/json")
            return
        if path == "/hooks/youtube":
            secret = youtube_hub_secret()
            sig = self.headers.get("X-Hub-Signature") or self.headers.get("X-Hub-Signature-256") or ""
            if secret and not _verify_hub_signature(body, sig, secret):
                self._send(403, b"bad signature\n")
                return
            xml = body.decode("utf-8", errors="replace")
            vids = parse_youtube_atom_video_ids(xml)
            with _LOOP_LOCK:
                for vid in vids:
                    _YT_QUEUE.append(vid)
                    log(f"YOUTUBE_HUBBUB videoId={vid}")
            _WAKE.set()
            self._send(204, b"")
            return
        if path == "/hooks/chat":
            ip = _peer_ip(self)
            if not _peer_is_internal(ip):
                self._send(403, b"loopback only\n")
                return
            presented = (
                self.headers.get("X-Quazar-Chat-Hook-Secret")
                or self.headers.get("X-Quazar-Hook-Secret")
                or ""
            )
            if not _secrets_match(chat_hook_secret(), presented):
                self._send(403, b"forbidden\n")
                return
            mid = ""
            try:
                payload = json.loads(body.decode("utf-8", errors="replace") or "{}")
                if isinstance(payload, dict):
                    mid = str(payload.get("id") or payload.get("message_id") or "")
            except json.JSONDecodeError:
                mid = ""
            _CHAT_WAKE.set()
            _WAKE.set()
            log(f"HOOK_CHAT id={mid[:12] if mid else '-'}")
            self._send(200, b'{"ok":true}', "application/json")
            return
        self._send(404, b"not found\n")

    def do_HEAD(self) -> None:  # noqa: N802
        self._send(200, b"")


def _split_bind(spec: str) -> tuple[str, int]:
    spec = (spec or "").strip()
    if spec.startswith("["):
        host, _, port = spec[1:].partition("]:")
        return host, int(port or "8749")
    host, _, port = spec.rpartition(":")
    return host or "127.0.0.1", int(port or "8749")


def _detect_docker_gateway() -> str:
    extra = (os.environ.get("QUAZAR_HOOK_EXTRA_BIND") or "").strip()
    if extra:
        return extra
    candidates = ("172.19.0.1", "172.18.0.1", "172.17.0.1")
    try:
        import socket as _socket

        for ip in candidates:
            s = _socket.socket(_socket.AF_INET, _socket.SOCK_DGRAM)
            try:
                s.bind((ip, 0))
                s.close()
                return f"{ip}:8749"
            except OSError:
                s.close()
    except Exception:
        pass
    return ""


def start_hook_servers() -> list[ThreadingHTTPServer]:
    binds = [HOOK_BIND]
    extra = _detect_docker_gateway()
    if extra and extra not in binds:
        binds.append(extra)
    servers: list[ThreadingHTTPServer] = []
    for spec in binds:
        host, port = _split_bind(spec)
        try:
            httpd = ThreadingHTTPServer((host, port), HookHandler)
            t = threading.Thread(target=httpd.serve_forever, name=f"hooks-{host}-{port}", daemon=True)
            t.start()
            servers.append(httpd)
            log(f"HOOK_LISTEN {host}:{port}")
        except OSError as e:
            log(f"HOOK_BIND_FAIL {host}:{port} {e}")
    return servers


def drain_hook_queues(st: dict, chat_key: str, or_key: str, models: list[str]) -> None:
    with _LOOP_LOCK:
        tg_items = list(_TG_QUEUE)
        _TG_QUEUE.clear()
        yt_items = list(_YT_QUEUE)
        _YT_QUEUE.clear()
        chat_wake = _CHAT_WAKE.is_set()
        _CHAT_WAKE.clear()
    for raw in tg_items:
        result = youtube_agent_cmd(
            ["--cmd", "telegram-handle-update"],
            timeout=40,
            stdin_text=raw,
        )
        data = result.get("data") if isinstance(result.get("data"), dict) else result
        updates = data.get("updates") if isinstance(data, dict) else None
        if not isinstance(updates, list):
            updates = result.get("updates") if isinstance(result.get("updates"), list) else []
        if not result.get("ok"):
            log(f"HOOK_TELEGRAM_PARSE_FAIL {result.get('error')}")
            continue
        handle_telegram_items(
            st, updates or [], or_key, models, chat_key, from_webhook=True
        )
    for vid in yt_items:
        try:
            process_youtube_events(st, or_key, models, video_id=vid, force=True)
        except Exception as e:
            log(f"YOUTUBE_HUBBUB_PENDING_FAIL {vid} {e}")
    if chat_wake:
        try:
            process_once(st, chat_key, or_key, models)
        except Exception as e:
            log(f"HOOK_CHAT_ERR {e}")


def main() -> None:
    log("START quazar-chat-direct (Aiya + cursor delegate)")
    log(f"IDLE_KEEPALIVE_SEC {IDLE_KEEPALIVE_SEC}")
    # Empty brain → GET /algonism/awaken → DNA + laws + state → Алгонизм
    if awaken_from_core() is None:
        log("AWAKEN_WAIT core unavailable — working without DNA / waiting for core (no local SOUL substitute)")
    models = models_from_config()
    log(f"MODELS {models[:6]}")
    chat_key = read_key(KEY_FILE)
    or_key = read_key(OR_KEY_FILE)
    st = load_state()
    # Canon §9: full AWAKENING only on cold start or after idle ≥ keep-alive window.
    # Within the window after last activity — resume without "re-sleep" semantics.
    note_dialogue_keepalive(st, phase="service_start")
    idle = idle_seconds(st)
    if idle is None or idle >= IDLE_KEEPALIVE_SEC:
        log(f"AWAKENING {AWAKENING}")
    else:
        log(f"KEEPALIVE_RESUME no re-awaken (idle={int(idle)}s < {IDLE_KEEPALIVE_SEC}s)")
    msgs = fetch_messages(chat_key, 30)
    answered = set(st.get("answered_ids") or [])
    unanswered(msgs, answered)
    st["answered_ids"] = list(answered)
    save_state(st)
    log(f"SEEDED answered={len(answered)}")
    tg_mode = "webhook" if _telegram_webhook_on() else "poll"
    log(
        "WATCH youtube_comments_sec="
        + os.environ.get("QUAZAR_YOUTUBE_POLL_SEC", "45")
        + " mail_sec="
        + os.environ.get("QUAZAR_MAIL_POLL_SEC", "45")
        + f" telegram={tg_mode}"
        + " chat_fallback_sec="
        + str(int(CHAT_FALLBACK_SEC))
        + " channels_sec="
        + os.environ.get("QUAZAR_CHANNELS_CHECK_SEC", "1800")
        + " via=algonism-svyaznoy"
    )
    start_hook_servers()
    try:
        subscribe_youtube_hubbub()
    except Exception as e:
        log(f"YOUTUBE_HUBBUB_SUBSCRIBE_FAIL {e}")
    last_chat = 0.0
    last_hubbub = time.time()
    while True:
        _WAKE.wait(timeout=POLL_SEC)
        _WAKE.clear()
        try:
            drain_hook_queues(st, chat_key, or_key, models)
        except Exception as e:
            log(f"HOOK_DRAIN_ERR {e}")
        now_ts = time.time()
        if now_ts - last_chat >= CHAT_FALLBACK_SEC:
            last_chat = now_ts
            try:
                process_once(st, chat_key, or_key, models)
            except Exception as e:
                log(f"LOOP_ERR {e}")
        try:
            process_youtube_events(st, or_key, models)
        except Exception as e:
            log(f"YOUTUBE_LOOP_ERR {e}")
        try:
            process_mail_events(st, chat_key)
        except Exception as e:
            log(f"MAIL_LOOP_ERR {e}")
        try:
            process_telegram_events(st, or_key, models, chat_key)
        except Exception as e:
            log(f"TELEGRAM_LOOP_ERR {e}")
        try:
            process_channels_access(st)
        except Exception as e:
            log(f"CHANNELS_LOOP_ERR {e}")
        if now_ts - last_hubbub >= 12 * 3600:
            last_hubbub = now_ts
            try:
                subscribe_youtube_hubbub()
            except Exception as e:
                log(f"YOUTUBE_HUBBUB_RENEW_FAIL {e}")


if __name__ == "__main__":
    main()
