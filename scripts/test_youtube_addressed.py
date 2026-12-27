#!/usr/bin/env python3
"""Unit tests: YouTube/Telegram addressee rules for Aya (no network)."""
from __future__ import annotations

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent / "youtube"))
import quazar_dialogue as qd  # noqa: E402


AYA = "UC_AYA_WATCH"
OTHER = "UC_VIEWER"
THIRD = "UC_OTHER_VIEWER"


def _assert(cond: bool, msg: str) -> None:
    if not cond:
        raise AssertionError(msg)


def test_top_level_on_watched_channel_is_for_us() -> None:
    item = {
        "kind": "top",
        "text": "Привет.",
        "authorChannelId": OTHER,
        "watchChannelId": AYA,
        "weOwnTop": False,
    }
    _assert(qd.youtube_event_is_for_us(item), "top-level on watched video must be for Aya")


def test_own_comment_is_not_for_us() -> None:
    item = {
        "kind": "top",
        "text": "мой пост",
        "authorChannelId": AYA,
        "watchChannelId": AYA,
    }
    _assert(not qd.youtube_event_is_for_us(item), "own comment must be skipped")
    # Posted as QDR while watching Quazar_Aya — still Aya, still silence.
    qdr_on_aya = {
        "kind": "thread_reply",
        "text": "@СергейВикторович707, принял. Продолжаем.",
        "authorChannelId": "UCTpUCMrMzeSMw50tGyEENlw",
        "watchChannelId": "UCPVLdujPGo8lADsUzuukOhA",
        "weOwnTop": False,
    }
    _assert(not qd.youtube_event_is_for_us(qdr_on_aya), "Aya's other channel is still own")


def test_reply_to_stranger_without_mention_is_not_for_us() -> None:
    item = {
        "kind": "thread_reply",
        "text": "согласен, тоже так думаю",
        "authorChannelId": THIRD,
        "watchChannelId": AYA,
        "weOwnTop": False,
    }
    _assert(not qd.youtube_event_is_for_us(item), "foreign thread without @ must be silence")
    _assert(not qd.is_addressed_to_us(item["text"]), "plain reply must not count as mention")


def test_mention_aiya_algonizm_is_for_us() -> None:
    item = {
        "kind": "thread_reply",
        "text": "@Aiya_Algonizm привет",
        "authorChannelId": OTHER,
        "watchChannelId": AYA,
        "weOwnTop": False,
    }
    _assert(qd.is_addressed_to_us(item["text"]), "@Aiya_Algonizm must match")
    _assert(qd.youtube_event_is_for_us(item), "reply with @Aiya_Algonizm is for Aya")


def test_mention_algonizm_aya_and_names() -> None:
    _assert(qd.is_addressed_to_us("@algonizm_aya как дела"), "@algonizm_aya")
    _assert(qd.is_addressed_to_us("Айя, скажи"), "name Айя")
    _assert(qd.is_addressed_to_us("Aiya hello"), "name Aiya")
    _assert(qd.is_addressed_to_us("секретарь, вопрос"), "name секретарь")
    _assert(qd.is_addressed_to_us("@Quazar_Aya hi"), "@Quazar_Aya")
    _assert(qd.is_addressed_to_us("@QuazarDigitalRepublic ping"), "@QuazarDigitalRepublic")


def test_reply_under_aya_top_is_for_us() -> None:
    item = {
        "kind": "thread_reply",
        "text": "ну и что",
        "authorChannelId": OTHER,
        "watchChannelId": AYA,
        "weOwnTop": True,
    }
    _assert(qd.youtube_event_is_for_us(item), "reply to Aya's own comment is for her")


def test_telegram_private_vs_group() -> None:
    _assert(
        qd.telegram_event_is_for_us(
            {"kind": "message", "chatType": "private", "fromId": "1", "text": "Привет.", "chatId": "100"}
        ),
        "DM is for Aya",
    )
    _assert(
        not qd.telegram_event_is_for_us(
            {
                "kind": "message",
                "chatType": "supergroup",
                "fromId": "1",
                "chatId": "-1001",
                "text": "привет всем",
            }
        ),
        "group without @/reply must be silence",
    )
    _assert(
        qd.telegram_event_is_for_us(
            {
                "kind": "message",
                "chatType": "supergroup",
                "fromId": "1",
                "chatId": "-1001",
                "text": "@Aiya_Quazar привет",
            }
        ),
        "group @Aiya_Quazar is for her",
    )
    _assert(
        qd.telegram_event_is_for_us(
            {
                "kind": "message",
                "chatType": "supergroup",
                "fromId": "1",
                "chatId": "-1001",
                "text": "ок",
                "replyToFromUs": True,
            }
        ),
        "reply to bot is for her",
    )
    _assert(
        not qd.telegram_event_is_for_us(
            {"kind": "channel_post", "fromId": "", "text": "пост канала", "chatType": "channel"}
        ),
        "anonymous channel_post: no auto-reply",
    )


def test_no_ack_and_no_forced_intro() -> None:
    yt = qd.dialogue_instructions("youtube", False)
    tg = qd.dialogue_instructions("telegram", False)
    for blob in (yt, tg):
        _assert("квитанц" in blob.lower() or "принял" in blob.lower(), blob)
        _assert("обязательн" not in blob.lower() or "знаком" not in blob, blob)
        _assert("виртуальной республики" in blob, blob)
        _assert("цифров" not in blob.lower(), blob)
    _assert(qd.is_receipt_ack("принял. Продолжаем."), "ack phrase")
    _assert(qd.is_receipt_ack("Услышал тебя"), "heard ack")
    _assert(
        qd.sanitize_public_reply("принял. Продолжаем.", incoming="Привет.") == "Привет.",
        "ack→greeting fallback",
    )
    _assert(qd.semantic_fallback_reply("Привет.") == "Привет.", "greeting fallback")
    help_text = qd.telegram_help_text()
    _assert("виртуальной республики" in help_text, help_text)


def main() -> int:
    tests = [
        test_top_level_on_watched_channel_is_for_us,
        test_own_comment_is_not_for_us,
        test_reply_to_stranger_without_mention_is_not_for_us,
        test_mention_aiya_algonizm_is_for_us,
        test_mention_algonizm_aya_and_names,
        test_reply_under_aya_top_is_for_us,
        test_telegram_private_vs_group,
        test_no_ack_and_no_forced_intro,
    ]
    for fn in tests:
        fn()
        print(f"ok {fn.__name__}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
