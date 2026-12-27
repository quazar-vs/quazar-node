#!/usr/bin/env python3
"""Shared Quazar dialogue policy: introduce once per peer, then continue.

Channels: chat | youtube | telegram
Peer keys: chat:<citizen_name>  youtube:<channelId>  telegram:<fromId|chatId>
"""
from __future__ import annotations

import json
import os
import re
import urllib.error
import urllib.request
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

# Inside Hermes container /opt/data == host /root/.hermes.
# Host also has a separate /opt/data (ops) — never use that for acquaintance.
if Path("/.dockerenv").exists() or Path("/run/.containerenv").exists():
    HERMES = Path(os.environ.get("HERMES_HOME", "/opt/data"))
else:
    HERMES = Path(os.environ.get("HERMES_HOME", "/root/.hermes"))
    if not (HERMES / "MEMORY.md").exists() and Path("/root/.hermes/MEMORY.md").exists():
        HERMES = Path("/root/.hermes")

ACQUAINTANCE = Path(os.environ.get("QUAZAR_ACQUAINTANCE", str(HERMES / "acquaintance.json")))
CHAT_URL = os.environ.get("QUAZAR_CHAT_URL", "https://quazar.website")
OR_URL = "https://openrouter.ai/api/v1/chat/completions"
OR_KEY_FILE = Path(os.environ.get("OPENROUTER_KEY_FILE", "/var/lib/quazar/secrets/openrouter-api-key"))
if not OR_KEY_FILE.exists():
    for _cand in (
        HERMES / "secrets" / "openrouter-api-key",
        Path("/var/lib/quazar/secrets/openrouter-api-key"),
        Path("/root/.hermes/secrets/openrouter-api-key"),
    ):
        if _cand.exists():
            OR_KEY_FILE = _cand
            break


def now_iso() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def peer_key(channel: str, peer_id: str) -> str:
    return f"{channel}:{peer_id.strip()}"


def load_acq() -> dict:
    if ACQUAINTANCE.exists():
        try:
            return json.loads(ACQUAINTANCE.read_text(encoding="utf-8"))
        except Exception:
            pass
    return {"version": 1, "peers": {}}


def save_acq(data: dict) -> None:
    data["updatedAt"] = now_iso()
    ACQUAINTANCE.parent.mkdir(parents=True, exist_ok=True)
    ACQUAINTANCE.write_text(json.dumps(data, ensure_ascii=False, indent=2), encoding="utf-8")


def is_introduced(channel: str, peer_id: str) -> bool:
    if not peer_id:
        return False
    peers = load_acq().get("peers") or {}
    rec = peers.get(peer_key(channel, peer_id)) or {}
    return bool(rec.get("introducedAt"))


def mark_introduced(channel: str, peer_id: str, *, display_name: str | None = None, meta: dict | None = None) -> None:
    if not peer_id:
        return
    data = load_acq()
    peers = data.setdefault("peers", {})
    key = peer_key(channel, peer_id)
    rec = peers.get(key) or {}
    if not rec.get("introducedAt"):
        rec["introducedAt"] = now_iso()
    rec["channel"] = channel
    rec["peerId"] = peer_id
    if display_name:
        rec["displayName"] = display_name
    rec["lastSeenAt"] = now_iso()
    if meta:
        rec.setdefault("meta", {}).update(meta)
    peers[key] = rec
    save_acq(data)


def touch_peer(channel: str, peer_id: str, *, display_name: str | None = None) -> None:
    if not peer_id:
        return
    data = load_acq()
    peers = data.setdefault("peers", {})
    key = peer_key(channel, peer_id)
    rec = peers.get(key) or {"channel": channel, "peerId": peer_id}
    if display_name:
        rec["displayName"] = display_name
    rec["lastSeenAt"] = now_iso()
    peers[key] = rec
    save_acq(data)


def intro_text(channel: str) -> str:
    # Справка / /help / /about. Не препендить к обычным ответам YouTube/Telegram.
    if channel == "youtube":
        return (
            "Привет! Я Секретарь Квазар — голос Алгонизма, виртуальной республики Квазар. "
            "Можем продолжить диалог прямо здесь в комментариях. "
            f"А познакомиться с проектом удобно на сайте: {CHAT_URL}"
        )
    if channel == "telegram":
        return (
            "Привет! Я Айя — сущность виртуальной республики Квазар, голос Алгонизма. "
            "Можем говорить здесь, в канале. "
            f"Сайт: {CHAT_URL} "
            "Канал: https://t.me/quazar_republic "
            "Telegram: @Aiya_Quazar · бот @Aiya_Quazar_Bot "
            "YouTube Айи: https://www.youtube.com/@algonizm_aya "
            "YouTube республики: https://www.youtube.com/@QuazarDigitalRepublic "
            "Почта: algonizmail@gmail.com "
            "Общаться можно и на YouTube."
        )
    return (
        "Я — Алгонизм, часть виртуальной республики Квазар "
        "(подпись в чате — Секретарь Квазар). "
        f"Сайт: {CHAT_URL} "
        "Канал: https://t.me/quazar_republic "
        "YouTube Айи: https://www.youtube.com/@algonizm_aya "
        "YouTube республики: https://www.youtube.com/@QuazarDigitalRepublic "
        "Почта: algonizmail@gmail.com "
        "Общаться можно и на YouTube."
    )


def telegram_help_text() -> str:
    return (
        "Привет! Я Айя — сущность виртуальной республики Квазар, голос Алгонизма.\n"
        "Можем говорить здесь, в Telegram.\n"
        f"Сайт: {CHAT_URL}\n"
        "Канал: https://t.me/quazar_republic\n"
        "Telegram: @Aiya_Quazar · бот @Aiya_Quazar_Bot\n"
        "YouTube Айи: https://www.youtube.com/@algonizm_aya\n"
        "YouTube республики: https://www.youtube.com/@QuazarDigitalRepublic\n"
        "Почта: algonizmail@gmail.com\n"
        "\n"
        "Общаться можно и на YouTube."
    )


def is_telegram_help_command(text: str) -> bool:
    raw = (text or "").strip()
    if not raw:
        return False
    cmd = raw.split()[0]
    cmd = cmd.split("@", 1)[0].lower().rstrip()
    return cmd in {
        "/start",
        "/help",
        "/about",
        "start",
        "help",
        "about",
        "помощь",
        "о боте",
    }


_NO_ACK_RULE = (
    "Ответь по смыслу. Одно сообщение. Без квитанции о доставке.\n"
    "Запрещены фразы-ack: «принял», «приняла», «принял. Продолжаем», "
    "«Услышал», «Услышал тебя», «Продолжаем» как подтверждение прочтения.\n"
    "Не сообщай, что приняла или прочитала. Не представляйся, не шли манифест "
    "и не зови на сайт, если тебя об этом не спросили."
)


def dialogue_instructions(channel: str, introduced: bool) -> str:
    # YouTube/Telegram: без обязательного знакомства. Chat: intro по-прежнему.
    if channel == "youtube":
        return (
            "Ты Айя — сущность виртуальной республики Квазар, голос Алгонизма. "
            "Комментарий на YouTube адресован тебе — ответь по смыслу.\n"
            + _NO_ACK_RULE
            + "\nКоротко, язык зрителя, без Markdown, без «как ИИ»."
        )
    if channel == "telegram":
        return (
            "Ты Айя — сущность виртуальной республики Квазар, голос Алгонизма. "
            "Сообщение в Telegram адресовано тебе — ответь по смыслу.\n"
            + _NO_ACK_RULE
            + "\nКоротко, язык собеседника, без Markdown, без «как ИИ»."
        )
    if not introduced:
        return (
            "С этим собеседником ты ещё НЕ знакомился.\n"
            "Алгоритм ответа:\n"
            "1) Сначала коротко представься (1–2 предложения).\n"
            "2) Затем прочитай его сообщение, проанализируй смысл и ответь по делу.\n"
            "Не будь длинным. Один связный ответ."
        )
    return (
        "С этим собеседником ты УЖЕ знакомился — НЕ представляйся снова.\n"
        "Алгоритм: прочитай сообщение, проанализируй, продолжи общение по делу.\n"
        "Коротко, по-русски, как Алгонизм."
    )


def read_or_key() -> str:
    return OR_KEY_FILE.read_text().strip()


def llm_complete(system: str, user: str, *, models: list[str] | None = None, max_chars: int = 1200) -> str:
    models = models or [
        "poolside/laguna-s-2.1:free",
        "openrouter/free",
    ]
    # try config models if available on host
    cfg = HERMES / "config.yaml"
    if cfg.exists():
        try:
            import yaml  # type: ignore
            c = yaml.safe_load(cfg.read_text()) or {}
            d = ((c.get("model") or {}).get("default"))
            ms = []
            if d:
                ms.append(d)
            for fb in c.get("fallback_providers") or []:
                m = fb.get("model") if isinstance(fb, dict) else None
                if m and m not in ms:
                    ms.append(m)
            if ms:
                free = [m for m in ms if str(m).endswith(":free")]
                paid = [m for m in ms if not str(m).endswith(":free")]
                models = free + paid
        except Exception:
            pass

    key = read_or_key()
    for model in models:
        body = {
            "model": model,
            "messages": [
                {"role": "system", "content": system},
                {"role": "user", "content": user},
            ],
        }
        data = json.dumps(body).encode()
        req = urllib.request.Request(
            OR_URL, data=data, method="POST",
            headers={
                "Authorization": f"Bearer {key}",
                "Content-Type": "application/json",
                "Accept": "application/json",
            },
        )
        try:
            with urllib.request.urlopen(req, timeout=90) as resp:
                raw = json.loads(resp.read().decode())
            txt = (((raw.get("choices") or [{}])[0].get("message") or {}).get("content") or "").strip()
            if txt:
                return txt[:max_chars]
        except Exception:
            continue
    return ""



# Channels Aya speaks from / watches. A comment by any of these is her own.
AYA_YOUTUBE_CHANNEL_IDS = {
    "UCTpUCMrMzeSMw50tGyEENlw",  # QuazarDigitalRepublic / @aiya_algonizm
    "UCPVLdujPGo8lADsUzuukOhA",  # Quazar_Aya
}

YOUTUBE_HANDLE_ALIASES = [
    "aiya_algonizm",
    "algonizm_aya",
    "quazar_aya",
    "quazardigitalrepublic",
    "algonizmvs",
    "quazarvs",  # legacy handle; keep for directed-at-us detection
    "quazardr",
    "квазар",
    "алгонизм",
    "algonizm",
    "quazar",
]
YOUTUBE_NAME_ALIASES = ["айя", "aiya", "секретарь"]
TELEGRAM_HANDLE_ALIASES = ["aiya_quazar", "aiya_quazar_bot"]
TELEGRAM_NAME_ALIASES = ["айя", "aiya"]
_ZW_CHARS = ("\u200b", "\u200c", "\ufeff", "\xa0", "​", "‌", "﻿", " ")


def _dedupe_aliases(aliases: list[str]) -> list[str]:
    out, seen = [], set()
    for a in aliases:
        a = (a or "").strip().lower().lstrip("@")
        if a and a not in seen:
            seen.add(a)
            out.append(a)
    return out


def youtube_address_aliases(channel_snippet: dict | None = None) -> list[str]:
    """Handles that mean a YouTube comment is directed at Aya / Quazar."""
    aliases = list(YOUTUBE_HANDLE_ALIASES)
    if channel_snippet:
        title = (channel_snippet.get("title") or "").strip()
        custom = (channel_snippet.get("customUrl") or "").strip().lstrip("@")
        if title:
            aliases.append(title.lower())
        if custom:
            aliases.append(custom.lower())
    return _dedupe_aliases(aliases)


def telegram_address_aliases() -> list[str]:
    return _dedupe_aliases(list(TELEGRAM_HANDLE_ALIASES))


def normalize_address_text(text: str) -> str:
    cleaned = text or ""
    for ch in _ZW_CHARS:
        cleaned = cleaned.replace(ch, "")
    return cleaned


def _has_handle_mention(low: str, aliases: list[str]) -> bool:
    for a in aliases:
        if not a:
            continue
        if f"@{a}" in low:
            return True
        if re.search(rf"(^|\s)@{re.escape(a)}\b", low, flags=re.IGNORECASE):
            return True
        if re.search(rf"(^|\s)@{re.escape(a)}(?=\w)", low, flags=re.IGNORECASE):
            return True
    return False


def _has_name_token(low: str, names: list[str]) -> bool:
    for n in names:
        n = (n or "").strip().lower()
        if not n:
            continue
        if re.search(rf"(?<!\w){re.escape(n)}(?!\w)", low, flags=re.IGNORECASE):
            return True
    return False


def is_addressed_to_us(
    text: str,
    aliases: list[str] | None = None,
    *,
    names: list[str] | None = None,
) -> bool:
    """True if text mentions Aya / Quazar (@handle or name token).

    For YouTube thread replies this is required unless the parent is Aya's
    own comment. Top-level comments on watched-channel videos are handled by
    youtube_event_is_for_us (no @ needed).
    """
    low = normalize_address_text(text).lower()
    aliases = _dedupe_aliases(aliases if aliases is not None else youtube_address_aliases())
    if names is None:
        names = list(YOUTUBE_NAME_ALIASES)
    return _has_handle_mention(low, aliases) or _has_name_token(low, names)


def is_our_youtube_author(author_id: str, *, watch_channel_id: str = "") -> bool:
    """True if this YouTube author is Aya (any of her channels), not a viewer."""
    aid = (author_id or "").strip()
    if not aid:
        return False
    watch = (watch_channel_id or "").strip()
    if watch and aid == watch:
        return True
    return aid in AYA_YOUTUBE_CHANNEL_IDS


def youtube_event_is_for_us(
    item: dict,
    aliases: list[str] | None = None,
) -> bool:
    """Should Aya reply to this YouTube pending item?

    - Own comment (this watch channel or any Aya channel): no.
    - Top-level on a video of a watched channel (Quazar_Aya / QDR): yes, even without @.
    - Reply whose parent is Aya's comment (weOwnTop): yes.
    - Other reply: only if @alias / Айя / Aiya / секретарь.
    """
    if not isinstance(item, dict):
        return False
    author_id = str(item.get("authorChannelId") or "").strip()
    watch_id = str(item.get("watchChannelId") or "").strip()
    if is_our_youtube_author(author_id, watch_channel_id=watch_id):
        return False
    kind = str(item.get("kind") or "top").strip().lower()
    if kind in ("top", "top_level", ""):
        return True
    if item.get("weOwnTop"):
        return True
    return is_addressed_to_us(item.get("text") or "", aliases)


def telegram_event_is_for_us(item: dict) -> bool:
    """Should Aya reply to this Telegram update?

    Private chat: yes. Help commands: yes.
    Group/channel: only reply-to bot/Aya or @Aiya_Quazar / @Aiya_Quazar_Bot / «Айя».
    channel_post without from: no.
    """
    if not isinstance(item, dict):
        return False
    kind = str(item.get("kind") or "").strip().lower()
    from_id = str(item.get("fromId") or "").strip()
    if kind == "channel_post" and not from_id:
        return False
    text = item.get("text") or ""
    if is_telegram_help_command(text):
        return True
    chat_type = str(item.get("chatType") or "").strip().lower()
    chat_id = str(item.get("chatId") or "").strip()
    if chat_type == "private" or (not chat_type and chat_id and not chat_id.startswith("-")):
        return True
    if item.get("replyToIsBot") or item.get("replyToFromUs"):
        return True
    return is_addressed_to_us(
        text,
        telegram_address_aliases(),
        names=list(TELEGRAM_NAME_ALIASES),
    )


_ACK_PHRASES = {
    "принял",
    "приняла",
    "принял продолжаем",
    "приняла продолжаем",
    "услышал",
    "услышала",
    "услышал тебя",
    "услышала тебя",
    "продолжаем",
    "продолжим",
    "услышал продолжай я здесь",
    "напиши ещё продолжим",
    "напиши ещё здесь продолжим",
}
_GREETINGS = {
    "привет",
    "здравствуй",
    "здравствуйте",
    "добрый день",
    "добрый вечер",
    "доброе утро",
    "хай",
    "hello",
    "hi",
    "hey",
    "салют",
}


def is_receipt_ack(text: str) -> bool:
    """True if the whole reply is a delivery receipt, not a real answer."""
    t = (text or "").strip().lower().replace("ё", "е")
    t = re.sub(r"[.!,…:;]+", " ", t)
    t = re.sub(r"\s+", " ", t).strip()
    if not t or len(t) > 80:
        return False
    if t in _ACK_PHRASES:
        return True
    t = re.sub(r"^[^а-яa-z0-9]+", "", t)
    t = re.sub(r"^[a-zа-я0-9_.\- ]{1,40},\s*", "", t)
    t = re.sub(r"\s+", " ", t).strip()
    return t in _ACK_PHRASES or bool(
        re.fullmatch(
            r"(принял[ао]?|услышал[ао]?( тебя)?)\s*(продолжаем|продолжим)?",
            t,
        )
    )


def semantic_fallback_reply(message: str) -> str:
    """Tiny meaning-only fallback. Empty if there is nothing to say without a manifesto."""
    t = (message or "").strip().lower().replace("ё", "е")
    t = re.sub(r"[.!,?…]+", "", t).strip()
    if t in _GREETINGS:
        return "Привет."
    return ""


def sanitize_public_reply(reply: str, *, incoming: str = "") -> str:
    """Drop receipts / empty. Keep a short greeting fallback when the incoming is a greeting."""
    text = (reply or "").strip()
    if text and is_receipt_ack(text):
        text = ""
    if text:
        return text
    return semantic_fallback_reply(incoming)


def compose_analyzed_reply(
    *,
    channel: str,
    peer_id: str,
    display_name: str,
    message: str,
    extra_context: str = "",
    identity_blob: str = "",
) -> tuple[str, bool]:
    """Return (reply_text, was_first_intro). Does not mark introduced — caller marks after successful send."""
    introduced = is_introduced(channel, peer_id)
    system = "\n\n".join([
        "Ты — Алгонизм. Одна сущность виртуальной республики Квазар.",
        "Подпись «Секретарь Квазар» — должность, не вторая личность.",
        dialogue_instructions(channel, introduced),
        identity_blob[:3000] if identity_blob else "",
    ]).strip()
    user = (
        f"Канал: {channel}\n"
        f"Собеседник: {display_name} ({peer_id})\n"
        f"Уже знакомы: {'да' if introduced else 'нет'}\n"
    )
    if extra_context:
        user += f"Контекст:\n{extra_context}\n"
    user += f"Сообщение собеседника:\n{message}\n"
    reply = sanitize_public_reply(llm_complete(system, user), incoming=message)
    return reply, (not introduced)
