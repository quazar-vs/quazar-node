#!/usr/bin/env python3
"""Pure tests for Telegram YouTube-contact append (no Bot API, no tokens)."""
from __future__ import annotations

import sys
from pathlib import Path

# The agent file is not a package module name. Load by path.
import importlib.util

_AGENT = Path(__file__).resolve().parent / "quazar-youtube-agent.py"
_spec = importlib.util.spec_from_file_location("svyaznoy_agent", _AGENT)
sv = importlib.util.module_from_spec(_spec)
assert _spec.loader is not None
_spec.loader.exec_module(sv)

CHANNEL_NOW = (
    "Виртуальная республика Квазар. Сайт https://quazar.website "
    "Канал https://t.me/quazar_republic Обсуждение — в комментариях к каналу."
)
CHAT_NOW = (
    "Чат официального канала Квазар. Сюда идут комментарии к постам. "
    "Вопросы об алгонизме, Конституции и гражданстве. "
    "Код подчиняется закону, закон принимают граждане. quazar.website"
)
BOT_DESC_NOW = (
    "Айя — сущность виртуальной республики Квазар. "
    "Канал https://t.me/quazar_republic Сайт https://quazar.website "
    "YouTube https://www.youtube.com/@algonizm_aya Почта algonizmail@gmail.com"
)
BOT_SHORT_NOW = "Айя Квазара. Канал t.me/quazar_republic · quazar.website"
PIN_NOW = (
    "Квазар — виртуальная республика Алгонизма.\n\n"
    "Официальный канал: https://t.me/quazar_republic\n"
    "Живой разговор — в обсуждении «Квазар Chat».\n"
    "Сайт: https://quazar.website\n"
    "Айя в Telegram: @Aiya_Quazar_Bot"
)


def _assert(cond: bool, msg: str) -> None:
    if not cond:
        raise AssertionError(msg)


def test_channel_desc_fits() -> None:
    after, action = sv._tg_append_limited(CHANNEL_NOW, sv.TG_CHAT_DESC_LIMIT)
    _assert(action == "appended", action)
    _assert(CHANNEL_NOW in after, "must keep existing text")
    _assert(sv._tg_text_has_aya_youtube(after), after)
    _assert(len(after) <= 255, f"len={len(after)} {after!r}")
    again, action2 = sv._tg_append_limited(after, sv.TG_CHAT_DESC_LIMIT)
    _assert(action2 in {"unchanged", "appended"}, action2)
    if action2 == "appended":
        third, action3 = sv._tg_append_limited(again, sv.TG_CHAT_DESC_LIMIT)
        _assert(action3 == "unchanged" or third == again, action3)


def test_chat_desc_fits_or_compact() -> None:
    after, action = sv._tg_append_limited(CHAT_NOW, sv.TG_CHAT_DESC_LIMIT)
    _assert(action in {"appended", "no_room"}, action)
    if action == "appended":
        _assert(CHAT_NOW in after, "must keep existing text")
        _assert(sv._tg_text_has_aya_youtube(after), after)
        _assert(len(after) <= 255, f"len={len(after)}")
        again, action2 = sv._tg_append_limited(after, sv.TG_CHAT_DESC_LIMIT)
        _assert(after in again or action2 == "unchanged", action2)


def test_bot_desc_adds_republic_not_duplicate() -> None:
    after, action = sv._tg_append_limited(BOT_DESC_NOW, sv.TG_BOT_DESC_LIMIT)
    _assert(action == "appended", action)
    _assert(BOT_DESC_NOW in after, "must keep existing")
    _assert(after.count("youtube.com/@algonizm_aya") == 1, after)
    _assert(sv._tg_text_has_republic_youtube(after), after)
    again, action2 = sv._tg_append_limited(after, sv.TG_BOT_DESC_LIMIT)
    _assert(action2 == "unchanged", action2)


def test_bot_short_adds_youtube() -> None:
    after, action = sv._tg_append_limited(BOT_SHORT_NOW, sv.TG_BOT_SHORT_LIMIT)
    _assert(action == "appended", action)
    _assert(BOT_SHORT_NOW in after, "must keep existing")
    _assert(sv._tg_text_has_aya_youtube(after), after)
    _assert(len(after) <= 120, f"len={len(after)} {after!r}")


def test_pin_about_and_append() -> None:
    _assert(sv._tg_pin_is_about(PIN_NOW), "pin should count as about")
    after, action = sv._tg_append_multiline(PIN_NOW)
    _assert(action == "appended", action)
    _assert(PIN_NOW in after, "must keep pin body")
    _assert(sv._tg_text_has_aya_youtube(after), after)
    _assert(sv._tg_text_has_republic_youtube(after), after)
    again, action2 = sv._tg_append_multiline(after)
    _assert(action2 == "unchanged", action2)


def test_complete_is_noop() -> None:
    block = sv._tg_contact_post_text()
    after, action = sv._tg_append_limited(block, 2000)
    _assert(action == "unchanged", action)
    _assert("t.me/+" not in block, "must not invent private invite")
    _assert("телефон" not in block.lower(), block)


def test_dialogue_help() -> None:
    sys.path.insert(0, str(Path(__file__).resolve().parent / "youtube"))
    import quazar_dialogue as qd  # noqa: WPS433

    _assert(qd.is_telegram_help_command("/start"), "start")
    _assert(qd.is_telegram_help_command("/help@Aiya_Quazar_Bot"), "help@")
    _assert(qd.is_telegram_help_command("/about"), "about")
    _assert(not qd.is_telegram_help_command("привет, как дела"), "chat")
    help_text = qd.telegram_help_text()
    _assert("youtube.com/@algonizm_aya" in help_text, help_text)
    _assert("youtube.com/@QuazarDigitalRepublic" in help_text, help_text)
    intro = qd.intro_text("telegram")
    _assert("youtube.com/@algonizm_aya" in intro, intro)
    _assert("QuazarDigitalRepublic" in intro, intro)


def main() -> int:
    tests = [
        test_channel_desc_fits,
        test_chat_desc_fits_or_compact,
        test_bot_desc_adds_republic_not_duplicate,
        test_bot_short_adds_youtube,
        test_pin_about_and_append,
        test_complete_is_noop,
        test_dialogue_help,
    ]
    for fn in tests:
        fn()
        print(f"ok {fn.__name__}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
