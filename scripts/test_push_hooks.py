#!/usr/bin/env python3
"""Pure tests for QZ-1 push hooks (no tokens, no network)."""
from __future__ import annotations

import importlib.util
import sys
from pathlib import Path

_ROOT = Path(__file__).resolve().parent
_AGENT = _ROOT / "quazar-youtube-agent.py"
_CHAT = _ROOT / "quazar-chat-direct.py"


def _load(name: str, path: Path):
    spec = importlib.util.spec_from_file_location(name, path)
    mod = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    spec.loader.exec_module(mod)
    return mod


def _assert(cond: bool, msg: str) -> None:
    if not cond:
        raise AssertionError(msg)


def test_normalize_telegram_message() -> None:
    sv = _load("svyaznoy_agent_hooks", _AGENT)
    upd = {
        "update_id": 42,
        "message": {
            "message_id": 7,
            "date": 1,
            "text": "привет, Айя",
            "from": {"id": 99, "is_bot": False, "username": "ivan", "first_name": "Ivan"},
            "chat": {"id": -1001, "type": "supergroup", "title": "Квазар"},
        },
    }
    item = sv.normalize_telegram_update(upd, bot_id=1, chat_filter="")
    _assert(item is not None, "message should parse")
    _assert(item["updateId"] == 42, item)
    _assert(item["kind"] == "message", item)
    _assert(item["text"] == "привет, Айя", item)
    _assert(item["fromId"] == "99", item)
    _assert(item["chatId"] == "-1001", item)


def test_normalize_skips_bot_and_self() -> None:
    sv = _load("svyaznoy_agent_hooks", _AGENT)
    bot_upd = {
        "update_id": 1,
        "message": {
            "message_id": 1,
            "text": "x",
            "from": {"id": 5, "is_bot": True, "username": "otherbot"},
            "chat": {"id": 1, "type": "private"},
        },
    }
    self_upd = {
        "update_id": 2,
        "message": {
            "message_id": 2,
            "text": "x",
            "from": {"id": 77, "is_bot": False, "username": "aiya"},
            "chat": {"id": 1, "type": "private"},
        },
    }
    _assert(sv.normalize_telegram_update(bot_upd, 77, "") is None, "bot")
    _assert(sv.normalize_telegram_update(self_upd, 77, "") is None, "self")


def test_normalize_callback_query() -> None:
    sv = _load("svyaznoy_agent_hooks", _AGENT)
    upd = {
        "update_id": 9,
        "callback_query": {
            "id": "cq",
            "data": "yes",
            "from": {"id": 3, "is_bot": False, "username": "ann"},
            "message": {
                "message_id": 11,
                "chat": {"id": 22, "type": "private", "username": "ann"},
            },
        },
    }
    item = sv.normalize_telegram_update(upd, bot_id=1, chat_filter="")
    _assert(item is not None, "callback")
    _assert(item["kind"] == "callback_query", item)
    _assert(item["text"] == "yes", item)
    _assert(item["chatId"] == "22", item)


def test_handle_update_json() -> None:
    sv = _load("svyaznoy_agent_hooks", _AGENT)
    # Without token the cmd returns configured=False; parser itself still works.
    raw = '{"update_id": 1, "message": {"message_id": 1, "text": "hi", "from": {"id": 2, "is_bot": false}, "chat": {"id": 3, "type": "private"}}}'
    # Direct parse path:
    payload = __import__("json").loads(raw)
    item = sv.normalize_telegram_update(payload, None, "")
    _assert(item["text"] == "hi", item)


def test_youtube_atom_video_ids() -> None:
    chat = _load("chat_direct_hooks", _CHAT)
    xml = """<?xml version="1.0" encoding="UTF-8"?>
    <feed xmlns:yt="http://www.youtube.com/xml/schemas/2015"
          xmlns="http://www.w3.org/2005/Atom">
      <entry>
        <yt:videoId>dQw4w9wgxcQ</yt:videoId>
        <yt:channelId>UCPVLdujPGo8lADsUzuukOhA</yt:channelId>
        <title>Hello</title>
      </entry>
    </feed>
    """
    ids = chat.parse_youtube_atom_video_ids(xml)
    _assert(ids == ["dQw4w9wgxcQ"], ids)
    fallback = chat.parse_youtube_atom_video_ids(
        "<feed><entry><id>yt:video:abcdefghijk</id></entry></feed>"
    )
    _assert("abcdefghijk" in fallback, fallback)


def test_hub_signature() -> None:
    chat = _load("chat_direct_hooks", _CHAT)
    body = b"<feed/>"
    secret = "s3cret"
    digest = __import__("hmac").new(
        secret.encode(), body, __import__("hashlib").sha1
    ).hexdigest()
    _assert(chat._verify_hub_signature(body, f"sha1={digest}", secret), "sha1 ok")
    _assert(not chat._verify_hub_signature(body, "sha1=deadbeef", secret), "bad")
    _assert(not chat._verify_hub_signature(body, "", secret), "missing when secret set")
    _assert(chat._verify_hub_signature(body, "", ""), "no secret = accept")


def test_peer_internal() -> None:
    chat = _load("chat_direct_hooks", _CHAT)
    _assert(chat._peer_is_internal("127.0.0.1"), "loopback")
    _assert(chat._peer_is_internal("172.19.0.2"), "docker")
    _assert(not chat._peer_is_internal("8.8.8.8"), "public")


def main() -> int:
    tests = [
        test_normalize_telegram_message,
        test_normalize_skips_bot_and_self,
        test_normalize_callback_query,
        test_handle_update_json,
        test_youtube_atom_video_ids,
        test_hub_signature,
        test_peer_internal,
    ]
    for fn in tests:
        fn()
        print(f"ok {fn.__name__}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
