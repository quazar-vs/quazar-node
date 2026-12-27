#!/var/lib/quazar/venv-youtube/bin/python3
"""Алгонизм-связной (algonism-svyaznoy) — внешние каналы для Секретаря.

Канон: Секретарь → связной → внешний сервис.
Секретарь не держит внешние токены и не вызывает Google/IMAP API сам.

YouTube — подсистема: binary `quazar-youtube-agent`
(aliases: `algonism-svyaznoy`, legacy `algonism-youtube`).
Hands only: poll YouTube, report events, post replies, mail stub. Secretary decides text.

Commands:
  --cmd status|comments|watchlist|sync-likes|pending|reply|scopes|help
  --cmd usefulness|resolve-handle
  --cmd mail-status|mail-inbox
  --cmd telegram-status|telegram-updates|telegram-handle-update|telegram-send
  --cmd telegram-set-webhook|telegram-webhook-info|telegram-profile-update
  --cmd channels-status
  --cmd video-update --parent VIDEO_ID --text DESC [--handle TITLE]
  --cmd channel-update --channel UC… [--text FOOTER]
      (replace_footer: снимает прежний короткий блок связи и ставит полный;
       повторный запуск не плодит блоки; title/keywords не меняет)
  --cmd pending-actions [--parent VIDEO_ID --handle asked-telegram]
  --cmd reply --parent <topLevelCommentId> --text "..."
  --cmd pending [--channel UC…] [--bootstrap]
  natural language for status/comments/pending/mail/telegram

Env:
  HERMES_HOME / QUAZAR_YOUTUBE_HOME = /var/lib/quazar/youtube
  QUAZAR_SVYAZNOY_HOME = /var/lib/quazar/svyaznoy
  QUAZAR_SVYAZNOY_EMAIL_ENV = …/email.env
  YOUTUBE_CHANNEL_ID / QUAZAR_YOUTUBE_CHANNEL_ID = primary channel (UC…)
  YOUTUBE_CHANNEL_IDS / QUAZAR_YOUTUBE_CHANNEL_IDS = extra UC… ids (comma)
  YOUTUBE_CHANNEL_TITLE / QUAZAR_YOUTUBE_CHANNEL_TITLE = display name (optional)
  QUAZAR_MAILBOXES = extra inboxes (comma); Aiya may have several
  always: algonizmail@gmail.com + quazardr@gmail.com
  extra IMAP: svyaznoy/email-<local>.env
  extra OAuth: svyaznoy/google_token-<local>.json
  Telegram: /var/lib/quazar/svyaznoy/telegram.env (TELEGRAM_BOT_TOKEN, TELEGRAM_CHAT_ID,
            TELEGRAM_WEBHOOK_SECRET — for setWebhook secret_token; never commit)
  QUAZAR_CHANNELS_REGISTRY = …/channels-registry.json (additive; never delete)
"""
from __future__ import annotations

import argparse
import email
import email.header
import hashlib
import imaplib
import json
import os
import re
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime, timezone
from email.utils import parsedate_to_datetime
from pathlib import Path

def _load_dialogue():
    # Last insert wins (index 0). Prefer repo over stale hermes/lib copies.
    for d in (
        Path("/root/.hermes/lib"),
        Path("/var/lib/quazar/svyaznoy/youtube/lib"),
        Path("/var/lib/quazar/youtube/lib"),
        Path("/opt/quazar/scripts/youtube"),
    ):
        if d.is_dir() and str(d) not in sys.path:
            sys.path.insert(0, str(d))
    try:
        import quazar_dialogue as _qd  # type: ignore
        return _qd
    except Exception:
        return None


qd = _load_dialogue()

HOME = Path(
    os.environ.get(
        "HERMES_HOME",
        os.environ.get("QUAZAR_YOUTUBE_HOME", "/var/lib/quazar/youtube"),
    )
)
SVYAZNOY_HOME = Path(
    os.environ.get("QUAZAR_SVYAZNOY_HOME", "/var/lib/quazar/svyaznoy")
)
EMAIL_ENV = Path(
    os.environ.get(
        "QUAZAR_SVYAZNOY_EMAIL_ENV",
        str(SVYAZNOY_HOME / "email.env"),
    )
)
RUN = Path(os.environ.get("QUAZAR_YOUTUBE_RUN", "/usr/local/bin/quazar-youtube-run"))
TOKEN = HOME / "google_token.json"
STATE = HOME / "youtube_secretary_bridge_state.json"
INBOX = HOME / "inbox"
MAX_VIDEOS = int(os.environ.get("QUAZAR_YT_MAX_VIDEOS", "30"))
MAX_PENDING = int(os.environ.get("QUAZAR_YT_MAX_PENDING", "10"))

# Account-level Google identity first; YouTube Data API after a channel exists.
GOOGLE_ACCOUNT_SCOPES = [
    "openid",
    "https://www.googleapis.com/auth/userinfo.email",
    "https://www.googleapis.com/auth/userinfo.profile",
]
YOUTUBE_SCOPES = [
    "https://www.googleapis.com/auth/youtube.force-ssl",
    "https://www.googleapis.com/auth/youtube.readonly",
]
GMAIL_SCOPES = [
    "https://www.googleapis.com/auth/gmail.readonly",
]
WANTED_SCOPES = GOOGLE_ACCOUNT_SCOPES + YOUTUBE_SCOPES + GMAIL_SCOPES
GMAIL_READONLY = GMAIL_SCOPES[0]

# Previous QuazarVS channel (suspended / legacy). Kept for docs only.
LEGACY_CHANNEL_ID = "UCiKVQ7nwemLBAuEtOlr8rmw"
# Channel given to Aiya (QuazarDigitalRepublic). Watched when the token can see it.
DIGITAL_REPUBLIC_CHANNEL_ID = "UCTpUCMrMzeSMw50tGyEENlw"
AYA_COMM_CHANNEL_URL = "https://www.youtube.com/@algonizm_aya"
REP_COMM_CHANNEL_URL = "https://www.youtube.com/@QuazarDigitalRepublic"
AYA_COMM_FOOTER_MARK = "Связь с Квазаром (Айя):"
AYA_COMM_PHRASE = "Общаться можно на YouTube, в Telegram и на сайте."
TG_YT_PHRASE = "Общаться можно и на YouTube."
TG_CHAT_DESC_LIMIT = 255
TG_BOT_DESC_LIMIT = 512
TG_BOT_SHORT_LIMIT = 120
TG_MESSAGE_LIMIT = 4096
# Previous two-line YouTube-only footer — strip on replace, never keep beside the new block.
AYA_COMM_FOOTER_OLD = (
    "Канал для общения на YouTube: https://www.youtube.com/@algonizm_aya\n"
    "Это публичный канал Айи для общения."
)
AYA_COMM_FOOTER = (
    "Связь с Квазаром (Айя):\n"
    "Сайт (чат): https://quazar.website\n"
    "Telegram-канал: https://t.me/quazar_republic\n"
    "Telegram: @Aiya_Quazar · бот @Aiya_Quazar_Bot\n"
    "YouTube: https://www.youtube.com/@algonizm_aya · "
    "https://www.youtube.com/@QuazarDigitalRepublic\n"
    "Почта: algonizmail@gmail.com\n"
    "\n"
    "Общаться можно на YouTube, в Telegram и на сайте."
)
_OLD_COMM_FOOTER_RE = re.compile(
    r"(?:\n{1,2})?Канал для общения на YouTube:\s*"
    r"https://www\.youtube\.com/@algonizm_aya\s*"
    r"(?:\nЭто публичный канал Айи для общения\.)?",
    re.IGNORECASE,
)
_NEW_COMM_FOOTER_RE = re.compile(
    r"(?:\n{1,2})?Связь с Квазаром \(Айя\):[\s\S]*?"
    r"Общаться можно на YouTube, в Telegram и на сайте\.",
)
ALGONISM_MAILBOXES = (
    "algonizmail@gmail.com",
    "quazardr@gmail.com",
)
TELEGRAM_ENV = Path(
    os.environ.get(
        "QUAZAR_SVYAZNOY_TELEGRAM_ENV",
        str(SVYAZNOY_HOME / "telegram.env"),
    )
)
TELEGRAM_STATE = Path(
    os.environ.get(
        "QUAZAR_SVYAZNOY_TELEGRAM_STATE",
        str(SVYAZNOY_HOME / "telegram_bridge_state.json"),
    )
)
CHANNELS_REGISTRY = Path(
    os.environ.get(
        "QUAZAR_CHANNELS_REGISTRY",
        str(SVYAZNOY_HOME / "channels-registry.json"),
    )
)
PENDING_ACTIONS = Path(
    os.environ.get(
        "QUAZAR_SVYAZNOY_PENDING_ACTIONS",
        str(SVYAZNOY_HOME / "pending-actions.json"),
    )
)
NODE_URL = os.environ.get("QUAZAR_NODE_URL", "http://127.0.0.1:8080").rstrip("/")
NODE_ENV_FILE = Path(os.environ.get("QUAZAR_NODE_ENV", "/opt/quazar/.env"))
DEFAULT_GRANTOR = os.environ.get("QUAZAR_RESOURCE_GRANTOR", "seed-master-aiya-001")
DEAD_NOTIFY_CHAT = os.environ.get("QUAZAR_DEAD_ACCESS_CHAT", "-1006016246666")
_USABLE_SLOTS: set[str] | None = None
_PAUSED_SLOTS: set[str] = set()
YOUTUBE_CHANNEL_ENV = Path(
    os.environ.get("QUAZAR_YOUTUBE_CHANNEL_ENV", "/etc/quazar/youtube-channel.env")
)
# Seed only; merge into registry, never delete.
SEED_YOUTUBE = (
    {
        "id": "UCPVLdujPGo8lADsUzuukOhA",
        "handle": "@algonizm_aya",
        "title": "Quazar_Aya",
        "hint": "algonizmail@gmail.com",
    },
    {
        "id": DIGITAL_REPUBLIC_CHANNEL_ID,
        "handle": "@QuazarDigitalRepublic",
        "title": "QuazarDigitalRepublic",
        "hint": "quazardr@gmail.com",
    },
    {
        "id": LEGACY_CHANNEL_ID,
        "title": "QuazarVS-legacy",
        "legacy": True,
    },
)
SEED_TELEGRAM = (
    {
        "id": "-1005891267552",
        "username": "quazar_republic",
        "kind": "channel",
    },
    {
        "id": "-1006016246666",
        "kind": "discussion",
        "title": "Квазар Chat",
    },
)
SEED_MAIL = (
    {"addr": "algonizmail@gmail.com"},
    {"addr": "quazardr@gmail.com"},
)


def configured_channel_id() -> str:
    return (
        os.environ.get("YOUTUBE_CHANNEL_ID")
        or os.environ.get("QUAZAR_YOUTUBE_CHANNEL_ID")
        or ""
    ).strip()


def configured_channel_ids() -> list[str]:
    """All YouTube channel ids Aiya was given (config), minus legacy."""
    raw = (
        os.environ.get("YOUTUBE_CHANNEL_IDS")
        or os.environ.get("QUAZAR_YOUTUBE_CHANNEL_IDS")
        or ""
    )
    ids: list[str] = []
    for part in raw.replace(";", ",").split(","):
        cid = part.strip()
        if cid and cid != LEGACY_CHANNEL_ID and cid not in ids:
            ids.append(cid)
    one = configured_channel_id()
    if one and one != LEGACY_CHANNEL_ID and one not in ids:
        ids.insert(0, one)
    if DIGITAL_REPUBLIC_CHANNEL_ID not in ids:
        ids.append(DIGITAL_REPUBLIC_CHANNEL_ID)
    return ids


def configured_channel_title() -> str:
    return (
        os.environ.get("YOUTUBE_CHANNEL_TITLE")
        or os.environ.get("QUAZAR_YOUTUBE_CHANNEL_TITLE")
        or ""
    ).strip()


def now_iso() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def out(obj: dict) -> None:
    print(json.dumps(obj, ensure_ascii=False))


def classify_auth_error(exc: BaseException) -> str:
    msg = str(exc)
    low = msg.lower()
    if "invalid_grant" in low or "revoked" in low:
        return (
            "OAuth refresh failed (invalid_grant / revoked). "
            "Re-login Google OAuth for algonizmail@gmail.com; "
            f"write token to {TOKEN}."
        )
    if "authenticateduseraccountsuspended" in low.replace(" ", "") or "suspended" in low:
        return (
            "YouTube account suspended for this OAuth identity. "
            "Use a Google account that owns a live channel (or unsuspend), "
            "then set YOUTUBE_CHANNEL_ID and re-auth."
        )
    return msg[:400]


def google_creds(path: Path | None = None, *, persist_refresh: bool = True):
    """Load/refresh OAuth token. Does not require a YouTube channel."""
    from google.oauth2.credentials import Credentials
    from google.auth.transport.requests import Request

    token_path = path or TOKEN
    if not token_path.exists():
        raise RuntimeError(f"NOT_AUTHENTICATED token missing: {token_path}")
    creds = Credentials.from_authorized_user_file(str(token_path))
    if creds.expired and creds.refresh_token:
        creds.refresh(Request())
        if persist_refresh:
            token_path.write_text(creds.to_json())
            token_path.chmod(0o600)
    if not creds.valid:
        raise RuntimeError("OAuth token invalid — reauth required")
    return creds


def yt_build(token_path: Path | str | None = None, *, persist_refresh: bool = True):
    """YouTube client for one OAuth file. Default = primary TOKEN.

    Pass token_path to use a specific google_token*.json (filename/path only;
    never log the file body). To walk every key, use resolve_access_* /
    discover_google_token_files like channels-status.
    persist_refresh=False: refresh in memory only (do not rewrite the slot file).
    """
    from googleapiclient.discovery import build

    path = Path(token_path) if token_path else None
    creds = google_creds(path, persist_refresh=persist_refresh)
    return build("youtube", "v3", credentials=creds, cache_discovery=False), creds


def yt_build_from(path: Path):
    return yt_build(path)


def classify_channel_error(exc: BaseException) -> str:
    """invalid_grant / 404 playlist / forbidden — never include token bodies."""
    msg = str(exc)
    low = msg.lower()
    status, reason = http_error_info(exc)
    compact = (reason or "").lower().replace(" ", "")
    if "invalid_grant" in low or "revoked" in low:
        return "invalid_grant"
    if status == 404 or "notfound" in compact:
        if "playlist" in low or "playlist" in compact:
            return "404 playlist"
        return "404"
    if status in (401, 403) or "forbidden" in compact:
        return "forbidden"
    return (reason or msg)[:120]


def cmd_google_account() -> dict:
    """Who is logged in to Google — account API, no YouTube channel required."""
    try:
        creds = google_creds()
    except Exception as e:
        return {"ok": False, "cmd": "google-account", "error": classify_auth_error(e)}
    token = creds.token
    if not token:
        return {"ok": False, "cmd": "google-account", "error": "no access_token"}
    try:
        from urllib.request import Request as UrlRequest, urlopen

        req = UrlRequest(
            "https://www.googleapis.com/oauth2/v2/userinfo",
            headers={"Authorization": f"Bearer {token}", "Accept": "application/json"},
        )
        with urlopen(req, timeout=20) as resp:
            info = json.loads(resp.read().decode())
    except Exception as e:
        return {"ok": False, "cmd": "google-account", "error": classify_auth_error(e)}
    email = (info.get("email") or "").strip()
    expected = "algonizmail@gmail.com"
    youtube_mine = None
    try:
        yt, _ = yt_build()
        resp = yt.channels().list(part="id,snippet", mine=True).execute()
        items = resp.get("items") or []
        if items:
            youtube_mine = {
                "id": items[0].get("id"),
                "title": (items[0].get("snippet") or {}).get("title"),
            }
    except Exception:
        youtube_mine = None
    return {
        "ok": True,
        "cmd": "google-account",
        "email": email,
        "email_verified": bool(info.get("verified_email")),
        "name": info.get("name"),
        "google_id": info.get("id"),
        "expected_email": expected,
        "email_match": email.lower() == expected,
        "scopes": sorted(set(creds.scopes or [])),
        "token_path": str(TOKEN),
        "youtube_channel": youtube_mine,
        "note": (
            "Google account API OK."
            if youtube_mine
            else "Google account API OK. YouTube-канала у этого аккаунта ещё нет — это следующий шаг."
        ),
    }


def load_state() -> dict:
    if STATE.exists():
        try:
            return json.loads(STATE.read_text(encoding="utf-8"))
        except Exception:
            pass
    return {
        "version": 1,
        "bootstrappedAt": None,
        "seenCommentIds": [],
        "repliedTo": {},
        "channelId": None,
    }


def save_state(st: dict) -> None:
    st["updatedAt"] = now_iso()
    seen = st.get("seenCommentIds") or []
    if len(seen) > 8000:
        st["seenCommentIds"] = seen[-8000:]
    STATE.parent.mkdir(parents=True, exist_ok=True)
    STATE.write_text(json.dumps(st, ensure_ascii=False, indent=2), encoding="utf-8")


def write_inbox(event: dict) -> str:
    INBOX.mkdir(parents=True, exist_ok=True)
    eid = event.get("commentId") or event.get("id") or str(int(time.time()))
    path = INBOX / f"{now_iso().replace(':', '')}_{eid}.json"
    event = dict(event)
    event["notifiedAt"] = now_iso()
    path.write_text(json.dumps(event, ensure_ascii=False, indent=2), encoding="utf-8")
    return str(path)


def run_helper(script: str, args: list[str] | None = None, timeout: int = 180) -> dict:
    args = args or []
    env = os.environ.copy()
    env["HERMES_HOME"] = str(HOME)
    env["QUAZAR_YOUTUBE_HOME"] = str(HOME)
    cid = configured_channel_id()
    if cid:
        env.setdefault("YOUTUBE_CHANNEL_ID", cid)
        env.setdefault("QUAZAR_YOUTUBE_CHANNEL_ID", cid)
    try:
        r = subprocess.run(
            [str(RUN), script, *args],
            capture_output=True,
            text=True,
            timeout=timeout,
            env=env,
        )
    except Exception as e:
        return {"ok": False, "error": f"exec: {e}", "cmd": script}
    raw = (r.stdout or "").strip()
    err = (r.stderr or "").strip()
    if not raw:
        return {"ok": False, "error": err[:400] or f"empty rc={r.returncode}", "cmd": script}
    try:
        data = json.loads(raw)
    except Exception:
        try:
            data = json.loads(raw[raw.rfind("{") :])
        except Exception:
            return {"ok": False, "error": "non-json", "raw": raw[:500], "cmd": script}
    if isinstance(data, dict):
        data.setdefault("cmd", script)
        return data
    return {"ok": True, "cmd": script, "data": data}


def resolve_channel(yt) -> dict:
    """Return {id, title, uploadsPlaylistId} for configured or mine channel."""
    from googleapiclient.errors import HttpError

    want = configured_channel_id()
    title_hint = configured_channel_title()
    if want:
        try:
            resp = yt.channels().list(
                part="snippet,contentDetails,status",
                id=want,
            ).execute()
        except HttpError as e:
            raise RuntimeError(classify_auth_error(e)) from e
        items = resp.get("items") or []
        if not items:
            raise RuntimeError(
                f"Channel {want} not visible to this OAuth token "
                "(wrong Google account, no access, or private). "
                "Re-auth as the owner of that channel."
            )
        ch = items[0]
        uploads = (
            (ch.get("contentDetails") or {})
            .get("relatedPlaylists", {})
            .get("uploads")
        )
        if not uploads:
            raise RuntimeError(f"Channel {want} has no uploads playlist (contentDetails).")
        return {
            "id": ch["id"],
            "title": (ch.get("snippet") or {}).get("title") or title_hint or want,
            "uploadsPlaylistId": uploads,
            "source": "YOUTUBE_CHANNEL_ID",
            "status": ch.get("status") or {},
        }

    try:
        resp = yt.channels().list(part="snippet,contentDetails,status", mine=True).execute()
    except HttpError as e:
        raise RuntimeError(classify_auth_error(e)) from e
    items = resp.get("items") or []
    if not items:
        raise RuntimeError(
            "No channel for mine=true. Set YOUTUBE_CHANNEL_ID to the brand channel UC… id."
        )
    ch = items[0]
    uploads = (
        (ch.get("contentDetails") or {}).get("relatedPlaylists", {}).get("uploads")
    )
    if not uploads:
        raise RuntimeError("mine channel has no uploads playlist")
    return {
        "id": ch["id"],
        "title": (ch.get("snippet") or {}).get("title") or title_hint or ch["id"],
        "uploadsPlaylistId": uploads,
        "source": "mine",
        "status": ch.get("status") or {},
    }


def _channel_meta_from_item(ch: dict, source: str) -> dict | None:
    cid = (ch.get("id") or "").strip()
    if not cid or cid == LEGACY_CHANNEL_ID:
        return None
    uploads = (
        (ch.get("contentDetails") or {})
        .get("relatedPlaylists", {})
        .get("uploads")
    )
    if not uploads:
        return None
    return {
        "id": cid,
        "title": (ch.get("snippet") or {}).get("title") or cid,
        "uploadsPlaylistId": uploads,
        "source": source,
        "status": ch.get("status") or {},
    }


def fetch_channel_meta(yt, cid: str, source: str) -> dict | None:
    from googleapiclient.errors import HttpError

    cid = (cid or "").strip()
    if not cid or cid == LEGACY_CHANNEL_ID:
        return None
    try:
        resp = yt.channels().list(
            part="snippet,contentDetails,status",
            id=cid,
        ).execute()
    except HttpError:
        return None
    items = resp.get("items") or []
    if not items:
        return None
    return _channel_meta_from_item(items[0], source)


def list_watch_channels(yt) -> list[dict]:
    """Every YouTube channel given to Aiya that this OAuth token can see."""
    out: list[dict] = []
    seen: set[str] = set()

    def add(meta: dict | None) -> None:
        if not meta:
            return
        cid = meta.get("id") or ""
        if not cid or cid in seen or cid == LEGACY_CHANNEL_ID:
            return
        seen.add(cid)
        out.append(meta)

    for cid in configured_channel_ids():
        add(fetch_channel_meta(yt, cid, "config"))
    try:
        resp = yt.channels().list(
            part="snippet,contentDetails,status", mine=True
        ).execute()
        for ch in resp.get("items") or []:
            add(_channel_meta_from_item(ch, "mine"))
    except Exception:
        pass
    if not out:
        add(resolve_channel(yt))
    return out


def channel_watch_state(st: dict, channel_id: str) -> dict:
    """Per-channel seen/bootstrap; migrate v1 single-channel state once."""
    chans = st.setdefault("channels", {})
    slot = chans.setdefault(channel_id, {})
    if (
        not slot.get("seenCommentIds")
        and (st.get("channelId") or "").strip() == channel_id
    ):
        slot["seenCommentIds"] = list(st.get("seenCommentIds") or [])
        slot["repliedTo"] = dict(st.get("repliedTo") or {})
        if st.get("bootstrappedAt"):
            slot["bootstrappedAt"] = st.get("bootstrappedAt")
    slot.setdefault("seenCommentIds", [])
    slot.setdefault("repliedTo", {})
    return slot


def already_replied_by_us(yt, parent_id: str, my_channel_id: str) -> str | None:
    from googleapiclient.errors import HttpError

    page = None
    try:
        while True:
            resp = (
                yt.comments()
                .list(
                    part="snippet",
                    parentId=parent_id,
                    maxResults=100,
                    textFormat="plainText",
                    pageToken=page,
                )
                .execute()
            )
            for it in resp.get("items") or []:
                sn = it.get("snippet") or {}
                if (sn.get("authorChannelId") or {}).get("value") == my_channel_id:
                    return it.get("id")
            page = resp.get("nextPageToken")
            if not page:
                break
    except HttpError:
        return None
    return None


def list_replies_under(yt, parent_id: str) -> list[dict]:
    out, page = [], None
    while True:
        resp = (
            yt.comments()
            .list(
                part="snippet",
                parentId=parent_id,
                maxResults=100,
                textFormat="plainText",
                pageToken=page,
            )
            .execute()
        )
        out.extend(resp.get("items") or [])
        page = resp.get("nextPageToken")
        if not page:
            break
    return out


def log_skip(video_id: str, reason: str) -> None:
    print(
        f"algonism-svyaznoy: skip video {video_id}: {reason}",
        file=sys.stderr,
    )


def http_error_info(exc: BaseException) -> tuple[int | None, str]:
    """Return (HTTP status, API reason/message) for googleapiclient HttpError."""
    from googleapiclient.errors import HttpError

    if not isinstance(exc, HttpError):
        return None, str(exc)[:200]
    status = getattr(exc.resp, "status", None) if getattr(exc, "resp", None) else None
    reason = ""
    try:
        raw = exc.content
        if isinstance(raw, bytes):
            raw = raw.decode("utf-8", errors="replace")
        data = json.loads(raw or "{}")
        err = data.get("error") or {}
        errs = err.get("errors") or []
        if errs:
            reason = (errs[0].get("reason") or errs[0].get("message") or "").strip()
        if not reason:
            reason = (err.get("message") or "").strip()
    except Exception:
        reason = str(exc)[:200]
    return status, reason or str(exc)[:200]


def is_skippable_comments_error(exc: BaseException) -> bool:
    """Per-video commentThreads failures that must not abort pending/bootstrap."""
    status, reason = http_error_info(exc)
    compact = (reason or "").lower().replace(" ", "")
    if "commentsdisabled" in compact:
        return True
    if "videonotfound" in compact or "notfound" in compact:
        return True
    if "forbidden" in compact or "private" in compact:
        return True
    # Owner playlist can include scheduled/private; comments API returns 403.
    if status in (403, 404):
        return True
    return False


def filter_comment_poll_videos(yt, video_ids: list[str]) -> tuple[list[str], list[dict]]:
    """Keep public, already-live videos; skip private/unlisted/scheduled."""
    kept: list[str] = []
    skipped: list[dict] = []
    now = datetime.now(timezone.utc)
    for i in range(0, len(video_ids), 50):
        batch = video_ids[i : i + 50]
        resp = (
            yt.videos()
            .list(part="status", id=",".join(batch), maxResults=50)
            .execute()
        )
        by_id = {it["id"]: it for it in (resp.get("items") or [])}
        for vid in batch:
            it = by_id.get(vid)
            if not it:
                reason = "notFound"
                skipped.append({"videoId": vid, "reason": reason})
                log_skip(vid, reason)
                continue
            st = it.get("status") or {}
            privacy = (st.get("privacyStatus") or "").strip().lower()
            if privacy != "public":
                reason = f"privacyStatus={privacy or 'unknown'}"
                skipped.append({"videoId": vid, "reason": reason})
                log_skip(vid, reason)
                continue
            pub = (st.get("publishAt") or "").strip()
            if pub:
                try:
                    dt = datetime.fromisoformat(pub.replace("Z", "+00:00"))
                    if dt.tzinfo is None:
                        dt = dt.replace(tzinfo=timezone.utc)
                    if dt > now:
                        reason = f"scheduled publishAt={pub}"
                        skipped.append({"videoId": vid, "reason": reason})
                        log_skip(vid, reason)
                        continue
                except Exception:
                    pass
            kept.append(vid)
    return kept, skipped


def list_upload_videos(yt, uploads_playlist_id: str) -> tuple[list[str], list[dict]]:
    """Upload playlist ids filtered to public/live videos for comment polling."""
    from googleapiclient.errors import HttpError

    vids, page = [], None
    try:
        while len(vids) < MAX_VIDEOS:
            pl = (
                yt.playlistItems()
                .list(
                    part="contentDetails",
                    playlistId=uploads_playlist_id,
                    maxResults=min(50, MAX_VIDEOS - len(vids)),
                    pageToken=page,
                )
                .execute()
            )
            for it in pl.get("items") or []:
                vids.append(it["contentDetails"]["videoId"])
            page = pl.get("nextPageToken")
            if not page:
                break
    except HttpError as e:
        status = getattr(getattr(e, "resp", None), "status", None)
        if status in (404, 403):
            return [], [
                {
                    "videoId": uploads_playlist_id,
                    "reason": f"uploads_playlist_http_{status}",
                }
            ]
        raise
    return filter_comment_poll_videos(yt, vids)


def collect_pending(
    yt, my_id: str, uploads_playlist_id: str, st: dict, video_id: str = ""
) -> tuple[list[dict], list[dict]]:
    """New foreign tops under our videos + replies that are for Aya.

    Replies: full comments.list(parentId=) pagination (not only the ~5 inline
    replies from commentThreads). Own comments are skipped. Foreign threads
    without an address to Aya are not returned. Top-level on our videos and
    replies under Aya's own comment are returned.

    Videos with commentsDisabled / 403 / non-public are skipped (not a hard fail).
    """
    from googleapiclient.errors import HttpError

    seen = set(st.get("seenCommentIds") or [])
    replied = dict(st.get("repliedTo") or {})
    pending: list[dict] = []
    vids, skipped = list_upload_videos(yt, uploads_playlist_id)
    want_vid = (video_id or "").strip()
    if want_vid:
        vids = [want_vid] if want_vid in vids else [want_vid]

    for vid in vids:
        page = None
        try:
            while True:
                thr = (
                    yt.commentThreads()
                    .list(
                        part="snippet",
                        videoId=vid,
                        maxResults=100,
                        textFormat="plainText",
                        order="time",
                        pageToken=page,
                    )
                    .execute()
                )
                for t in thr.get("items") or []:
                    sn_thr = t.get("snippet") or {}
                    top = sn_thr["topLevelComment"]
                    sn = top["snippet"]
                    top_id = top["id"]
                    aid = (sn.get("authorChannelId") or {}).get("value")
                    we_own_top = aid == my_id or (
                        qd is not None and qd.is_our_youtube_author(aid, watch_channel_id=my_id)
                    )
                    total_replies = int(sn_thr.get("totalReplyCount") or 0)

                    # foreign top-level comments under our videos
                    if aid and aid != my_id and not (
                        qd is not None and qd.is_our_youtube_author(aid, watch_channel_id=my_id)
                    ):
                        if top_id not in replied and top_id not in seen:
                            ours = already_replied_by_us(yt, top_id, my_id)
                            if ours:
                                replied[top_id] = {
                                    "replyId": ours,
                                    "at": now_iso(),
                                    "videoId": vid,
                                    "source": "detected",
                                }
                                seen.add(top_id)
                            else:
                                pending.append(
                                    {
                                        "kind": "top",
                                        "commentId": top_id,
                                        "parentIdForInsert": top_id,
                                        "videoId": vid,
                                        "author": sn.get("authorDisplayName"),
                                        "authorChannelId": aid,
                                        "text": sn.get("textOriginal")
                                        or sn.get("textDisplay"),
                                        "publishedAt": sn.get("publishedAt"),
                                        "event": "YoutubeCommentPosted",
                                    }
                                )

                    # replies in thread (full pagination)
                    if total_replies <= 0 and not we_own_top:
                        continue
                    try:
                        items = list_replies_under(yt, top_id)
                    except HttpError:
                        continue

                    we_joined = top_id in replied or we_own_top
                    if not we_joined:
                        for it in items:
                            rs = it.get("snippet") or {}
                            if (rs.get("authorChannelId") or {}).get("value") == my_id:
                                we_joined = True
                                break

                    for it in items:
                        rs = it.get("snippet") or {}
                        rid = it.get("id")
                        raid = (rs.get("authorChannelId") or {}).get("value")
                        if not rid or not raid or raid == my_id:
                            continue
                        if qd is not None and qd.is_our_youtube_author(raid, watch_channel_id=my_id):
                            continue
                        if rid in seen or rid in replied:
                            continue
                        rtext = rs.get("textOriginal") or rs.get("textDisplay") or ""
                        event = {
                            "kind": "thread_reply",
                            "commentId": rid,
                            "parentIdForInsert": top_id,
                            "videoId": vid,
                            "author": rs.get("authorDisplayName"),
                            "authorChannelId": raid,
                            "text": rtext,
                            "publishedAt": rs.get("publishedAt"),
                            "event": "YoutubeCommentReplied",
                            "weJoined": we_joined,
                            "weOwnTop": we_own_top,
                            "watchChannelId": my_id,
                        }
                        # Own comments already skipped. Foreign thread without
                        # address to Aya: do not hand to Secretary.
                        if qd is not None:
                            if not qd.youtube_event_is_for_us(event):
                                continue
                        elif not we_own_top:
                            continue
                        pending.append(event)
                page = thr.get("nextPageToken")
                if not page:
                    break
        except HttpError as e:
            if is_skippable_comments_error(e):
                _, reason = http_error_info(e)
                reason = reason or "commentsUnavailable"
                skipped.append({"videoId": vid, "reason": reason})
                log_skip(vid, reason)
                continue
            raise

    st["seenCommentIds"] = sorted(seen)
    st["repliedTo"] = replied
    pending = [p for p in pending if p.get("commentId")]
    pending.sort(key=lambda x: x.get("publishedAt") or "")
    return pending[:MAX_PENDING], skipped


def maybe_reset_state_for_channel(st: dict, channel_id: str) -> bool:
    """If target channel changed, clear seen/bootstrap so we don't skip new events."""
    prev = (st.get("channelId") or "").strip()
    if prev and prev != channel_id:
        st["seenCommentIds"] = []
        st["repliedTo"] = {}
        st["bootstrappedAt"] = None
        st["channelId"] = channel_id
        st["channelSwitchedAt"] = now_iso()
        st["previousChannelId"] = prev
        return True
    st["channelId"] = channel_id
    return False


def bootstrap_seen(yt, uploads_playlist_id: str, st: dict) -> tuple[int, list[dict]]:
    from googleapiclient.errors import HttpError

    seen = set(st.get("seenCommentIds") or [])
    vids, skipped = list_upload_videos(yt, uploads_playlist_id)
    for vid in vids:
        page = None
        try:
            while True:
                thr = (
                    yt.commentThreads()
                    .list(
                        part="snippet",
                        videoId=vid,
                        maxResults=100,
                        order="time",
                        pageToken=page,
                    )
                    .execute()
                )
                for t in thr.get("items") or []:
                    sn_thr = t.get("snippet") or {}
                    top = sn_thr["topLevelComment"]
                    top_id = top["id"]
                    seen.add(top_id)
                    total = int(sn_thr.get("totalReplyCount") or 0)
                    if total > 0:
                        try:
                            for r in list_replies_under(yt, top_id):
                                if r.get("id"):
                                    seen.add(r["id"])
                        except Exception:
                            pass
                page = thr.get("nextPageToken")
                if not page:
                    break
        except HttpError as e:
            if is_skippable_comments_error(e):
                _, reason = http_error_info(e)
                reason = reason or "commentsUnavailable"
                skipped.append({"videoId": vid, "reason": reason})
                log_skip(vid, reason)
                continue
            raise
    st["seenCommentIds"] = sorted(seen)
    st["bootstrappedAt"] = now_iso()
    return len(seen), skipped


def cmd_scopes() -> dict:
    try:
        _yt, creds = yt_build()
        have = sorted(set(creds.scopes or []))
        missing = [s for s in WANTED_SCOPES if s not in have]
        return {
            "ok": True,
            "cmd": "scopes",
            "token_path": str(TOKEN),
            "configuredChannelId": configured_channel_id() or None,
            "scopes": have,
            "wanted": WANTED_SCOPES,
            "missing": missing,
            "note": (
                "youtube.force-ssl достаточно для комментариев. "
                "gmail.readonly — входящие Айи (приглашения на канал) без IMAP."
            ),
            "max_access": not missing
            or "https://www.googleapis.com/auth/youtube.force-ssl" in have,
        }
    except Exception as e:
        return {"ok": False, "cmd": "scopes", "error": classify_auth_error(e)}


# Citizenship usefulness (SVOD comment >50 chars; reply to Aiya ≥30).
USEFUL_TOP_MIN = 50
USEFUL_REPLY_MIN = 30
_SPAM_ONLY = {
    "first", "nice", "cool", "wow", "lol", "+", "👍", "🔥",
    "класс", "круто", "топ", "супер", "огонь", "нравится", "like", "liked",
}


def comment_is_useful(text: str, *, reply_to_aiya: bool) -> tuple[bool, str]:
    t = (text or "").strip()
    letters = sum(1 for c in t if c.isalpha())
    if letters < 8:
        return False, "too_few_letters"
    if re.fullmatch(r"[\W\d_]+", t, flags=re.UNICODE):
        return False, "no_words"
    urls = re.findall(r"https?://\S+", t, flags=re.I)
    if urls and (len("".join(urls)) / max(len(t), 1) > 0.5):
        return False, "link_spam"
    if t.lower() in _SPAM_ONLY:
        return False, "empty_praise"
    need = USEFUL_REPLY_MIN if reply_to_aiya else USEFUL_TOP_MIN
    if len(t) < need:
        return False, f"short<{need}"
    return True, "useful"


def cmd_resolve_handle(handle: str) -> dict:
    h = (handle or "").strip()
    if h.startswith("@"):
        h = h[1:]
    if h.lower().startswith("youtube.com/"):
        h = h.split("/")[-1]
    if h.lower().startswith("www.youtube.com/"):
        h = h.split("/")[-1]
    if not h:
        return {"ok": False, "cmd": "resolve-handle", "error": "empty handle"}
    try:
        yt, _ = yt_build()
        if re.fullmatch(r"UC[\w-]{22}", h):
            resp = yt.channels().list(part="id,snippet", id=h).execute()
        else:
            resp = yt.channels().list(part="id,snippet", forHandle=h).execute()
        items = resp.get("items") or []
        if not items:
            return {
                "ok": False,
                "cmd": "resolve-handle",
                "handle": h,
                "error": "channel not found",
            }
        it = items[0]
        sn = it.get("snippet") or {}
        return {
            "ok": True,
            "cmd": "resolve-handle",
            "handle": h,
            "id": it.get("id"),
            "title": sn.get("title"),
            "customUrl": sn.get("customUrl"),
        }
    except Exception as e:
        return {"ok": False, "cmd": "resolve-handle", "error": classify_auth_error(e)}


def _usefulness_for_channel(yt, ch: dict) -> tuple[list[dict], list[dict], int]:
    """Scan one channel. Returns (items, skipped_videos, videos_scanned)."""
    from googleapiclient.errors import HttpError

    my_id = ch["id"]
    vids, skipped = list_upload_videos(yt, ch["uploadsPlaylistId"])
    items: list[dict] = []
    for vid in vids:
        page = None
        try:
            while True:
                thr = (
                    yt.commentThreads()
                    .list(
                        part="snippet",
                        videoId=vid,
                        maxResults=100,
                        textFormat="plainText",
                        order="time",
                        pageToken=page,
                    )
                    .execute()
                )
                for t in thr.get("items") or []:
                    sn_thr = t.get("snippet") or {}
                    top = sn_thr["topLevelComment"]
                    sn = top["snippet"]
                    top_id = top["id"]
                    aid = (sn.get("authorChannelId") or {}).get("value")
                    we_own_top = aid == my_id
                    text = (sn.get("textOriginal") or sn.get("textDisplay") or "")
                    if aid and aid != my_id:
                        useful, reason = comment_is_useful(text, reply_to_aiya=False)
                        items.append(
                            {
                                "kind": "top",
                                "commentId": top_id,
                                "videoId": vid,
                                "author": sn.get("authorDisplayName"),
                                "authorChannelId": aid,
                                "text": text,
                                "publishedAt": sn.get("publishedAt"),
                                "replyToAiya": False,
                                "useful": useful,
                                "reason": reason,
                                "event": "YoutubeCommentPosted",
                                "watchChannelId": my_id,
                                "watchChannelTitle": ch.get("title"),
                            }
                        )
                    total_replies = int(sn_thr.get("totalReplyCount") or 0)
                    if total_replies <= 0 and not we_own_top:
                        continue
                    try:
                        replies = list_replies_under(yt, top_id)
                    except HttpError:
                        continue
                    for it in replies:
                        rs = it.get("snippet") or {}
                        rid = it.get("id")
                        raid = (rs.get("authorChannelId") or {}).get("value")
                        if not rid or not raid or raid == my_id:
                            continue
                        rtext = rs.get("textOriginal") or rs.get("textDisplay") or ""
                        useful, reason = comment_is_useful(
                            rtext, reply_to_aiya=we_own_top
                        )
                        items.append(
                            {
                                "kind": "thread_reply",
                                "commentId": rid,
                                "parentId": top_id,
                                "videoId": vid,
                                "author": rs.get("authorDisplayName"),
                                "authorChannelId": raid,
                                "text": rtext,
                                "publishedAt": rs.get("publishedAt"),
                                "replyToAiya": we_own_top,
                                "useful": useful,
                                "reason": reason,
                                "event": "YoutubeCommentReplied",
                                "watchChannelId": my_id,
                                "watchChannelTitle": ch.get("title"),
                            }
                        )
                page = thr.get("nextPageToken")
                if not page:
                    break
        except HttpError as e:
            if is_skippable_comments_error(e):
                continue
            raise
    return items, skipped, len(vids)


def cmd_usefulness() -> dict:
    """Scan every watched channel: who commented / who replied to Aiya."""
    try:
        yt, _ = yt_build()
        channels = list_watch_channels(yt)
        items: list[dict] = []
        skipped: list[dict] = []
        videos = 0
        watched: list[dict] = []
        for ch in channels:
            ch_items, ch_skip, nvid = _usefulness_for_channel(yt, ch)
            items.extend(ch_items)
            skipped.extend(ch_skip)
            videos += nvid
            watched.append(
                {
                    "id": ch["id"],
                    "title": ch.get("title"),
                    "videos": nvid,
                    "events": len(ch_items),
                }
            )
        useful_n = sum(1 for x in items if x.get("useful"))
        to_aiya = [x for x in items if x.get("replyToAiya")]
        authors = sorted(
            {
                (x.get("authorChannelId") or "")
                for x in items
                if x.get("useful") and x.get("authorChannelId")
            }
        )
        titles = ", ".join(c.get("title") or c["id"] for c in channels) or "—"
        return {
            "ok": True,
            "cmd": "usefulness",
            "channels": watched,
            "channelId": channels[0]["id"] if channels else None,
            "channel": titles,
            "videosScanned": videos,
            "skipped": skipped,
            "count": len(items),
            "usefulCount": useful_n,
            "repliesToAiya": len(to_aiya),
            "usefulAuthorChannelIds": authors,
            "items": items[:80],
            "reply": (
                f"Полезность на {titles}: каналов={len(channels)}, видео={videos}, "
                f"событий={len(items)}, полезных={useful_n}, "
                f"ответов Айе={len(to_aiya)}."
            ),
        }
    except Exception as e:
        return {"ok": False, "cmd": "usefulness", "error": classify_auth_error(e)}


def cmd_pending(bootstrap: bool = False, channel_id: str = "", video_id: str = "") -> dict:
    try:
        yt, _creds = yt_build()
        channels = list_watch_channels(yt)
        want = (channel_id or "").strip()
        if want:
            channels = [c for c in channels if c["id"] == want]
            if not channels:
                meta = fetch_channel_meta(yt, want, "cli")
                if meta:
                    channels = [meta]
                else:
                    return {
                        "ok": False,
                        "cmd": "pending",
                        "error": f"канал {want} недоступен этому OAuth",
                    }
        st = load_state()
        want_vid = (video_id or "").strip()
        if want_vid and channels:
            booted = [
                c
                for c in channels
                if channel_watch_state(st, c["id"]).get("bootstrappedAt")
            ]
            channels = (booted or channels)[:1]
        all_pending: list[dict] = []
        skipped_all: list[dict] = []
        inbox_paths: list[str] = []
        watched: list[dict] = []
        bootstrapped_n = 0
        for ch in channels:
            try:
                slot = channel_watch_state(st, ch["id"])
                need_boot = bootstrap or not slot.get("bootstrappedAt")
                if need_boot and not want_vid:
                    seen_n, skipped = bootstrap_seen(yt, ch["uploadsPlaylistId"], slot)
                    slot["bootstrappedAt"] = now_iso()
                    slot["title"] = ch.get("title")
                    skipped_all.extend(skipped)
                    bootstrapped_n += 1
                    watched.append(
                        {
                            "id": ch["id"],
                            "title": ch.get("title"),
                            "action": "bootstrap",
                            "seen": seen_n,
                            "pending": 0,
                        }
                    )
                    continue
                pending, skipped = collect_pending(
                    yt, ch["id"], ch["uploadsPlaylistId"], slot, video_id=video_id
                )
                for p in pending:
                    p["watchChannelId"] = ch["id"]
                    p["watchChannelTitle"] = ch.get("title")
                    seen = set(slot.get("seenCommentIds") or [])
                    seen.add(p["commentId"])
                    slot["seenCommentIds"] = sorted(seen)
                    inbox_paths.append(write_inbox(p))
                all_pending.extend(pending)
                skipped_all.extend(skipped)
                watched.append(
                    {
                        "id": ch["id"],
                        "title": ch.get("title"),
                        "action": "poll",
                        "pending": len(pending),
                    }
                )
            except Exception as ch_err:
                watched.append(
                    {
                        "id": ch.get("id"),
                        "title": ch.get("title"),
                        "action": "skip",
                        "error": classify_auth_error(ch_err)[:240],
                    }
                )
                skipped_all.append(
                    {
                        "videoId": ch.get("id"),
                        "reason": "channel_poll_error",
                    }
                )
        save_state(st)
        titles = ", ".join(c.get("title") or c["id"] for c in channels) or "—"
        reply = (
            f"Алгонизм-связной [{titles}]: новых событий — **{len(all_pending)}**"
            f" (каналов={len(channels)}, bootstrap={bootstrapped_n})."
            if all_pending or bootstrapped_n
            else f"Алгонизм-связной [{titles}]: новых комментариев нет."
        )
        return {
            "ok": True,
            "cmd": "pending",
            "action": "bootstrap" if bootstrapped_n and not all_pending else "poll",
            "channels": watched,
            "channel": titles,
            "channelId": channels[0]["id"] if channels else None,
            "pending": all_pending,
            "count": len(all_pending),
            "skipped": skipped_all,
            "skippedCount": len(skipped_all),
            "inbox": inbox_paths,
            "reply": reply,
        }
    except Exception as e:
        return {
            "ok": False,
            "cmd": "pending",
            "error": classify_auth_error(e),
            "configuredChannelId": configured_channel_id() or None,
        }


def cmd_reply(parent_id: str, text: str, source_comment_id: str | None = None) -> dict:
    parent_id = (parent_id or "").strip()
    text = (text or "").strip()
    if not parent_id or not text:
        return {"ok": False, "cmd": "reply", "error": "parent and text required"}
    try:
        yt, _ = yt_build()
        # Ensure we resolve/configured channel is reachable (auth check).
        ch = resolve_channel(yt)
        body = {"snippet": {"parentId": parent_id, "textOriginal": text[:9500]}}
        rid = yt.comments().insert(part="snippet", body=body).execute()["id"]
        st = load_state()
        key = source_comment_id or parent_id
        replied = dict(st.get("repliedTo") or {})
        replied[key] = {
            "replyId": rid,
            "at": now_iso(),
            "parentIdForInsert": parent_id,
            "source": "secretary",
            "channelId": ch["id"],
        }
        seen = set(st.get("seenCommentIds") or [])
        seen.add(key)
        seen.add(parent_id)
        st["repliedTo"] = replied
        st["seenCommentIds"] = sorted(seen)
        st["channelId"] = ch["id"]
        save_state(st)
        return {
            "ok": True,
            "cmd": "reply",
            "replyId": rid,
            "parentId": parent_id,
            "channelId": ch["id"],
            "channel": ch["title"],
            "reply": (
                f"Алгонизм-связной опубликовал ответ на канале {ch['title']} "
                f"(replyId=`{rid}`)."
            ),
        }
    except Exception as e:
        return {"ok": False, "cmd": "reply", "error": classify_auth_error(e)}


def cmd_comment_delete(comment_id: str) -> dict:
    """Delete one of our comments (youtube.comments.delete, force-ssl)."""
    comment_id = (comment_id or "").strip()
    if not comment_id:
        return {"ok": False, "cmd": "comment-delete", "error": "comment id required"}
    try:
        yt, _ = yt_build()
        ch = resolve_channel(yt)
        yt.comments().delete(id=comment_id).execute()
        st = load_state()
        replied = dict(st.get("repliedTo") or {})
        drop_keys = [k for k, meta in replied.items() if (meta or {}).get("replyId") == comment_id]
        for k in drop_keys:
            replied.pop(k, None)
        replied.pop(comment_id, None)
        st["repliedTo"] = replied
        save_state(st)
        return {
            "ok": True,
            "cmd": "comment-delete",
            "commentId": comment_id,
            "channelId": ch.get("id"),
            "channel": ch.get("title"),
            "reply": f"Удалила комментарий `{comment_id}`.",
        }
    except Exception as e:
        return {
            "ok": False,
            "cmd": "comment-delete",
            "commentId": comment_id,
            "error": classify_auth_error(e),
        }


def _parse_dotenv(path: Path) -> dict[str, str]:
    """Parse KEY=VALUE env file. Never log values."""
    out_map: dict[str, str] = {}
    if not path.is_file():
        return out_map
    try:
        raw = path.read_text(encoding="utf-8")
    except OSError:
        return out_map
    for line in raw.splitlines():
        s = line.strip()
        if not s or s.startswith("#") or "=" not in s:
            continue
        key, _, val = s.partition("=")
        key = key.strip()
        val = val.strip().strip("'").strip('"')
        if key:
            out_map[key] = val
    return out_map


def configured_mailboxes() -> list[str]:
    """Algonism inboxes Aiya was given, plus QUAZAR_MAILBOXES extras."""
    raw = os.environ.get("QUAZAR_MAILBOXES") or os.environ.get("MAIL_INBOXES") or ""
    out: list[str] = []
    for part in raw.replace(";", ",").split(","):
        addr = part.strip().lower()
        if addr and "@" in addr and addr not in out:
            out.append(addr)
    for addr in ALGONISM_MAILBOXES:
        if addr not in out:
            out.append(addr)
    return out


def mailbox_token_path(addr: str) -> Path | None:
    local = (addr.split("@")[0] or "").lower()
    for p in (
        SVYAZNOY_HOME / f"google_token-{local}.json",
        HOME / f"google_token-{local}.json",
    ):
        if p.is_file():
            return p
    return None


def mailbox_env_path(addr: str) -> Path:
    local = (addr.split("@")[0] or "").lower()
    extra = SVYAZNOY_HOME / f"email-{local}.env"
    if extra.is_file():
        return extra
    if EMAIL_ENV.is_file():
        cfg = load_email_cfg(EMAIL_ENV)
        if (cfg.get("user") or "").strip().lower() == addr:
            return EMAIL_ENV
    return extra


def load_email_cfg(path: Path | None = None) -> dict[str, str]:
    cfg = _parse_dotenv(path or EMAIL_ENV)
    return {
        "host": (cfg.get("IMAP_HOST") or "imap.gmail.com").strip(),
        "port": (cfg.get("IMAP_PORT") or "993").strip(),
        "user": (cfg.get("IMAP_USER") or "").strip(),
        "password": (cfg.get("IMAP_PASSWORD") or "").strip(),
        "path": str(path or EMAIL_ENV),
    }


_oauth_email_cache: str | None = None


def oauth_gmail_address() -> str:
    global _oauth_email_cache
    if _oauth_email_cache is not None:
        return _oauth_email_cache
    try:
        creds = google_creds()
        token = creds.token
        if not token:
            _oauth_email_cache = ""
            return ""
        from urllib.request import Request as UrlRequest, urlopen

        req = UrlRequest(
            "https://www.googleapis.com/oauth2/v2/userinfo",
            headers={"Authorization": f"Bearer {token}", "Accept": "application/json"},
        )
        with urlopen(req, timeout=20) as resp:
            info = json.loads(resp.read().decode())
        _oauth_email_cache = (info.get("email") or "").strip().lower()
    except Exception:
        _oauth_email_cache = ""
    return _oauth_email_cache or ""


def _decode_mime_header(value: str | None) -> str:
    if not value:
        return ""
    parts = email.header.decode_header(value)
    chunks: list[str] = []
    for frag, enc in parts:
        if isinstance(frag, bytes):
            chunks.append(frag.decode(enc or "utf-8", errors="replace"))
        else:
            chunks.append(str(frag))
    return " ".join(chunks).strip()


def _gmail_scope_ok(path: Path | None = None) -> tuple[bool, list[str]]:
    try:
        creds = google_creds(path)
    except Exception:
        return False, []
    have = sorted(set(creds.scopes or []))
    return GMAIL_READONLY in have, have


def _mailbox_transport(addr: str) -> dict:
    """How this Algonism inbox is reached. Never includes secrets."""
    addr = (addr or "").strip().lower()
    gmail_ok, _ = _gmail_scope_ok()
    oauth = oauth_gmail_address() if gmail_ok else ""
    env_path = mailbox_env_path(addr)
    extra_token = mailbox_token_path(addr)
    cfg = load_email_cfg(env_path) if env_path.is_file() else {}
    imap_user = (cfg.get("user") or "").strip().lower()
    imap_pw = bool(cfg.get("password"))
    imap_matches = imap_pw and (imap_user == addr or (not imap_user and env_path != EMAIL_ENV))
    if gmail_ok and oauth == addr:
        return {
            "mailbox": addr,
            "transport": "gmail-api",
            "ready": True,
            "path": str(TOKEN),
            "passwordSet": False,
        }
    if extra_token is not None:
        extra_ok, _ = _gmail_scope_ok(extra_token)
        if extra_ok:
            return {
                "mailbox": addr,
                "transport": "gmail-api",
                "ready": True,
                "path": str(extra_token),
                "passwordSet": False,
            }
    if imap_matches or (imap_pw and imap_user == addr):
        return {
            "mailbox": addr,
            "transport": "imap",
            "ready": True,
            "path": str(env_path),
            "passwordSet": True,
        }
    local = (addr.split("@")[0] or "").lower()
    return {
        "mailbox": addr,
        "transport": None,
        "ready": False,
        "path": str(extra_token or env_path),
        "passwordSet": imap_pw and imap_user == addr,
        "hint": (
            f"нужен OAuth `google_token-{local}.json` или IMAP в `{env_path.name}`"
        ),
    }


def cmd_mail_status() -> dict:
    """Gmail OAuth for the logged-in account; IMAP per extra Algonism mailbox."""
    example = SVYAZNOY_HOME / "email.env.example"
    gmail_ok, scopes = _gmail_scope_ok()
    boxes = [_mailbox_transport(a) for a in configured_mailboxes()]
    ready_n = sum(1 for b in boxes if b.get("ready"))
    lines = []
    for b in boxes:
        tr = b.get("transport") or "нет"
        mark = "смотрит" if b.get("ready") else "нет доступа"
        extra = b.get("hint") or ""
        lines.append(f"- {b['mailbox']}: {mark} ({tr}){(' — ' + extra) if extra else ''}")
    return {
        "ok": True,
        "cmd": "mail-status",
        "configured": ready_n > 0,
        "gmailOauth": gmail_ok,
        "oauthEmail": oauth_gmail_address() if gmail_ok else None,
        "mailboxes": boxes,
        "path": str(EMAIL_ENV),
        "scopes": scopes,
        "example": str(example) if example.is_file() else None,
        "reply": (
            f"Почта связного: ящиков={len(boxes)}, смотрит={ready_n}.\n"
            + "\n".join(lines)
        ),
    }


def _gmail_headers(msg: dict) -> dict[str, str]:
    headers = {
        (h.get("name") or "").lower(): (h.get("value") or "")
        for h in ((msg.get("payload") or {}).get("headers") or [])
    }
    date_s = headers.get("date") or ""
    try:
        date_iso = (
            parsedate_to_datetime(date_s).astimezone(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
        )
    except Exception:
        date_iso = date_s
    return {
        "id": msg.get("id") or "",
        "from": _decode_mime_header(headers.get("from")),
        "subject": _decode_mime_header(headers.get("subject")),
        "date": date_iso,
        "snippet": (msg.get("snippet") or "").strip(),
    }


def _gmail_list(service, query: str, limit: int) -> list[dict]:
    resp = (
        service.users()
        .messages()
        .list(userId="me", maxResults=limit, q=query)
        .execute()
    )
    out_msgs: list[dict] = []
    for it in resp.get("messages") or []:
        full = (
            service.users()
            .messages()
            .get(
                userId="me",
                id=it["id"],
                format="metadata",
                metadataHeaders=["From", "Subject", "Date"],
            )
            .execute()
        )
        out_msgs.append(_gmail_headers(full))
    return out_msgs


def _tag_mailbox(messages: list[dict], mailbox: str) -> list[dict]:
    out: list[dict] = []
    for m in messages:
        item = dict(m)
        item["mailbox"] = mailbox
        mid = str(item.get("id") or "")
        if mid and not mid.startswith(mailbox + ":"):
            item["id"] = f"{mailbox}:{mid}"
        elif not mid:
            raw = f"{mailbox}|{item.get('date')}|{item.get('from')}|{item.get('subject')}"
            item["id"] = mailbox + ":" + hashlib.sha256(raw.encode()).hexdigest()[:16]
        out.append(item)
    return out


def cmd_mail_inbox_gmail(limit: int, mailbox: str, token_path: Path | None = None) -> dict:
    from googleapiclient.discovery import build
    from googleapiclient.errors import HttpError

    creds = google_creds(token_path)
    gmail = build("gmail", "v1", credentials=creds, cache_discovery=False)
    try:
        messages = _tag_mailbox(_gmail_list(gmail, "", limit), mailbox)
        invites = _tag_mailbox(
            _gmail_list(
                gmail,
                "from:(noreply@youtube.com OR no-reply@youtube.com) "
                "(invite OR invitation OR приглаш OR editor OR manager "
                "OR permission OR доступ OR channel)",
                min(limit, 10),
            ),
            mailbox,
        )
    except HttpError as e:
        status, reason = http_error_info(e)
        hint = (
            "Включите Gmail API в проекте quazar-518013 и добавьте scope gmail.readonly "
            "в Data Access, затем перелогин OAuth."
            if "accessNotConfigured" in (reason or "") or status == 403
            else classify_auth_error(e)
        )
        return {
            "ok": False,
            "cmd": "mail-inbox",
            "mailbox": mailbox,
            "transport": "gmail-api",
            "error": f"Gmail API {status}: {reason}"[:400],
            "reply": f"Алгонизм-связной: почта `{mailbox}` Gmail API — {hint}",
        }
    lines = [
        f"{i + 1}. {m.get('date')} | {m.get('from')} | {m.get('subject')}"
        for i, m in enumerate(messages)
    ]
    inv_lines = [
        f"- {m.get('date')} | {m.get('subject')} | {(m.get('snippet') or '')[:180]}"
        for m in invites
    ]
    return {
        "ok": True,
        "cmd": "mail-inbox",
        "mailbox": mailbox,
        "transport": "gmail-api",
        "imapUser": mailbox,
        "count": len(messages),
        "limit": limit,
        "messages": messages,
        "youtubeInvites": invites,
        "reply": (
            f"Входящие Gmail `{mailbox}` (последние {len(messages)}):\n"
            + ("\n".join(lines) if lines else "(нет)")
            + "\n\nПриглашения YouTube:\n"
            + ("\n".join(inv_lines) if inv_lines else "(не найдено)")
        ),
    }


def cmd_mail_inbox_imap(cfg: dict[str, str], limit: int, mailbox: str) -> dict:
    try:
        port = int(cfg["port"] or "993")
    except ValueError:
        port = 993

    messages: list[dict] = []
    try:
        M = imaplib.IMAP4_SSL(cfg["host"], port)
        try:
            M.login(cfg["user"], cfg["password"])
            typ, _ = M.select("INBOX", readonly=True)
            if typ != "OK":
                return {
                    "ok": False,
                    "cmd": "mail-inbox",
                    "mailbox": mailbox,
                    "transport": "imap",
                    "error": "IMAP SELECT INBOX failed",
                    "reply": f"Алгонизм-связной: не удалось открыть INBOX `{mailbox}`.",
                }
            typ, data = M.search(None, "ALL")
            if typ != "OK" or not data or not data[0]:
                return {
                    "ok": True,
                    "cmd": "mail-inbox",
                    "mailbox": mailbox,
                    "transport": "imap",
                    "count": 0,
                    "messages": [],
                    "reply": f"INBOX `{mailbox}` пуст.",
                }
            ids = data[0].split()
            pick = ids[-limit:]
            pick.reverse()  # newest first
            for num in pick:
                typ, msg_data = M.fetch(
                    num, "(BODY.PEEK[HEADER.FIELDS (FROM SUBJECT DATE)])"
                )
                if typ != "OK" or not msg_data or not msg_data[0]:
                    continue
                raw = msg_data[0][1]
                if not isinstance(raw, (bytes, bytearray)):
                    continue
                msg = email.message_from_bytes(raw)
                date_s = msg.get("Date") or ""
                try:
                    date_iso = (
                        parsedate_to_datetime(date_s)
                        .astimezone(timezone.utc)
                        .strftime("%Y-%m-%dT%H:%M:%SZ")
                    )
                except Exception:
                    date_iso = date_s
                messages.append(
                    {
                        "from": _decode_mime_header(msg.get("From")),
                        "subject": _decode_mime_header(msg.get("Subject")),
                        "date": date_iso,
                    }
                )
            messages = _tag_mailbox(messages, mailbox)
        finally:
            try:
                M.logout()
            except Exception:
                pass
    except imaplib.IMAP4.error as e:
        err = re.sub(r"(?i)password[=:].*", "password=<redacted>", str(e))[:200]
        return {
            "ok": False,
            "cmd": "mail-inbox",
            "mailbox": mailbox,
            "transport": "imap",
            "error": f"IMAP auth/protocol: {err}",
            "reply": (
                f"Алгонизм-связной: IMAP не принял вход в `{mailbox}`. "
                "Проверь IMAP_USER/IMAP_PASSWORD в email-*.env "
                "(Gmail App Password) и что IMAP включён в аккаунте Google."
            ),
        }
    except OSError as e:
        return {
            "ok": False,
            "cmd": "mail-inbox",
            "mailbox": mailbox,
            "transport": "imap",
            "error": f"IMAP network: {e}"[:200],
            "reply": f"Алгонизм-связной: сеть/IMAP host `{mailbox}` — {e}",
        }

    lines = [
        f"{i + 1}. {m.get('date')} | {m.get('from')} | {m.get('subject')}"
        for i, m in enumerate(messages)
    ]
    return {
        "ok": True,
        "cmd": "mail-inbox",
        "mailbox": mailbox,
        "transport": "imap",
        "count": len(messages),
        "limit": limit,
        "imapUser": mailbox,
        "messages": messages,
        "reply": (
            f"Входящие `{mailbox}` (последние {len(messages)}):\n"
            + ("\n".join(lines) if lines else "(нет)")
        ),
    }


def _fetch_mailbox(addr: str, limit: int) -> dict:
    info = _mailbox_transport(addr)
    if not info.get("ready"):
        return {
            "ok": True,
            "cmd": "mail-inbox",
            "mailbox": addr,
            "configured": False,
            "transport": None,
            "messages": [],
            "count": 0,
            "reply": (
                f"Ящик `{addr}` дан Айе, но нет доступа. "
                + (info.get("hint") or "")
            ),
        }
    if info.get("transport") == "gmail-api":
        token_path = Path(info["path"]) if info.get("path") else TOKEN
        extra = token_path if token_path != TOKEN else None
        return cmd_mail_inbox_gmail(limit, addr, extra)
    cfg = load_email_cfg(mailbox_env_path(addr))
    if not (cfg.get("user") or "").strip():
        cfg["user"] = addr
    return cmd_mail_inbox_imap(cfg, limit, addr)


def cmd_mail_inbox(limit: int = 5, mailbox: str = "") -> dict:
    """All given Algonism inboxes: Gmail API for OAuth account, IMAP for extras."""
    limit = max(1, min(int(limit or 5), 20))
    boxes = configured_mailboxes()
    want = (mailbox or "").strip().lower()
    if want:
        boxes = [b for b in boxes if b == want or b.startswith(want)]
        if not boxes:
            return {
                "ok": False,
                "cmd": "mail-inbox",
                "error": f"ящик {mailbox} не в списке наблюдения",
            }
    results = [_fetch_mailbox(addr, limit) for addr in boxes]
    messages: list[dict] = []
    invites: list[dict] = []
    replies: list[str] = []
    watched = 0
    for one in results:
        if one.get("ok") and one.get("transport"):
            watched += 1
        messages.extend(one.get("messages") or [])
        invites.extend(one.get("youtubeInvites") or [])
        if one.get("reply"):
            replies.append(str(one["reply"]))
    any_err = next((r for r in results if not r.get("ok") and r.get("transport")), None)
    return {
        "ok": True if watched or not any_err else False,
        "cmd": "mail-inbox",
        "count": len(messages),
        "limit": limit,
        "mailboxes": [
            {
                "mailbox": r.get("mailbox"),
                "ok": r.get("ok"),
                "transport": r.get("transport"),
                "configured": r.get("configured", bool(r.get("transport"))),
                "count": r.get("count") or 0,
                "error": r.get("error"),
            }
            for r in results
        ],
        "messages": messages,
        "youtubeInvites": invites,
        "error": (any_err or {}).get("error") if watched == 0 else None,
        "reply": "\n\n".join(replies) if replies else "Нет настроенных ящиков.",
    }


def load_telegram_cfg() -> dict[str, str]:
    cfg = _parse_dotenv(TELEGRAM_ENV)
    token = (
        os.environ.get("TELEGRAM_BOT_TOKEN")
        or cfg.get("TELEGRAM_BOT_TOKEN")
        or ""
    ).strip()
    chat = (
        os.environ.get("TELEGRAM_CHANNEL_ID")
        or os.environ.get("TELEGRAM_CHAT_ID")
        or cfg.get("TELEGRAM_CHANNEL_ID")
        or cfg.get("TELEGRAM_CHAT_ID")
        or ""
    ).strip()
    proxy = (
        os.environ.get("TELEGRAM_PROXY")
        or cfg.get("TELEGRAM_PROXY")
        or ""
    ).strip()
    webhook_secret = (
        os.environ.get("TELEGRAM_WEBHOOK_SECRET")
        or os.environ.get("QUAZAR_TELEGRAM_WEBHOOK_SECRET")
        or cfg.get("TELEGRAM_WEBHOOK_SECRET")
        or ""
    ).strip()
    webhook_url = (
        os.environ.get("QUAZAR_TELEGRAM_WEBHOOK_URL")
        or cfg.get("TELEGRAM_WEBHOOK_URL")
        or "https://quazar.website/hooks/telegram"
    ).strip()
    return {
        "token": token,
        "chat": chat,
        "proxy": proxy,
        "webhook_secret": webhook_secret,
        "webhook_url": webhook_url,
    }


def load_telegram_state() -> dict:
    if TELEGRAM_STATE.exists():
        try:
            return json.loads(TELEGRAM_STATE.read_text(encoding="utf-8"))
        except Exception:
            pass
    return {"version": 1, "offset": 0, "seenIds": []}


def save_telegram_state(st: dict) -> None:
    st["updatedAt"] = now_iso()
    TELEGRAM_STATE.parent.mkdir(parents=True, exist_ok=True)
    TELEGRAM_STATE.write_text(
        json.dumps(st, ensure_ascii=False, indent=2), encoding="utf-8"
    )


def ensure_telegram_bot_id(st: dict) -> int | None:
    """Cache getMe id in telegram_bridge_state.json (once)."""
    raw = st.get("botId")
    if raw is not None and raw != "":
        try:
            return int(raw)
        except (TypeError, ValueError):
            pass
    try:
        me = telegram_api("getMe").get("result") or {}
    except Exception:
        return None
    bot_id = me.get("id")
    if bot_id is None:
        return None
    st["botId"] = bot_id
    st["botUsername"] = me.get("username") or ""
    save_telegram_state(st)
    try:
        return int(bot_id)
    except (TypeError, ValueError):
        return None


def telegram_api(method: str, params: dict[str, str] | None = None) -> dict:
    cfg = load_telegram_cfg()
    token = cfg["token"]
    if not token:
        raise RuntimeError(
            "telegram not configured (svyaznoy/telegram.env TELEGRAM_BOT_TOKEN)"
        )
    from urllib.parse import urlencode
    from urllib.request import Request, urlopen

    url = f"https://api.telegram.org/bot{token}/{method}"
    encoded = urlencode(params or {}).encode("utf-8")
    proxy = cfg["proxy"]
    if proxy:
        import subprocess

        r = subprocess.run(
            [
                "curl",
                "-fsS",
                "--max-time",
                "20",
                "-x",
                proxy,
                "-X",
                "POST",
                "-d",
                encoded.decode("utf-8"),
                url,
            ],
            capture_output=True,
            text=True,
        )
        if r.returncode != 0:
            raise RuntimeError((r.stderr or r.stdout or "telegram curl failed")[:300])
        raw = r.stdout
    else:
        req = Request(
            url,
            data=encoded,
            method="POST",
            headers={
                "Accept": "application/json",
                "Content-Type": "application/x-www-form-urlencoded",
            },
        )
        with urlopen(req, timeout=20) as resp:
            raw = resp.read().decode("utf-8", errors="replace")
    data = json.loads(raw)
    if not data.get("ok"):
        raise RuntimeError(str(data.get("description") or "telegram API error")[:300])
    return data


def _tg_chat_id(obj: dict) -> str:
    chat = obj.get("chat") or {}
    if chat.get("id") is not None:
        return str(chat.get("id"))
    return str(chat.get("username") or "")


def _tg_matches(chat_filter: str, chat_id: str, username: str) -> bool:
    if not chat_filter:
        return True
    want = chat_filter.lstrip("@").lower()
    if chat_id.lstrip("-") == want.lstrip("-"):
        return True
    if username.lower() == want:
        return True
    if chat_id.lower() == chat_filter.lower():
        return True
    return False


def cmd_telegram_status() -> dict:
    cfg = load_telegram_cfg()
    if not cfg["token"]:
        return {
            "ok": True,
            "cmd": "telegram-status",
            "configured": False,
            "path": str(TELEGRAM_ENV),
            "reply": (
                "Telegram связного не настроен. Положите TELEGRAM_BOT_TOKEN "
                f"в {TELEGRAM_ENV} (канал, который дали Айе)."
            ),
        }
    try:
        me = telegram_api("getMe").get("result") or {}
        username = me.get("username") or ""
        chat_info: dict | None = None
        if cfg["chat"]:
            try:
                chat_info = telegram_api("getChat", {"chat_id": cfg["chat"]}).get(
                    "result"
                ) or {}
            except Exception as e:
                chat_info = {"error": str(e)[:200]}
        title = ""
        if isinstance(chat_info, dict):
            title = str(chat_info.get("title") or chat_info.get("username") or "")
        reply = (
            f"Telegram связного: бот @{username or '—'}; "
            f"фильтр чата/канала={cfg['chat'] or 'все, куда бот добавлен'}"
        )
        if title:
            reply += f"; чат «{title}»"
        reply += "."
        return {
            "ok": True,
            "cmd": "telegram-status",
            "configured": True,
            "bot": username or None,
            "botId": me.get("id"),
            "chatFilter": cfg["chat"] or None,
            "chat": (
                {"id": chat_info.get("id"), "title": title, "type": chat_info.get("type")}
                if isinstance(chat_info, dict) and not chat_info.get("error")
                else chat_info
            ),
            "proxy": bool(cfg["proxy"]),
            "reply": reply,
        }
    except Exception as e:
        return {
            "ok": False,
            "cmd": "telegram-status",
            "configured": True,
            "error": str(e)[:300],
        }


TELEGRAM_WEBHOOK_ALLOWED_UPDATES = [
    "message",
    "edited_message",
    "channel_post",
    "callback_query",
]


def normalize_telegram_update(
    upd: dict,
    bot_id: int | None,
    chat_filter: str,
) -> dict | None:
    """Turn one Bot API update into the secretary/svyaznoy event shape.

    Shared by getUpdates poll and webhook `--cmd telegram-handle-update`.
    Never includes the bot token. Returns None if the update is ours/a bot
    or does not match the optional chat filter.
    """
    if not isinstance(upd, dict):
        return None
    uid = int(upd.get("update_id") or 0)
    cq = upd.get("callback_query") if isinstance(upd.get("callback_query"), dict) else None
    post: dict | None = None
    kind = "message"
    frm: dict = {}
    text = ""
    if cq is not None:
        post = cq.get("message") if isinstance(cq.get("message"), dict) else {}
        frm = cq.get("from") if isinstance(cq.get("from"), dict) else {}
        text = str(cq.get("data") or "").strip()
        kind = "callback_query"
        if not isinstance(post, dict):
            post = {}
    else:
        if upd.get("channel_post") or upd.get("edited_channel_post"):
            kind = "channel_post"
            post = upd.get("channel_post") or upd.get("edited_channel_post")
        elif upd.get("message") or upd.get("edited_message"):
            kind = "message"
            post = upd.get("message") or upd.get("edited_message")
        if not isinstance(post, dict):
            return None
        frm = post.get("from") if isinstance(post.get("from"), dict) else {}
        text = (post.get("text") or post.get("caption") or "").strip()
    from_id = frm.get("id")
    is_bot = bool(frm.get("is_bot"))
    if is_bot:
        return None
    if bot_id is not None and from_id is not None:
        try:
            if int(from_id) == bot_id:
                return None
        except (TypeError, ValueError):
            pass
    chat = post.get("chat") or {}
    if not isinstance(chat, dict):
        chat = {}
    chat_id = _tg_chat_id(post) if post else str(chat.get("id") or "")
    username = str(chat.get("username") or "")
    if not _tg_matches(chat_filter, chat_id, username):
        return None
    reply_to = (
        post.get("reply_to_message")
        if isinstance(post.get("reply_to_message"), dict)
        else {}
    )
    rt_from = reply_to.get("from") if isinstance(reply_to.get("from"), dict) else {}
    rt_from_id = rt_from.get("id")
    rt_username = str(rt_from.get("username") or "")
    rt_is_bot = bool(rt_from.get("is_bot"))
    reply_to_us = False
    if bot_id is not None and rt_from_id is not None:
        try:
            reply_to_us = int(rt_from_id) == int(bot_id)
        except (TypeError, ValueError):
            reply_to_us = False
    if rt_username.lower() in {"aiya_quazar", "aiya_quazar_bot"}:
        reply_to_us = True
    return {
        "updateId": uid,
        "kind": kind,
        "chatId": chat_id,
        "chatType": chat.get("type") or "",
        "chatTitle": chat.get("title") or chat.get("username") or chat_id,
        "from": (frm.get("username") or frm.get("first_name") or ""),
        "fromUsername": frm.get("username") or "",
        "fromFirstName": frm.get("first_name") or "",
        "fromId": str(from_id) if from_id is not None else "",
        "isBot": is_bot,
        "text": text,
        "date": post.get("date") if post else None,
        "messageId": post.get("message_id") if post else None,
        "replyToMessageId": reply_to.get("message_id"),
        "replyToIsBot": rt_is_bot,
        "replyToUsername": rt_username,
        "replyToFromId": str(rt_from_id) if rt_from_id is not None else "",
        "replyToFromUs": reply_to_us,
    }


def _telegram_webhook_url_active() -> str:
    """Return configured webhook URL from getWebhookInfo, else empty. Never logs token."""
    try:
        info = telegram_api("getWebhookInfo").get("result") or {}
    except Exception:
        return ""
    if not isinstance(info, dict):
        return ""
    return str(info.get("url") or "").strip()


def cmd_telegram_updates(limit: int = 20) -> dict:
    cfg = load_telegram_cfg()
    if not cfg["token"]:
        return {
            "ok": True,
            "cmd": "telegram-updates",
            "configured": False,
            "updates": [],
            "count": 0,
            "reply": "Telegram не настроен — пропускаю наблюдение канала.",
        }
    hook_url = _telegram_webhook_url_active()
    if hook_url:
        return {
            "ok": True,
            "cmd": "telegram-updates",
            "configured": True,
            "webhook": True,
            "updates": [],
            "count": 0,
            "reply": "Telegram webhook активен — getUpdates не вызываю (иначе 409).",
        }
    st = load_telegram_state()
    offset = int(st.get("offset") or 0)
    bot_id = ensure_telegram_bot_id(st)
    try:
        payload = telegram_api(
            "getUpdates",
            {
                "offset": str(offset),
                "timeout": "0",
                "allowed_updates": json.dumps(TELEGRAM_WEBHOOK_ALLOWED_UPDATES),
            },
        )
    except Exception as e:
        return {
            "ok": False,
            "cmd": "telegram-updates",
            "error": _tg_redact(str(e)),
        }
    raw = payload.get("result") or []
    if not isinstance(raw, list):
        raw = []
    updates: list[dict] = []
    max_id = offset
    chat_filter = cfg["chat"]
    for upd in raw:
        if not isinstance(upd, dict):
            continue
        uid = int(upd.get("update_id") or 0)
        if uid >= max_id:
            max_id = uid + 1
        item = normalize_telegram_update(upd, bot_id, chat_filter)
        if item is None:
            continue
        updates.append(item)
        if len(updates) >= max(1, min(limit, 50)):
            break
    st["offset"] = max_id
    save_telegram_state(st)
    titles = ", ".join(sorted({u.get("chatTitle") or "" for u in updates if u.get("chatTitle")}))
    return {
        "ok": True,
        "cmd": "telegram-updates",
        "configured": True,
        "webhook": False,
        "updates": updates,
        "count": len(updates),
        "offset": max_id,
        "reply": (
            f"Telegram: новых сообщений/постов — **{len(updates)}**"
            + (f" ({titles})" if titles else "")
            + "."
            if updates
            else "Telegram: новых постов нет."
        ),
    }


def cmd_telegram_handle_update(raw: str) -> dict:
    """Parse one Bot API update JSON (webhook body) without getUpdates."""
    cfg = load_telegram_cfg()
    if not cfg["token"]:
        return {
            "ok": True,
            "cmd": "telegram-handle-update",
            "configured": False,
            "updates": [],
            "count": 0,
            "reply": "Telegram не настроен.",
        }
    try:
        payload = json.loads(raw or "")
    except json.JSONDecodeError as e:
        return {
            "ok": False,
            "cmd": "telegram-handle-update",
            "error": f"invalid json: {e}",
        }
    items: list = []
    if isinstance(payload, dict) and payload.get("update_id") is not None:
        items = [payload]
    elif isinstance(payload, dict) and isinstance(payload.get("result"), list):
        items = payload["result"]
    elif isinstance(payload, list):
        items = payload
    else:
        return {
            "ok": False,
            "cmd": "telegram-handle-update",
            "error": "expected update object or list",
        }
    st = load_telegram_state()
    bot_id = ensure_telegram_bot_id(st)
    chat_filter = cfg["chat"]
    updates: list[dict] = []
    for upd in items:
        item = normalize_telegram_update(upd, bot_id, chat_filter)
        if item is not None:
            updates.append(item)
    return {
        "ok": True,
        "cmd": "telegram-handle-update",
        "configured": True,
        "updates": updates,
        "count": len(updates),
        "reply": f"Telegram webhook: разобрано обновлений — {len(updates)}.",
    }


def cmd_telegram_set_webhook() -> dict:
    cfg = load_telegram_cfg()
    if not cfg["token"]:
        return {
            "ok": False,
            "cmd": "telegram-set-webhook",
            "error": "telegram not configured (svyaznoy/telegram.env)",
        }
    secret = cfg.get("webhook_secret") or ""
    url = cfg.get("webhook_url") or "https://quazar.website/hooks/telegram"
    if not secret:
        return {
            "ok": False,
            "cmd": "telegram-set-webhook",
            "error": "TELEGRAM_WEBHOOK_SECRET missing in telegram.env",
        }
    try:
        telegram_api(
            "setWebhook",
            {
                "url": url,
                "secret_token": secret,
                "allowed_updates": json.dumps(TELEGRAM_WEBHOOK_ALLOWED_UPDATES),
                "drop_pending_updates": "false",
            },
        )
        info = telegram_api("getWebhookInfo").get("result") or {}
        pending = info.get("pending_update_count") if isinstance(info, dict) else None
        got_url = str((info or {}).get("url") or "") if isinstance(info, dict) else ""
        return {
            "ok": True,
            "cmd": "telegram-set-webhook",
            "url": got_url or url,
            "pendingUpdateCount": pending,
            "reply": (
                f"Telegram setWebhook ok url={got_url or url} "
                f"pending={pending}."
            ),
        }
    except Exception as e:
        return {
            "ok": False,
            "cmd": "telegram-set-webhook",
            "error": _tg_redact(str(e)),
        }


def cmd_telegram_webhook_info() -> dict:
    cfg = load_telegram_cfg()
    if not cfg["token"]:
        return {
            "ok": False,
            "cmd": "telegram-webhook-info",
            "error": "telegram not configured (svyaznoy/telegram.env)",
        }
    try:
        info = telegram_api("getWebhookInfo").get("result") or {}
        if not isinstance(info, dict):
            info = {}
        url = str(info.get("url") or "")
        pending = info.get("pending_update_count")
        last_err = info.get("last_error_message") or ""
        return {
            "ok": True,
            "cmd": "telegram-webhook-info",
            "url": url,
            "pendingUpdateCount": pending,
            "hasCustomCertificate": bool(info.get("has_custom_certificate")),
            "allowedUpdates": info.get("allowed_updates"),
            "lastErrorMessage": _tg_redact(str(last_err)) if last_err else None,
            "reply": (
                f"Telegram webhook url={url or '(empty)'} pending={pending}."
            ),
        }
    except Exception as e:
        return {
            "ok": False,
            "cmd": "telegram-webhook-info",
            "error": _tg_redact(str(e)),
        }


def cmd_telegram_send(text: str, chat_id: str = "", reply_to: str = "") -> dict:
    cfg = load_telegram_cfg()
    if not cfg["token"]:
        return {
            "ok": False,
            "cmd": "telegram-send",
            "error": "telegram not configured (svyaznoy/telegram.env)",
        }
    chat = (chat_id or cfg["chat"]).strip()
    body = (text or "").strip()
    if not chat:
        return {
            "ok": False,
            "cmd": "telegram-send",
            "error": "нужен TELEGRAM_CHAT_ID / --channel",
        }
    if not body:
        return {"ok": False, "cmd": "telegram-send", "error": "пустой текст"}
    params: dict[str, str] = {"chat_id": chat, "text": body[:3500]}
    parent = str(reply_to or "").strip()
    if parent:
        params["reply_to_message_id"] = parent
        params["allow_sending_without_reply"] = "true"
    try:
        telegram_api("sendMessage", params)
        return {
            "ok": True,
            "cmd": "telegram-send",
            "chatId": chat,
            "replyTo": parent or None,
            "reply": f"Telegram: отправлено в {chat}.",
        }
    except Exception as e:
        return {"ok": False, "cmd": "telegram-send", "error": _tg_redact(str(e))}


def _tg_redact(msg: str) -> str:
    """Never leak the bot token in errors or reports."""
    text = str(msg or "")
    try:
        token = load_telegram_cfg().get("token") or ""
    except Exception:
        token = ""
    if token:
        text = text.replace(token, "***")
    return text[:300]


def _tg_tail(text: str, n: int = 80) -> str:
    raw = (text or "").replace("\n", " ").strip()
    if len(raw) <= n:
        return raw
    return "…" + raw[-n:]


def _tg_text_has_aya_youtube(text: str) -> bool:
    t = (text or "").lower()
    return "youtube.com/@algonizm_aya" in t or "@algonizm_aya" in t


def _tg_text_has_republic_youtube(text: str) -> bool:
    t = (text or "").lower()
    return (
        "youtube.com/@quazardigitalrepublic" in t
        or "@quazardigitalrepublic" in t
    )


def _tg_text_has_yt_phrase(text: str) -> bool:
    t = (text or "").replace("ё", "е").lower()
    return (
        "общаться можно и на youtube" in t
        or "общаться можно на youtube" in t
    )


def _tg_youtube_block_complete(text: str) -> bool:
    return _tg_text_has_aya_youtube(text) and _tg_text_has_republic_youtube(text)


def _tg_compact_additions(current: str) -> list[str]:
    """Longest-first snippets to append; first that fits the caller’s limit wins."""
    has_aya = _tg_text_has_aya_youtube(current)
    has_rep = _tg_text_has_republic_youtube(current)
    has_phrase = _tg_text_has_yt_phrase(current)
    out: list[str] = []
    if not has_aya and not has_rep:
        out.extend(
            [
                (
                    f" YouTube: {AYA_COMM_CHANNEL_URL} · {REP_COMM_CHANNEL_URL}. "
                    f"{TG_YT_PHRASE}"
                ),
                f" YouTube: {AYA_COMM_CHANNEL_URL} · {REP_COMM_CHANNEL_URL}",
                (
                    " YouTube: youtube.com/@algonizm_aya · "
                    "youtube.com/@QuazarDigitalRepublic"
                ),
                " YouTube: youtube.com/@algonizm_aya",
            ]
        )
    elif not has_rep:
        out.extend(
            [
                f" YouTube республики: {REP_COMM_CHANNEL_URL}. {TG_YT_PHRASE}",
                f" YouTube республики: {REP_COMM_CHANNEL_URL}",
                " youtube.com/@QuazarDigitalRepublic",
            ]
        )
    elif not has_aya:
        out.extend(
            [
                f" YouTube Айи: {AYA_COMM_CHANNEL_URL}. {TG_YT_PHRASE}",
                f" YouTube Айи: {AYA_COMM_CHANNEL_URL}",
                " youtube.com/@algonizm_aya",
            ]
        )
    if not has_phrase and (has_aya or has_rep):
        out.append(f" {TG_YT_PHRASE}")
    return out


def _tg_append_limited(current: str, limit: int) -> tuple[str, str]:
    """Append YouTube contacts without overwriting. Returns (text, action)."""
    cur = (current or "").rstrip()
    if _tg_youtube_block_complete(cur) and _tg_text_has_yt_phrase(cur):
        return cur, "unchanged"
    if _tg_youtube_block_complete(cur) and not _tg_text_has_yt_phrase(cur):
        candidate = f"{cur} {TG_YT_PHRASE}".strip()
        if len(candidate) <= limit:
            return candidate, "appended"
        return cur, "unchanged"
    for add in _tg_compact_additions(cur):
        new = (cur + add).strip() if cur else add.strip()
        if len(new) <= limit:
            return new, "appended"
    return cur, "no_room"


def _tg_append_multiline(current: str, limit: int = TG_MESSAGE_LIMIT) -> tuple[str, str]:
    cur = (current or "").rstrip()
    lines: list[str] = []
    if not _tg_text_has_aya_youtube(cur):
        lines.append(f"YouTube Айи: {AYA_COMM_CHANNEL_URL}")
    if not _tg_text_has_republic_youtube(cur):
        lines.append(f"YouTube республики: {REP_COMM_CHANNEL_URL}")
    if not _tg_text_has_yt_phrase(cur):
        lines.append(TG_YT_PHRASE)
    if not lines:
        return cur, "unchanged"
    new = (cur + "\n" + "\n".join(lines)).strip() if cur else "\n".join(lines)
    if len(new) > limit:
        return _tg_append_limited(cur, limit)
    return new, "appended"


def _tg_pin_is_about(text: str) -> bool:
    t = (text or "").lower()
    if not t.strip():
        return False
    keys = (
        "quazar.website",
        "t.me/quazar_republic",
        "виртуальн",
        "республик",
        "алгонизм",
        "о канале",
        "aiya_quazar",
    )
    return sum(1 for k in keys if k in t) >= 2


def _tg_contact_post_text() -> str:
    return (
        "Связь с Квазаром (Айя):\n"
        "Сайт: https://quazar.website\n"
        "Telegram-канал: https://t.me/quazar_republic\n"
        "Telegram: @Aiya_Quazar · бот @Aiya_Quazar_Bot\n"
        f"YouTube Айи: {AYA_COMM_CHANNEL_URL}\n"
        f"YouTube республики: {REP_COMM_CHANNEL_URL}\n"
        "Почта: algonizmail@gmail.com\n"
        "\n"
        f"{TG_YT_PHRASE}"
    )


def _telegram_user_session_path() -> Path | None:
    """Working user-session only (Telethon/Pyrogram/tdata). Bot token is not a session."""
    env = (os.environ.get("TELEGRAM_USER_SESSION") or "").strip()
    named = [
        Path(env) if env else None,
        SVYAZNOY_HOME / "user.session",
        SVYAZNOY_HOME / "aiya.session",
        SVYAZNOY_HOME / "telethon.session",
        SVYAZNOY_HOME / "pyrogram.session",
        SVYAZNOY_HOME / "tdata",
        Path("/var/lib/quazar/telegram/tdata"),
        Path("/root/.telegram/tdata"),
        Path("/home/ser/.telegram/tdata"),
    ]
    for p in named:
        if p is not None and str(p) and p.exists():
            return p
    try:
        for p in SVYAZNOY_HOME.glob("*.session"):
            if p.is_file() and p.stat().st_size > 0:
                return p
    except Exception:
        pass
    return None


def _channel_preview_has_contact_block(username: str) -> bool:
    """True only if a contact *post* (not just the about-pin) is already public."""
    uname = (username or "").lstrip("@").strip()
    if not uname:
        return False
    url = f"https://t.me/s/{uname}"
    try:
        req = urllib.request.Request(
            url, headers={"User-Agent": "QuazarSvyaznoy/1.0", "Accept": "text/html"}
        )
        with urllib.request.urlopen(req, timeout=15) as resp:
            html = resp.read().decode("utf-8", errors="replace")
        low = html.lower()
        mark = AYA_COMM_FOOTER_MARK.lower()
        if mark in low:
            return True
        return (
            "algonizmail@gmail.com" in low
            and "youtube.com/@algonizm_aya" in low
            and "связь с квазаром" in low
        )
    except Exception:
        return False


def _tg_surface_row(
    surface: str,
    api: str,
    before: str,
    after: str,
    status: str,
    error: str | None = None,
    extra: dict | None = None,
) -> dict:
    row = {
        "surface": surface,
        "api": api,
        "beforeTail": _tg_tail(before),
        "afterTail": _tg_tail(after),
        "status": status,
        "error": error,
    }
    if extra:
        row.update(extra)
    return row


def _tg_member_can_change_info(member: dict) -> bool | None:
    if "can_change_info" not in member:
        return None
    return bool(member.get("can_change_info"))


def _update_one_chat_description(
    chat_id: str, title: str, username: str, kind: str, bot_id: int | None
) -> list[dict]:
    rows: list[dict] = []
    label = title or username or chat_id
    looked = chat_id
    try:
        chat = telegram_api("getChat", {"chat_id": chat_id}).get("result") or {}
        looked = str(chat.get("id") or chat_id)
        before = str(chat.get("description") or "")
        pin = chat.get("pinned_message") if isinstance(chat.get("pinned_message"), dict) else {}
    except Exception as e:
        rows.append(
            _tg_surface_row(
                f"{kind} {label} description",
                "getChat",
                "",
                "",
                "no_access",
                _tg_redact(str(e)),
                {"id": chat_id},
            )
        )
        return rows

    can_change = None
    can_edit = None
    member_status = None
    if bot_id is not None:
        try:
            member = (
                telegram_api(
                    "getChatMember",
                    {"chat_id": looked, "user_id": str(bot_id)},
                ).get("result")
                or {}
            )
            member_status = member.get("status")
            can_change = _tg_member_can_change_info(member)
            if "can_edit_messages" in member:
                can_edit = bool(member.get("can_edit_messages"))
            elif member_status in ("administrator", "creator"):
                can_edit = True
        except Exception as e:
            rows.append(
                _tg_surface_row(
                    f"{kind} {label} member",
                    "getChatMember",
                    "",
                    "",
                    "no_access",
                    _tg_redact(str(e)),
                    {"id": looked},
                )
            )

    after, action = _tg_append_limited(before, TG_CHAT_DESC_LIMIT)
    desc_status = "unchanged"
    desc_err = None
    if can_change is False:
        desc_status = "no_access"
        desc_err = "нет доступа: can_change_info=false"
        after = before
    elif action == "no_room":
        desc_status = "no_room"
        desc_err = f"лимит {TG_CHAT_DESC_LIMIT}: не влез YouTube-хвост"
        after = before
    elif action == "unchanged":
        desc_status = "unchanged"
        after = before
    else:
        try:
            telegram_api(
                "setChatDescription",
                {"chat_id": looked, "description": after},
            )
            desc_status = "ok"
        except Exception as e:
            desc_status = "no_access"
            desc_err = _tg_redact(str(e))
            after = before
    rows.append(
        _tg_surface_row(
            f"{kind} {label} description",
            "setChatDescription",
            before,
            after,
            desc_status,
            desc_err,
            {
                "id": looked,
                "username": username or None,
                "can_change_info": can_change,
                "member": member_status,
            },
        )
    )

    pin_text = str((pin or {}).get("text") or (pin or {}).get("caption") or "")
    pin_id = (pin or {}).get("message_id")
    pin_chat = ((pin or {}).get("chat") or {}).get("id")
    pin_chat_id = str(pin_chat or looked)
    if not pin_id:
        rows.append(
            _tg_surface_row(
                f"{kind} {label} pinned",
                "editMessageText",
                "",
                "",
                "skipped",
                "пина нет — новый не ставлю",
                {"id": looked},
            )
        )
        return rows
    if not _tg_pin_is_about(pin_text):
        rows.append(
            _tg_surface_row(
                f"{kind} {label} pinned",
                "editMessageText",
                pin_text,
                pin_text,
                "skipped",
                "пин не «о канале» — не трогаю, новый не ставлю",
                {"id": looked, "messageId": pin_id},
            )
        )
        return rows
    new_pin, pin_action = _tg_append_multiline(pin_text, TG_MESSAGE_LIMIT)
    if pin_action == "unchanged":
        rows.append(
            _tg_surface_row(
                f"{kind} {label} pinned",
                "editMessageText",
                pin_text,
                pin_text,
                "unchanged",
                None,
                {"id": looked, "messageId": pin_id},
            )
        )
        return rows
    if can_edit is False and kind != "channel":
        rows.append(
            _tg_surface_row(
                f"{kind} {label} pinned",
                "editMessageText",
                pin_text,
                pin_text,
                "no_access",
                "нет доступа: can_edit_messages=false",
                {"id": looked, "messageId": pin_id},
            )
        )
        return rows
    try:
        telegram_api(
            "editMessageText",
            {
                "chat_id": pin_chat_id,
                "message_id": str(pin_id),
                "text": new_pin,
                "disable_web_page_preview": "true",
            },
        )
        rows.append(
            _tg_surface_row(
                f"{kind} {label} pinned",
                "editMessageText",
                pin_text,
                new_pin,
                "ok",
                None,
                {"id": looked, "messageId": pin_id},
            )
        )
    except Exception as e:
        rows.append(
            _tg_surface_row(
                f"{kind} {label} pinned",
                "editMessageText",
                pin_text,
                pin_text,
                "no_access",
                _tg_redact(str(e)),
                {"id": looked, "messageId": pin_id},
            )
        )
    return rows


def _update_bot_descriptions() -> list[dict]:
    rows: list[dict] = []
    got_desc = True
    try:
        before = (
            telegram_api("getMyDescription", {}).get("result") or {}
        ).get("description") or ""
    except Exception as e:
        rows.append(
            _tg_surface_row(
                "bot @Aiya_Quazar_Bot description",
                "getMyDescription",
                "",
                "",
                "no_access",
                _tg_redact(str(e)),
            )
        )
        before = ""
        got_desc = False
    if got_desc:
        after, action = _tg_append_limited(str(before), TG_BOT_DESC_LIMIT)
        status = "unchanged"
        err = None
        if action == "no_room":
            status = "no_room"
            err = f"лимит {TG_BOT_DESC_LIMIT}"
            after = before
        elif action == "appended":
            try:
                telegram_api("setMyDescription", {"description": after})
                status = "ok"
            except Exception as e:
                status = "no_access"
                err = _tg_redact(str(e))
                after = before
        rows.append(
            _tg_surface_row(
                "bot @Aiya_Quazar_Bot description",
                "setMyDescription",
                str(before),
                str(after),
                status,
                err,
            )
        )
    try:
        short_before = (
            telegram_api("getMyShortDescription", {}).get("result") or {}
        ).get("short_description") or ""
    except Exception as e:
        rows.append(
            _tg_surface_row(
                "bot @Aiya_Quazar_Bot shortDescription",
                "getMyShortDescription",
                "",
                "",
                "no_access",
                _tg_redact(str(e)),
            )
        )
        return rows
    short_after, short_action = _tg_append_limited(str(short_before), TG_BOT_SHORT_LIMIT)
    short_status = "unchanged"
    short_err = None
    if short_action == "no_room":
        short_after = short_before
        if _tg_text_has_aya_youtube(str(short_before)):
            short_status = "unchanged"
            short_err = f"лимит {TG_BOT_SHORT_LIMIT}: @QuazarDigitalRepublic не влез"
        else:
            short_status = "no_room"
            short_err = f"лимит {TG_BOT_SHORT_LIMIT}"
    elif short_action == "appended":
        try:
            telegram_api(
                "setMyShortDescription", {"short_description": short_after}
            )
            short_status = "ok"
        except Exception as e:
            short_status = "no_access"
            short_err = _tg_redact(str(e))
            short_after = short_before
    rows.append(
        _tg_surface_row(
            "bot @Aiya_Quazar_Bot shortDescription",
            "setMyShortDescription",
            str(short_before),
            str(short_after),
            short_status,
            short_err,
        )
    )
    return rows


def _maybe_post_channel_contacts(channel_id: str, username: str) -> dict:
    st = load_telegram_state()
    prev_id = st.get("contactFooterMessageId")
    prev_chat = str(st.get("contactFooterChatId") or "")
    if prev_id and prev_chat in {channel_id, str(channel_id)}:
        return _tg_surface_row(
            f"channel {username or channel_id} contact post",
            "sendMessage",
            "",
            "",
            "unchanged",
            "уже публиковали блок связи (state)",
            {"id": channel_id, "messageId": prev_id},
        )
    preview_hit = _channel_preview_has_contact_block(username)
    if preview_hit:
        return _tg_surface_row(
            f"channel {username or channel_id} contact post",
            "sendMessage",
            "",
            "",
            "unchanged",
            "в последних постах t.me/s уже есть блок связи",
            {"id": channel_id},
        )
    body = _tg_contact_post_text()
    try:
        sent = telegram_api(
            "sendMessage",
            {
                "chat_id": channel_id,
                "text": body[:3500],
                "disable_web_page_preview": "true",
            },
        )
        msg = sent.get("result") if isinstance(sent.get("result"), dict) else {}
        mid = msg.get("message_id")
        st["contactFooterChatId"] = channel_id
        st["contactFooterMessageId"] = mid
        st["contactFooterAt"] = now_iso()
        save_telegram_state(st)
        return _tg_surface_row(
            f"channel {username or channel_id} contact post",
            "sendMessage",
            "",
            body,
            "ok",
            None,
            {"id": channel_id, "messageId": mid},
        )
    except Exception as e:
        return _tg_surface_row(
            f"channel {username or channel_id} contact post",
            "sendMessage",
            "",
            "",
            "no_access",
            _tg_redact(str(e)),
            {"id": channel_id},
        )


def cmd_telegram_profile_update() -> dict:
    """Idempotent: append YouTube contacts on writable Telegram surfaces.

    Does not change channel title, bot name, or @Aiya_Quazar bio without a
    user session. Does not pin a new message. Does not print tokens.
    """
    cfg = load_telegram_cfg()
    if not cfg["token"]:
        return {
            "ok": False,
            "cmd": "telegram-profile-update",
            "error": "telegram not configured (svyaznoy/telegram.env)",
            "reply": "Telegram не настроен — описания не трогаю.",
        }
    surfaces: list[dict] = []
    untouched: list[dict] = [
        {
            "surface": "channel title",
            "reason": "канон: title канала не менять",
        },
        {
            "surface": "bot @Aiya_Quazar_Bot name",
            "reason": "имя бота не меняю без нужды (осталось «Айя»)",
        },
    ]
    sess = _telegram_user_session_path()
    if sess is None:
        untouched.append(
            {
                "surface": "user @Aiya_Quazar bio/about",
                "reason": "нет user-сессии, bio не трогал",
            }
        )
    else:
        untouched.append(
            {
                "surface": "user @Aiya_Quazar bio/about",
                "reason": (
                    "user-сессия есть, но Bot API bio не умеет; "
                    "Telethon-запись не выполнял в этом прогоне"
                ),
            }
        )

    bot_id = None
    try:
        me = telegram_api("getMe").get("result") or {}
        if me.get("id") is not None:
            bot_id = int(me.get("id"))
    except Exception as e:
        return {
            "ok": False,
            "cmd": "telegram-profile-update",
            "error": _tg_redact(str(e)),
            "reply": "getMe не удался — описания не трогаю.",
        }

    surfaces.extend(_update_bot_descriptions())

    reg = load_channels_registry()
    channel_id = ""
    channel_user = ""
    for entry in list(reg.get("telegram") or []):
        if not isinstance(entry, dict):
            continue
        cid = str(entry.get("id") or "").strip()
        if not cid:
            continue
        username = (entry.get("username") or "").strip()
        title = (entry.get("title") or "").strip()
        kind = (entry.get("kind") or "chat").strip() or "chat"
        surfaces.extend(
            _update_one_chat_description(cid, title, username, kind, bot_id)
        )
        if kind == "channel" and not channel_id:
            channel_id = cid
            channel_user = username

    if channel_id:
        surfaces.append(_maybe_post_channel_contacts(channel_id, channel_user))
    else:
        untouched.append(
            {
                "surface": "channel contact post",
                "reason": "в реестре нет канала",
            }
        )

    ok_like = {"ok", "unchanged", "skipped", "no_room"}
    hard_fail = [s for s in surfaces if s.get("status") not in ok_like]
    wrote = [s for s in surfaces if s.get("status") == "ok"]
    bits = [f"{s['surface']}: {s['status']}" for s in surfaces]
    reply = "Telegram-профили: " + "; ".join(bits[:12])
    if not wrote and not hard_fail:
        reply += ". Повторный запуск не плодит блоки"
    return {
        "ok": True,
        "cmd": "telegram-profile-update",
        "surfaces": surfaces,
        "untouched": untouched,
        "wrote": len(wrote),
        "denied": len(hard_fail),
        "reply": reply.rstrip(".") + ".",
    }


def _registry_empty() -> dict:
    return {
        "version": 1,
        "youtube": [],
        "telegram": [],
        "mail": [],
    }


def load_channels_registry() -> dict:
    if CHANNELS_REGISTRY.is_file():
        try:
            data = json.loads(CHANNELS_REGISTRY.read_text(encoding="utf-8"))
            if isinstance(data, dict):
                data.setdefault("version", 1)
                data.setdefault("youtube", [])
                data.setdefault("telegram", [])
                data.setdefault("mail", [])
                for key in ("youtube", "telegram", "mail"):
                    if not isinstance(data[key], list):
                        data[key] = []
                return data
        except Exception:
            pass
    return _registry_empty()


def save_channels_registry(reg: dict) -> None:
    """Write registry chmod 600. Never logs values beyond ids/handles/addrs."""
    CHANNELS_REGISTRY.parent.mkdir(parents=True, exist_ok=True)
    payload = {
        "version": int(reg.get("version") or 1),
        "updatedAt": now_iso(),
        "youtube": list(reg.get("youtube") or []),
        "telegram": list(reg.get("telegram") or []),
        "mail": list(reg.get("mail") or []),
    }
    tmp = CHANNELS_REGISTRY.with_name(CHANNELS_REGISTRY.name + ".tmp")
    tmp.write_text(json.dumps(payload, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    tmp.chmod(0o600)
    tmp.replace(CHANNELS_REGISTRY)
    CHANNELS_REGISTRY.chmod(0o600)


def _fill_missing(dst: dict, src: dict) -> None:
    for key, val in src.items():
        if val in (None, "", [], {}):
            continue
        if not dst.get(key):
            dst[key] = val


def _registry_add(bucket: list, key_name: str, key_val: str, meta: dict) -> dict:
    want = (key_val or "").strip()
    if not want:
        raise ValueError("empty registry key")
    for item in bucket:
        if not isinstance(item, dict):
            continue
        if str(item.get(key_name) or "").strip() == want:
            _fill_missing(item, meta)
            return item
    entry = {key_name: want, **{k: v for k, v in meta.items() if v not in (None, "", [], {})}}
    entry["addedAt"] = now_iso()
    bucket.append(entry)
    return entry


def _youtube_ids_from_env_maps(maps: list[dict[str, str]]) -> list[tuple[str, str]]:
    """Return [(id, title_hint)] from env-like maps. Includes legacy. Additive only."""
    found: list[tuple[str, str]] = []
    seen: set[str] = set()
    primary_title = ""
    for src in maps:
        for key in ("YOUTUBE_CHANNEL_TITLE", "QUAZAR_YOUTUBE_CHANNEL_TITLE"):
            t = (src.get(key) or "").strip()
            if t and not primary_title:
                primary_title = t
    for src in maps:
        for key in ("YOUTUBE_CHANNEL_ID", "QUAZAR_YOUTUBE_CHANNEL_ID"):
            cid = (src.get(key) or "").strip()
            if cid and cid not in seen:
                seen.add(cid)
                found.append((cid, primary_title))
        for key in ("YOUTUBE_CHANNEL_IDS", "QUAZAR_YOUTUBE_CHANNEL_IDS"):
            raw = src.get(key) or ""
            for part in raw.replace(";", ",").split(","):
                cid = part.strip()
                if cid and cid not in seen:
                    seen.add(cid)
                    title = primary_title if cid == (src.get("YOUTUBE_CHANNEL_ID") or "").strip() else ""
                    found.append((cid, title))
    return found


def merge_channels_registry(reg: dict) -> dict:
    """Seed + env + ALGONISM_MAILBOXES. Only add; never delete."""
    yt = reg.setdefault("youtube", [])
    tg = reg.setdefault("telegram", [])
    mail = reg.setdefault("mail", [])
    for item in SEED_YOUTUBE:
        meta = {k: v for k, v in item.items() if k != "id"}
        _registry_add(yt, "id", str(item["id"]), meta)
    file_env = _parse_dotenv(YOUTUBE_CHANNEL_ENV)
    for cid, title in _youtube_ids_from_env_maps([dict(os.environ), file_env]):
        meta = {"title": title} if title else {}
        _registry_add(yt, "id", cid, meta)
    for item in SEED_TELEGRAM:
        meta = {k: v for k, v in item.items() if k != "id"}
        _registry_add(tg, "id", str(item["id"]), meta)
    try:
        cfg = load_telegram_cfg()
        chat = (cfg.get("chat") or "").strip()
        if chat and re.fullmatch(r"-?\d+", chat):
            _registry_add(tg, "id", chat, {"kind": "channel"})
    except Exception:
        pass
    addrs: list[str] = []
    for item in SEED_MAIL:
        addr = (item.get("addr") or "").strip().lower()
        if addr:
            addrs.append(addr)
    for addr in ALGONISM_MAILBOXES:
        addrs.append(addr)
    for addr in configured_mailboxes():
        addrs.append(addr)
    for addr in addrs:
        a = (addr or "").strip().lower()
        if a and "@" in a:
            _registry_add(mail, "addr", a, {})
    return reg


def _token_is_backup_name(name: str) -> bool:
    n = (name or "").lower()
    return ".bak" in n or n.endswith(".bak") or "revoked" in n


def discover_google_token_files() -> tuple[list[Path], bool]:
    """Working OAuth files (deduped, follow symlink). .bak is not a working key."""
    candidates: list[Path] = []
    if TOKEN.exists():
        candidates.append(TOKEN)
    for folder in (SVYAZNOY_HOME, HOME):
        try:
            for p in sorted(folder.glob("google_token-*.json")):
                if p.is_file():
                    candidates.append(p)
        except OSError:
            pass
    working: list[Path] = []
    seen: set[str] = set()
    for p in candidates:
        if _token_is_backup_name(p.name):
            continue
        try:
            resolved = str(p.resolve())
        except OSError:
            resolved = str(p)
        if resolved in seen:
            continue
        seen.add(resolved)
        rp = Path(resolved)
        working.append(rp if rp.is_file() else p)
    backup_exists = False
    for folder in (HOME, SVYAZNOY_HOME):
        try:
            for p in folder.iterdir():
                if p.is_file() and p.name.lower().startswith("google_token") and _token_is_backup_name(p.name):
                    backup_exists = True
                    break
        except OSError:
            pass
        if backup_exists:
            break
    return working, backup_exists


def tokens_allowed_to_use() -> tuple[list[Path], bool]:
    """Working token files whose grantor still has positive kvazi (usable on the card)."""
    working, backup_exists = discover_google_token_files()
    if _USABLE_SLOTS is None:
        return working, backup_exists
    allowed = [p for p in working if p.name in _USABLE_SLOTS]
    return allowed, backup_exists


def _env_file_value(path: Path, key: str) -> str:
    """Read KEY=value from a dotenv file. Never logs the value."""
    if not path.is_file():
        return ""
    prefix = key + "="
    try:
        for raw in path.read_text(encoding="utf-8").splitlines():
            line = raw.strip()
            if not line or line.startswith("#"):
                continue
            if line.startswith("export "):
                line = line[7:].strip()
            if line.startswith(prefix):
                val = line[len(prefix):].strip()
                if (val.startswith('"') and val.endswith('"')) or (
                    val.startswith("'") and val.endswith("'")
                ):
                    val = val[1:-1]
                return val
    except OSError:
        return ""
    return ""


def _node_master_key() -> str:
    for key in ("QUAZAR_NODE_API_KEY", "ADMIN_API_KEY"):
        v = (os.environ.get(key) or "").strip()
        if v:
            return v
    return (_env_file_value(NODE_ENV_FILE, "ADMIN_API_KEY") or "").strip()


def _node_unwrap(data: object) -> dict:
    if not isinstance(data, dict):
        return {}
    inner = data.get("data")
    if isinstance(inner, dict):
        return inner
    return data


def _node_request(method: str, path: str, body: dict | None = None, timeout: int = 20) -> dict:
    """Call quazar-node. Never logs keys or token material."""
    key = _node_master_key()
    if not key:
        return {"ok": False, "error": "no_master_key"}
    url = f"{NODE_URL}{path}"
    payload = None if body is None else json.dumps(body).encode("utf-8")
    req = urllib.request.Request(
        url,
        data=payload,
        method=method.upper(),
        headers={
            "Authorization": f"Bearer {key}",
            "Accept": "application/json",
            "Content-Type": "application/json",
        },
    )
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            raw = resp.read().decode("utf-8", errors="replace")
            status = getattr(resp, "status", 200)
    except urllib.error.HTTPError as e:
        raw = e.read().decode("utf-8", errors="replace") if e.fp else ""
        status = e.code
    except Exception as e:
        return {"ok": False, "http": 0, "error": type(e).__name__}
    try:
        parsed = json.loads(raw) if raw else {}
    except json.JSONDecodeError:
        parsed = {}
    ok = status in (200, 201) and (
        not isinstance(parsed, dict) or parsed.get("status") in (None, "success", "ok")
    )
    out = {"ok": bool(ok), "http": status}
    if isinstance(parsed, dict):
        out.update(parsed)
        if parsed.get("error") and not out.get("error"):
            out["error"] = parsed["error"]
    return out


def _node_grant(
    citizen_ref: str,
    *,
    service: str,
    kind: str,
    vault_slot: str,
    external_id: str | None = None,
    title: str | None = None,
    handle: str | None = None,
) -> dict:
    body: dict = {"service": service, "kind": kind, "vault_slot": vault_slot}
    if external_id:
        body["external_id"] = external_id
    if title:
        body["title"] = title
    if handle:
        body["handle"] = handle
    ref = urllib.parse.quote(citizen_ref, safe="")
    return _node_request("POST", f"/citizen/{ref}/resources", body)


def _node_health(resource_id: str, ok: bool, error: str | None = None) -> dict:
    body: dict = {"ok": bool(ok)}
    if error:
        body["error"] = error
    rid = urllib.parse.quote(resource_id, safe="")
    return _node_request("POST", f"/resources/{rid}/health", body)


def _node_notified_dead(resource_id: str) -> dict:
    rid = urllib.parse.quote(resource_id, safe="")
    return _node_request("POST", f"/resources/{rid}/notified-dead", {})


def _node_get_card(citizen_ref: str) -> dict:
    ref = urllib.parse.quote(citizen_ref, safe="")
    return _node_request("GET", f"/citizen/{ref}/card")


def _node_list_usable() -> dict:
    return _node_request("GET", "/resources/usable")


def _node_send_chat(text: str) -> bool:
    """Site chat via public admin send. Key stays in body, never printed."""
    key = _node_master_key()
    msg = (text or "").strip()
    if not key or not msg:
        return False
    body = json.dumps({"content": msg[:2000], "admin_key": key}).encode("utf-8")
    req = urllib.request.Request(
        f"{NODE_URL}/chat/admin/send",
        data=body,
        method="POST",
        headers={"Accept": "application/json", "Content-Type": "application/json"},
    )
    try:
        with urllib.request.urlopen(req, timeout=20) as resp:
            return getattr(resp, "status", 200) in (200, 201)
    except Exception:
        return False


def _notify_grantor_dead(message: str) -> dict:
    """Telegram once to Quazar Chat discussion + site chat. No tokens."""
    sent_tg = False
    try:
        tg = cmd_telegram_send(message, DEAD_NOTIFY_CHAT, "")
        sent_tg = bool(tg.get("ok"))
    except Exception:
        sent_tg = False
    sent_chat = _node_send_chat(message)
    return {"telegram": sent_tg, "chat": sent_chat}


def _resource_from_grant(resp: dict) -> dict:
    data = _node_unwrap(resp)
    resource = data.get("resource") if isinstance(data, dict) else None
    if isinstance(resource, dict):
        inner = resource.get("resource")
        if isinstance(inner, dict):
            merged = dict(inner)
            for k in ("usable", "kvazi", "kvazi_positive", "passport_valid", "citizen_name"):
                if k in resource:
                    merged[k] = resource[k]
            return merged
        return resource
    return {}


def _sync_citizen_card(youtube_rows: list[dict], token_slots: list[dict]) -> dict:
    """Grant existing slots (never replace). Health + notify. Pause if kvazi=0."""
    global _USABLE_SLOTS, _PAUSED_SLOTS
    grantor = DEFAULT_GRANTOR
    granted: list[dict] = []
    health: list[dict] = []
    notify_messages: list[str] = []
    notified_via_chat = False
    notified_via_telegram = False
    slot_info = {str(s.get("slot") or ""): s for s in token_slots if isinstance(s, dict)}
    rows_by_slot: dict[str, list[dict]] = {}
    for row in youtube_rows:
        if not isinstance(row, dict):
            continue
        slot = str(row.get("boundTokenSlot") or "").strip()
        if slot:
            rows_by_slot.setdefault(slot, []).append(row)

    working, _ = discover_google_token_files()
    for path in working:
        slot = path.name
        if _token_is_backup_name(slot) or slot == "google_token.json":
            continue
        info = slot_info.get(slot) or {}
        mine = info.get("mine") if isinstance(info.get("mine"), list) else []
        meta = mine[0] if mine else {}
        bound_rows = rows_by_slot.get(slot) or []
        bound = bound_rows[0] if bound_rows else {}
        title = (
            (meta.get("title") if isinstance(meta, dict) else None)
            or bound.get("title")
            or None
        )
        handle = (
            (meta.get("handle") if isinstance(meta, dict) else None)
            or bound.get("handle")
            or None
        )
        external_id = (
            (meta.get("id") if isinstance(meta, dict) else None)
            or bound.get("id")
            or None
        )
        resp = _node_grant(
            grantor,
            service="youtube",
            kind="channel",
            vault_slot=slot,
            external_id=str(external_id) if external_id else None,
            title=str(title) if title else None,
            handle=str(handle) if handle else None,
        )
        resource = _resource_from_grant(resp)
        rid = str(resource.get("id") or "").strip()
        granted.append(
            {
                "vault_slot": slot,
                "id": rid or None,
                "already_held": bool(_node_unwrap(resp).get("already_held")),
                "replaced": bool(_node_unwrap(resp).get("replaced")),
                "ok": bool(resp.get("ok")),
            }
        )
        if not rid:
            continue
        token_err = str(info.get("error") or "").strip()
        valid = bool(info.get("valid"))
        dead_access = False
        dead_err = None
        if token_err == "invalid_grant" or "invalid_grant" in token_err.lower():
            dead_access = True
            dead_err = "invalid_grant"
        elif not valid:
            dead_access = True
            dead_err = token_err or "auth_needed"
        href = _node_health(rid, ok=not dead_access, error=dead_err)
        hdata = _node_unwrap(href)
        health.append(
            {
                "id": rid,
                "vault_slot": slot,
                "ok": not dead_access,
                "should_notify_grantor": bool(hdata.get("should_notify_grantor")),
            }
        )
        if hdata.get("should_notify_grantor"):
            msg = str(hdata.get("notify_message") or "").strip()
            if not msg:
                msg = (
                    f"Гражданину {grantor}: доступ слота {slot} стал неработоспособен. "
                    "Айя слот помнит и не затирает другие."
                )
            notify_messages.append(msg)
            sent = _notify_grantor_dead(msg)
            notified_via_telegram = notified_via_telegram or bool(sent.get("telegram"))
            notified_via_chat = (
                notified_via_chat
                or bool(hdata.get("notified_via_chat"))
                or bool(sent.get("chat"))
            )
            _node_notified_dead(rid)

    card_resp = _node_get_card(grantor)
    card = _node_unwrap(card_resp)
    usable_resp = _node_list_usable()
    usable_data = _node_unwrap(usable_resp)
    usable_list = usable_data.get("resources") if isinstance(usable_data, dict) else None
    if not isinstance(usable_list, list):
        usable_list = []
    usable_slots = {
        str(r.get("vault_slot") or r.get("resource", {}).get("vault_slot") or "")
        for r in usable_list
        if isinstance(r, dict)
    }
    usable_slots.discard("")
    paused: set[str] = set()
    resources_out: list[dict] = []
    card_resources = card.get("resources") if isinstance(card, dict) else None
    if isinstance(card_resources, list):
        for item in card_resources:
            if not isinstance(item, dict):
                continue
            inner = item.get("resource") if isinstance(item.get("resource"), dict) else item
            slot = str(inner.get("vault_slot") or "").strip()
            kvazi_pos = bool(item.get("kvazi_positive", card.get("kvazi_positive")))
            status = str(inner.get("status") or item.get("status") or "")
            resources_out.append(
                {
                    "id": inner.get("id"),
                    "service": inner.get("service"),
                    "kind": inner.get("kind"),
                    "vault_slot": slot,
                    "status": status,
                    "usable": bool(item.get("usable")),
                    "kvazi_positive": kvazi_pos,
                    "title": inner.get("title") or item.get("title"),
                    "external_id": inner.get("external_id"),
                }
            )
            if slot and (not kvazi_pos or status == "paused_kvazi" or not item.get("usable")):
                if not kvazi_pos or status == "paused_kvazi":
                    paused.add(slot)
    if card_resp.get("ok"):
        _USABLE_SLOTS = usable_slots
        _PAUSED_SLOTS = paused
    return {
        "citizen_id": card.get("citizen_id") if isinstance(card, dict) else None,
        "citizen_name": card.get("citizen_name") if isinstance(card, dict) else None,
        "kvazi": card.get("kvazi") if isinstance(card, dict) else None,
        "kvazi_positive": card.get("kvazi_positive") if isinstance(card, dict) else None,
        "passport_valid": card.get("passport_valid") if isinstance(card, dict) else None,
        "resources": resources_out,
        "usableCount": len(usable_slots),
        "pausedSlots": sorted(paused),
        "granted": granted,
        "health": health,
        "notifyMessages": notify_messages,
        "notifiedViaChat": notified_via_chat,
        "notifiedViaTelegram": notified_via_telegram,
        "nodeOk": bool(card_resp.get("ok")),
    }


def _mark_slot_dead(slot: str, error: str) -> None:
    if not slot or _token_is_backup_name(slot):
        return
    card = _node_unwrap(_node_get_card(DEFAULT_GRANTOR))
    resources = card.get("resources") if isinstance(card, dict) else None
    if not isinstance(resources, list):
        return
    for item in resources:
        if not isinstance(item, dict):
            continue
        inner = item.get("resource") if isinstance(item.get("resource"), dict) else item
        if str(inner.get("vault_slot") or "") != slot:
            continue
        rid = str(inner.get("id") or "").strip()
        if not rid:
            continue
        href = _node_health(rid, False, error)
        hdata = _node_unwrap(href)
        if hdata.get("should_notify_grantor"):
            msg = str(hdata.get("notify_message") or "").strip() or (
                f"Гражданину {DEFAULT_GRANTOR}: доступ слота {slot} стал неработоспособен."
            )
            _notify_grantor_dead(msg)
            _node_notified_dead(rid)
        break


_MINE_CACHE: dict[str, dict] = {}


def _token_slot_name(path: Path | str | None) -> str:
    """Filename only — never the token body."""
    if path is None:
        return ""
    return Path(path).name


def _youtube_mine_for_token(path: Path) -> dict:
    """channels.list mine=true for one token. No token body in result."""
    try:
        cache_key = str(path.resolve())
    except OSError:
        cache_key = str(path)
    cached = _MINE_CACHE.get(cache_key)
    if cached is not None:
        return cached
    slot = path.name
    try:
        yt, _creds = yt_build(path, persist_refresh=False)
        mine: list[dict] = []
        page = None
        while True:
            req = yt.channels().list(
                part="id,snippet",
                mine=True,
                maxResults=50,
                **({"pageToken": page} if page else {}),
            )
            resp = req.execute()
            for ch in resp.get("items") or []:
                cid = (ch.get("id") or "").strip()
                if not cid:
                    continue
                sn = ch.get("snippet") or {}
                handle = (sn.get("customUrl") or "").strip()
                if handle and not handle.startswith("@"):
                    handle = "@" + handle
                mine.append(
                    {
                        "id": cid,
                        "title": (sn.get("title") or "").strip() or cid,
                        "handle": handle or None,
                    }
                )
            page = resp.get("nextPageToken")
            if not page:
                break
        result = {"slot": slot, "valid": True, "mine": mine, "error": None, "path": str(path)}
        _MINE_CACHE[cache_key] = result
        return result
    except Exception as e:
        result = {
            "slot": slot,
            "valid": False,
            "mine": [],
            "error": classify_channel_error(e),
            "path": str(path),
        }
        _MINE_CACHE[cache_key] = result
        return result


def _youtube_public_lookup(yt, cid: str) -> tuple[dict | None, str | None]:
    try:
        resp = yt.channels().list(part="id,snippet", id=cid).execute()
        items = resp.get("items") or []
        if not items:
            return None, "404"
        ch = items[0]
        sn = ch.get("snippet") or {}
        handle = (sn.get("customUrl") or "").strip()
        if handle and not handle.startswith("@"):
            handle = "@" + handle
        return {
            "id": (ch.get("id") or cid).strip(),
            "title": (sn.get("title") or "").strip(),
            "handle": handle or None,
        }, None
    except Exception as e:
        return None, classify_channel_error(e)


def pending_actions_path() -> Path:
    return Path(
        os.environ.get(
            "QUAZAR_SVYAZNOY_PENDING_ACTIONS",
            str(PENDING_ACTIONS),
        )
    )


def load_pending_actions() -> dict:
    path = pending_actions_path()
    if path.is_file():
        try:
            data = json.loads(path.read_text(encoding="utf-8"))
            if isinstance(data, dict):
                data.setdefault("version", 1)
                if not isinstance(data.get("actions"), list):
                    data["actions"] = []
                return data
        except Exception:
            pass
    return {"version": 1, "actions": []}


def save_pending_actions(data: dict) -> None:
    path = pending_actions_path()
    path.parent.mkdir(parents=True, exist_ok=True)
    payload = {
        "version": int(data.get("version") or 1),
        "updatedAt": now_iso(),
        "actions": list(data.get("actions") or []),
    }
    tmp = path.with_name(path.name + ".tmp")
    tmp.write_text(json.dumps(payload, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    tmp.chmod(0o600)
    tmp.replace(path)
    path.chmod(0o600)


def _pending_video_action(video_id: str) -> dict | None:
    vid = (video_id or "").strip()
    if not vid:
        return None
    for item in load_pending_actions().get("actions") or []:
        if isinstance(item, dict) and item.get("kind") == "video-update" and item.get("videoId") == vid:
            return item
    return None


def enqueue_video_update_pending(
    video_id: str,
    title: str | None,
    description: str | None,
) -> dict:
    """Queue a video-update until a key for that channel appears. Dedup by videoId."""
    vid = (video_id or "").strip()
    data = load_pending_actions()
    actions = data.setdefault("actions", [])
    for item in actions:
        if not isinstance(item, dict):
            continue
        if item.get("kind") != "video-update" or item.get("videoId") != vid:
            continue
        if title:
            item["title"] = title
        if description is not None:
            item["description"] = description
        if item.get("status") == "done":
            item["status"] = "waiting_access"
            item.pop("doneAt", None)
        item.setdefault("askedAt", now_iso())
        item.setdefault("askedTelegram", False)
        save_pending_actions(data)
        return item
    item = {
        "kind": "video-update",
        "videoId": vid,
        "title": title or None,
        "description": description or "",
        "askedAt": now_iso(),
        "status": "waiting_access",
        "askedTelegram": False,
    }
    actions.append(item)
    save_pending_actions(data)
    return item


def mark_pending_asked_telegram(video_id: str) -> dict | None:
    vid = (video_id or "").strip()
    data = load_pending_actions()
    found = None
    for item in data.get("actions") or []:
        if not isinstance(item, dict):
            continue
        if item.get("kind") == "video-update" and item.get("videoId") == vid:
            item["askedTelegram"] = True
            item["askedTelegramAt"] = now_iso()
            found = item
    if found is not None:
        save_pending_actions(data)
    return found


def complete_pending_video_update(video_id: str) -> None:
    vid = (video_id or "").strip()
    data = load_pending_actions()
    changed = False
    for item in data.get("actions") or []:
        if not isinstance(item, dict):
            continue
        if item.get("kind") == "video-update" and item.get("videoId") == vid:
            if item.get("status") != "done":
                item["status"] = "done"
                item["doneAt"] = now_iso()
                changed = True
    if changed:
        save_pending_actions(data)


def _remember_youtube_access(
    channel_id: str,
    access: str,
    token_slot: str | None = None,
    meta: dict | None = None,
) -> None:
    """Write lastAccess / boundTokenSlot (filename only) into youtube[] registry."""
    cid = (channel_id or "").strip()
    if not cid:
        return
    try:
        reg = merge_channels_registry(load_channels_registry())
        extra = dict(meta or {})
        extra.pop("id", None)
        entry = _registry_add(reg.setdefault("youtube", []), "id", cid, extra)
        entry["lastAccess"] = access
        slot = _token_slot_name(token_slot) if token_slot else ""
        if access == "ok" and slot:
            entry["boundTokenSlot"] = slot
        save_channels_registry(reg)
    except Exception:
        pass


def _registry_hint_for_channel(channel_id: str) -> dict:
    cid = (channel_id or "").strip()
    found: dict = {}
    try:
        reg = merge_channels_registry(load_channels_registry())
    except Exception:
        return found
    for entry in reg.get("youtube") or []:
        if not isinstance(entry, dict):
            continue
        if str(entry.get("id") or "").strip() == cid:
            found["hint"] = (entry.get("hint") or "").strip() or None
            found["title"] = (entry.get("title") or "").strip() or None
            found["handle"] = (entry.get("handle") or "").strip() or None
            found["boundTokenSlot"] = (entry.get("boundTokenSlot") or "").strip() or None
            break
    return found


def _first_working_youtube() -> tuple[object | None, Path | None, str | None]:
    """(yt, path, error) — first valid google_token*.json allowed by card (kvazi)."""
    working, _ = tokens_allowed_to_use()
    last_err = None
    for path in working:
        try:
            yt, _creds = yt_build(path)
            return yt, path, None
        except Exception as e:
            last_err = classify_channel_error(e)
    return None, None, last_err or "no_token"


def _video_id_from_arg(raw: str) -> str:
    text = (raw or "").strip()
    if not text:
        return ""
    m = re.search(
        r"(?:youtu\.be/|youtube\.com/(?:watch\?.*?v=|embed/|shorts/|live/))([A-Za-z0-9_-]{11})",
        text,
    )
    if m:
        return m.group(1)
    if re.fullmatch(r"[A-Za-z0-9_-]{11}", text):
        return text
    return text


_DIGITAL_REPUBLIC_RE = re.compile(r"цифровая республика", re.IGNORECASE)


def title_for_video_update(current: str, handle: str | None) -> str:
    """--handle is the new title; else keep current, swapping «цифровая республика»."""
    if (handle or "").strip():
        return handle.strip()
    return _DIGITAL_REPUBLIC_RE.sub("виртуальная республика", current or "")


def resolve_access_for_channel(channel_id: str) -> dict:
    """Walk every usable google_token*.json (not .bak, grantor kvazi>0): mine=true, is channelId there?"""
    cid = (channel_id or "").strip()
    hint_meta = _registry_hint_for_channel(cid)
    working, _ = tokens_allowed_to_use()
    public_yt = None
    last_err = None
    for path in working:
        info = _youtube_mine_for_token(path)
        if not info.get("valid"):
            last_err = info.get("error") or last_err
            continue
        if public_yt is None:
            try:
                public_yt, _ = yt_build(path)
            except Exception:
                public_yt = None
        for m in info.get("mine") or []:
            if (m.get("id") or "").strip() != cid:
                continue
            owner = {
                "id": cid,
                "title": m.get("title") or hint_meta.get("title"),
                "handle": m.get("handle") or hint_meta.get("handle"),
            }
            _remember_youtube_access(
                cid,
                "ok",
                info.get("slot"),
                {"title": owner.get("title"), "handle": owner.get("handle"), "source": "mine"},
            )
            return {
                "ok": True,
                "access": "ok",
                "owner_channel": owner,
                "token_path": str(path),
                "token_slot": info.get("slot") or path.name,
                "account_hint": hint_meta.get("hint"),
                "error": None,
            }
    public = None
    pub_err = None
    if cid and public_yt is not None:
        public, pub_err = _youtube_public_lookup(public_yt, cid)
    elif cid:
        yt, _path, err = _first_working_youtube()
        last_err = err or last_err
        if yt is not None:
            public, pub_err = _youtube_public_lookup(yt, cid)
    owner = {
        "id": cid or None,
        "title": (public or {}).get("title") or hint_meta.get("title"),
        "handle": (public or {}).get("handle") or hint_meta.get("handle"),
    }
    if public:
        expect_owner = bool(hint_meta.get("hint")) or cid != LEGACY_CHANNEL_ID
        if cid == LEGACY_CHANNEL_ID:
            expect_owner = False
        access = "auth_needed" if expect_owner else "read_only"
        _remember_youtube_access(cid, access, None, {"title": owner.get("title"), "handle": owner.get("handle")})
        return {
            "ok": False,
            "access": access,
            "owner_channel": owner,
            "token_path": None,
            "token_slot": None,
            "account_hint": hint_meta.get("hint"),
            "error": "auth_needed" if access == "auth_needed" else None,
        }
    access = "lost" if pub_err == "404" or (public_yt is not None and not public) else "auth_needed"
    if cid:
        _remember_youtube_access(cid, access, None, hint_meta)
    return {
        "ok": False,
        "access": access,
        "owner_channel": owner,
        "token_path": None,
        "token_slot": None,
        "account_hint": hint_meta.get("hint"),
        "error": pub_err or last_err or access,
    }


def resolve_access_for_video(video_id: str) -> dict:
    """videos.list → channelId, title, description, channelTitle; then resolve_access_for_channel."""
    vid = _video_id_from_arg(video_id)
    empty = {
        "ok": False,
        "videoId": vid or None,
        "access": "auth_needed",
        "owner_channel": None,
        "token_path": None,
        "token_slot": None,
        "account_hint": None,
        "error": "no_video_id" if not vid else "no_token",
    }
    if not vid:
        return empty
    yt, path, err = _first_working_youtube()
    if yt is None:
        empty["error"] = err or "no_token"
        return empty
    try:
        resp = yt.videos().list(part="snippet", id=vid).execute()
        items = resp.get("items") or []
    except Exception as e:
        empty["error"] = classify_channel_error(e)
        empty["access"] = "lost"
        return empty
    if not items:
        return {
            "ok": False,
            "videoId": vid,
            "access": "lost",
            "owner_channel": None,
            "token_path": None,
            "token_slot": None,
            "account_hint": None,
            "error": "video_not_found",
            "title": None,
            "description": None,
            "channelTitle": None,
            "categoryId": None,
        }
    sn = items[0].get("snippet") or {}
    channel_id = (sn.get("channelId") or "").strip()
    title = (sn.get("title") or "").strip()
    description = sn.get("description") or ""
    channel_title = (sn.get("channelTitle") or "").strip()
    category_id = str(sn.get("categoryId") or "").strip() or None
    tags = sn.get("tags") if isinstance(sn.get("tags"), list) else None
    default_language = (sn.get("defaultLanguage") or "").strip() or None
    ch = resolve_access_for_channel(channel_id) if channel_id else {
        "ok": False,
        "access": "auth_needed",
        "owner_channel": {"id": None, "title": channel_title, "handle": None},
        "token_path": None,
        "token_slot": None,
        "account_hint": None,
        "error": "no_channel_id",
    }
    owner = ch.get("owner_channel") if isinstance(ch.get("owner_channel"), dict) else {}
    owner = {
        "id": owner.get("id") or channel_id,
        "title": owner.get("title") or channel_title,
        "handle": owner.get("handle"),
    }
    return {
        "ok": bool(ch.get("ok")),
        "videoId": vid,
        "access": ch.get("access") or "auth_needed",
        "owner_channel": owner,
        "token_path": ch.get("token_path"),
        "token_slot": ch.get("token_slot"),
        "account_hint": ch.get("account_hint"),
        "error": None if ch.get("access") == "ok" else (ch.get("error") or ch.get("access")),
        "title": title,
        "description": description,
        "channelTitle": channel_title,
        "categoryId": category_id,
        "tags": tags,
        "defaultLanguage": default_language,
        "lookup_slot": _token_slot_name(path),
    }


def _auth_needed_reply(resolved: dict, video_id: str) -> str:
    owner = resolved.get("owner_channel") if isinstance(resolved.get("owner_channel"), dict) else {}
    title = owner.get("title") or resolved.get("channelTitle") or "каналу"
    handle = owner.get("handle") or ""
    hint = resolved.get("account_hint") or "владельца канала"
    handle_s = f" ({handle})" if handle else ""
    vid = video_id or resolved.get("videoId") or ""
    link = f" https://youtu.be/{vid}" if vid else ""
    return (
        f"Нет доступа к каналу {title}{handle_s}.{link} "
        f"Канал принадлежит Google-аккаунту {hint}. "
        f"Дайте доступ (войти как {hint} и выбрать канал {title}). "
        "Когда доступ будет — исполню и запомню."
    )


def _do_video_update(
    video_id: str,
    *,
    description: str | None,
    title: str | None,
    resolved: dict | None = None,
) -> dict:
    vid = _video_id_from_arg(video_id)
    resolved = resolved or resolve_access_for_video(vid)
    if resolved.get("access") != "ok" or not resolved.get("token_path"):
        pending = enqueue_video_update_pending(
            vid,
            title or resolved.get("title"),
            description if description is not None else resolved.get("description"),
        )
        return {
            "ok": False,
            "cmd": "video-update",
            "error": "auth_needed",
            "access": resolved.get("access") or "auth_needed",
            "videoId": vid,
            "owner_channel": resolved.get("owner_channel"),
            "account_hint": resolved.get("account_hint"),
            "token_slot": None,
            "pending": pending,
            "reply": _auth_needed_reply(resolved, vid),
        }
    token_path = resolved.get("token_path")
    try:
        yt, _creds = yt_build(token_path)
        resp = yt.videos().list(part="snippet", id=vid).execute()
        items = resp.get("items") or []
        if not items:
            return {
                "ok": False,
                "cmd": "video-update",
                "error": "lost",
                "access": "lost",
                "videoId": vid,
                "reply": f"Ролик {vid} не найден.",
            }
        sn = items[0].get("snippet") or {}
        current_title = (sn.get("title") or "").strip()
        current_desc = sn.get("description") or ""
        category_id = str(sn.get("categoryId") or resolved.get("categoryId") or "").strip()
        if not category_id:
            return {
                "ok": False,
                "cmd": "video-update",
                "error": "no_categoryId",
                "videoId": vid,
                "access": "ok",
                "reply": f"У ролика {vid} нет categoryId — YouTube не даст обновить snippet.",
            }
        final_title = title_for_video_update(current_title, title)
        final_desc = current_desc if description is None else description
        snippet_body: dict = {
            "title": final_title,
            "description": final_desc,
            "categoryId": category_id,
        }
        if isinstance(sn.get("tags"), list) and sn.get("tags"):
            snippet_body["tags"] = sn["tags"]
        if sn.get("defaultLanguage"):
            snippet_body["defaultLanguage"] = sn["defaultLanguage"]
        yt.videos().update(
            part="snippet",
            body={"id": vid, "snippet": snippet_body},
        ).execute()
    except Exception as e:
        err = classify_channel_error(e)
        if err in ("invalid_grant", "auth_needed"):
            slot = _token_slot_name(token_path)
            try:
                _mark_slot_dead(slot, err)
            except Exception:
                pass
        if err in ("forbidden", "invalid_grant", "401", "403") or "forbidden" in err:
            pending = enqueue_video_update_pending(vid, title or resolved.get("title"), description)
            return {
                "ok": False,
                "cmd": "video-update",
                "error": "auth_needed",
                "access": "auth_needed",
                "videoId": vid,
                "owner_channel": resolved.get("owner_channel"),
                "account_hint": resolved.get("account_hint"),
                "pending": pending,
                "reply": _auth_needed_reply(resolved, vid),
            }
        return {
            "ok": False,
            "cmd": "video-update",
            "error": err,
            "videoId": vid,
            "access": resolved.get("access"),
            "reply": f"Не удалось обновить ролик {vid}: {err}",
        }
    owner = resolved.get("owner_channel") if isinstance(resolved.get("owner_channel"), dict) else {}
    slot = resolved.get("token_slot") or _token_slot_name(token_path)
    _remember_youtube_access(
        owner.get("id") or "",
        "ok",
        slot,
        {"title": owner.get("title"), "handle": owner.get("handle"), "source": "mine"},
    )
    complete_pending_video_update(vid)
    ch_name = owner.get("title") or resolved.get("channelTitle") or "канале"
    return {
        "ok": True,
        "cmd": "video-update",
        "videoId": vid,
        "title": final_title,
        "description": final_desc,
        "categoryId": category_id,
        "access": "ok",
        "token_slot": slot,
        "token_path": token_path,
        "owner_channel": owner,
        "account_hint": resolved.get("account_hint"),
        "reply": f"Обновила ролик {vid} на канале {ch_name}.",
    }


def _channel_id_from_arg(raw: str) -> str:
    text = (raw or "").strip()
    if not text:
        return ""
    m = re.search(r"(?:youtube\.com/channel/)(UC[A-Za-z0-9_-]{22})", text)
    if m:
        return m.group(1)
    if re.fullmatch(r"UC[A-Za-z0-9_-]{22}", text):
        return text
    return text


def _desc_already_has_block(desc: str, block: str) -> bool:
    """True if the full contact footer is already present (not just @algonizm_aya)."""
    d = desc or ""
    b = (block or "").strip()
    if not b:
        return True
    if b in d:
        return True
    if AYA_COMM_FOOTER_MARK in b and AYA_COMM_FOOTER_MARK in d and AYA_COMM_PHRASE in d:
        return True
    return False


def _strip_comm_footers(desc: str) -> str:
    """Remove old YouTube-only footer and any existing full contact block."""
    text = desc or ""
    if AYA_COMM_FOOTER_OLD in text:
        text = text.replace(AYA_COMM_FOOTER_OLD, "")
    text = _OLD_COMM_FOOTER_RE.sub("", text)
    text = _NEW_COMM_FOOTER_RE.sub("", text)
    text = re.sub(r"\n{3,}", "\n\n", text)
    return text.strip()


def _replace_channel_footer(current: str, footer: str) -> str:
    """Replace previous contact footer with `footer`. Idempotent; keeps main About text."""
    foot = (footer or "").strip("\n")
    body = _strip_comm_footers(current)
    if not foot:
        return body
    if _desc_already_has_block(body, foot):
        return body
    if not body:
        return foot
    return body + "\n\n" + foot


def _append_channel_description(current: str, footer: str) -> str:
    """Back-compat alias: replace_footer, not blind append."""
    return _replace_channel_footer(current, footer)


def cmd_channel_update(channel: str, text: str = "") -> dict:
    """Replace contact footer in brandingSettings.channel.description.

    Sends full brandingSettings from list. Does not change title or keywords.
    Strips the previous short YouTube-only footer so re-runs do not duplicate.
    Reads one mine-token for the channel; does not retarget other OAuth slots.
    """
    cid = _channel_id_from_arg(channel)
    footer = (text or "").strip() or AYA_COMM_FOOTER
    if not cid:
        return {
            "ok": False,
            "cmd": "channel-update",
            "error": "нужен --channel UC…",
            "reply": "Нет id канала: передайте --channel UC…",
        }
    resolved = resolve_access_for_channel(cid)
    if resolved.get("access") != "ok" or not resolved.get("token_path"):
        owner = resolved.get("owner_channel") if isinstance(resolved.get("owner_channel"), dict) else {}
        return {
            "ok": False,
            "cmd": "channel-update",
            "error": resolved.get("error") or resolved.get("access") or "auth_needed",
            "access": resolved.get("access") or "auth_needed",
            "channelId": cid,
            "owner_channel": owner,
            "account_hint": resolved.get("account_hint"),
            "token_slot": None,
            "reply": (
                f"Нет mine-доступа к каналу {owner.get('title') or cid}. "
                "QuazarVS не трогаю без mine."
            ),
        }
    token_path = resolved.get("token_path")
    slot = resolved.get("token_slot") or _token_slot_name(token_path)
    try:
        yt, _creds = yt_build(token_path, persist_refresh=False)
        resp = yt.channels().list(
            part="snippet,brandingSettings,status",
            id=cid,
        ).execute()
        items = resp.get("items") or []
        if not items:
            return {
                "ok": False,
                "cmd": "channel-update",
                "error": "channel_not_found",
                "channelId": cid,
                "access": "lost",
                "token_slot": slot,
                "reply": f"Канал {cid} не найден.",
            }
        ch = items[0]
        branding = json.loads(json.dumps(ch.get("brandingSettings") or {}))
        channel_set = branding.setdefault("channel", {})
        keep_title = channel_set.get("title") or ((ch.get("snippet") or {}).get("title") or "")
        before = channel_set.get("description") or ((ch.get("snippet") or {}).get("description") or "")
        core_before = _strip_comm_footers(before)
        after = _replace_channel_footer(before, footer)
        unchanged = after == before
        upd_desc = None
        upd_title = None
        if not unchanged:
            channel_set["description"] = after
            if keep_title:
                channel_set["title"] = keep_title
            body = {"id": cid, "brandingSettings": branding}

            def _apply(body_obj: dict) -> dict:
                return yt.channels().update(part="brandingSettings", body=body_obj).execute()

            try:
                upd = _apply(body)
            except Exception as e:
                err = classify_channel_error(e)
                # bannerExternalUrl from list is often read-only; keep full channel fields.
                if "image" in branding:
                    branding_no_image = json.loads(json.dumps(branding))
                    branding_no_image.pop("image", None)
                    try:
                        upd = _apply({"id": cid, "brandingSettings": branding_no_image})
                        err = None
                    except Exception as e2:
                        err = classify_channel_error(e2)
                        upd = {}
                else:
                    upd = {}
                if err:
                    raise RuntimeError(err) from e
            uset = ((upd.get("brandingSettings") or {}).get("channel") or {})
            upd_desc = uset.get("description")
            upd_title = uset.get("title")
        now_desc = after if not unchanged else before
        now_title = keep_title
        old_kept = True
        new_present = _desc_already_has_block(now_desc, footer)
        title_ok = True
        for attempt in range(3):
            confirm = yt.channels().list(
                part="snippet,brandingSettings,status",
                id=cid,
            ).execute()
            citems = confirm.get("items") or []
            cset = ((citems[0].get("brandingSettings") or {}).get("channel") or {}) if citems else {}
            listed_desc = cset.get("description") or ""
            listed_title = cset.get("title") or keep_title
            listed_old = (
                (not core_before) or (core_before in listed_desc)
            )
            listed_new = _desc_already_has_block(listed_desc, footer)
            listed_title_ok = (listed_title or "") == (keep_title or "")
            if listed_desc:
                now_desc = listed_desc
                now_title = listed_title
                old_kept = listed_old
                new_present = listed_new
                title_ok = listed_title_ok
            elif upd_desc:
                now_desc = upd_desc
                now_title = upd_title or keep_title
                old_kept = (not core_before) or (core_before in (now_desc or ""))
                new_present = _desc_already_has_block(now_desc, footer)
                title_ok = (now_title or "") == (keep_title or "")
            if old_kept and new_present and title_ok:
                break
            time.sleep(1)
        if not (old_kept and new_present and title_ok):
            fallback = upd_desc or after
            core_ok = (not core_before) or (core_before in (fallback or ""))
            if _desc_already_has_block(fallback, footer) and core_ok:
                now_desc = fallback
                now_title = upd_title or keep_title
                old_kept = True
                new_present = True
                title_ok = (now_title or "") == (keep_title or "")
        ok = old_kept and new_present and title_ok
        owner = resolved.get("owner_channel") if isinstance(resolved.get("owner_channel"), dict) else {}
        ch_name = owner.get("title") or keep_title or cid
        if unchanged:
            reply = (
                f"На канале {ch_name} полный блок связи уже был — описание не меняла."
            )
        elif ok:
            reply = (
                f"Заменила блок связи в описании канала {ch_name}. "
                "Основной текст на месте."
            )
        else:
            reply = (
                f"Обновила канал {ch_name}, но проверка неполная: "
                f"old_kept={old_kept}, new_present={new_present}, title_ok={title_ok}."
            )
        return {
            "ok": ok,
            "cmd": "channel-update",
            "channelId": cid,
            "unchanged": unchanged,
            "access": "ok",
            "token_slot": slot,
            "owner_channel": owner,
            "account_hint": resolved.get("account_hint"),
            "title": now_title,
            "titleUnchanged": title_ok,
            "oldKept": old_kept,
            "newPresent": new_present,
            "descriptionBefore": before,
            "descriptionAfter": now_desc,
            "reply": reply,
        }
    except Exception as e:
        err = classify_channel_error(e)
        return {
            "ok": False,
            "cmd": "channel-update",
            "error": err,
            "channelId": cid,
            "access": resolved.get("access"),
            "token_slot": slot,
            "reply": f"Не удалось обновить описание канала {cid}: {err}",
        }


def cmd_video_update(parent: str, text: str, handle: str = "", channel: str = "") -> dict:
    vid = _video_id_from_arg(parent or channel)
    desc = text if (text or "") != "" else None
    new_title = (handle or "").strip() or None
    if not vid:
        return {
            "ok": False,
            "cmd": "video-update",
            "error": "нужен --parent VIDEO_ID",
            "reply": "Нет id ролика: передайте --parent VIDEO_ID (или --channel с id ролика).",
        }
    try:
        working, _ = discover_google_token_files()
        token_slots = [_youtube_mine_for_token(p) for p in working]
        _sync_citizen_card([], token_slots)
    except Exception:
        pass
    resolved = resolve_access_for_video(vid)
    return _do_video_update(
        vid,
        description=desc,
        title=new_title,
        resolved=resolved,
    )


def cmd_pending_actions(parent: str = "", handle: str = "") -> dict:
    mark = (handle or "").strip().lower().replace("_", "-")
    if mark in ("asked-telegram", "askedtelegram") and parent:
        item = mark_pending_asked_telegram(_video_id_from_arg(parent))
        data = load_pending_actions()
        return {
            "ok": True,
            "cmd": "pending-actions",
            "marked": bool(item),
            "videoId": _video_id_from_arg(parent),
            "actions": data.get("actions") or [],
            "reply": (
                f"Отметила просьбу доступа по ролику {_video_id_from_arg(parent)}."
                if item
                else f"В очереди нет ролика {_video_id_from_arg(parent)}."
            ),
        }
    data = load_pending_actions()
    waiting = [
        a
        for a in (data.get("actions") or [])
        if isinstance(a, dict) and a.get("status") == "waiting_access"
    ]
    return {
        "ok": True,
        "cmd": "pending-actions",
        "actions": data.get("actions") or [],
        "waiting": len(waiting),
        "reply": f"Очередь действий связного: ждут доступа {len(waiting)}.",
    }


def _apply_pending_video_updates() -> list[dict]:
    """If a waiting video-update now has access, run it with that token."""
    applied: list[dict] = []
    data = load_pending_actions()
    for action in list(data.get("actions") or []):
        if not isinstance(action, dict):
            continue
        if action.get("kind") != "video-update" or action.get("status") != "waiting_access":
            continue
        vid = (action.get("videoId") or "").strip()
        if not vid:
            continue
        resolved = resolve_access_for_video(vid)
        if resolved.get("access") != "ok":
            continue
        queued_desc = action.get("description")
        result = _do_video_update(
            vid,
            description=queued_desc if isinstance(queued_desc, str) and queued_desc != "" else None,
            title=(action.get("title") or None),
            resolved=resolved,
        )
        applied.append(
            {
                "videoId": vid,
                "ok": bool(result.get("ok")),
                "error": None if result.get("ok") else result.get("error"),
                "token_slot": result.get("token_slot"),
            }
        )
    return applied


def _check_youtube_registry(reg: dict) -> tuple[list[dict], list[dict], bool]:
    working, backup_exists = discover_google_token_files()
    slots: list[dict] = []
    owned: dict[str, dict] = {}
    yt_client = None
    for path in working:
        info = _youtube_mine_for_token(path)
        slots.append(
            {
                "slot": info["slot"],
                "valid": info["valid"],
                "mine": [m["id"] for m in info["mine"]],
                "error": info["error"],
            }
        )
        if info["valid"] and yt_client is None:
            try:
                yt_client, _ = yt_build_from(path)
            except Exception:
                yt_client = None
        for m in info["mine"]:
            rec = dict(m)
            rec["slot"] = info["slot"]
            rec["token_path"] = str(path)
            owned[m["id"]] = rec
            entry = _registry_add(
                reg.setdefault("youtube", []),
                "id",
                m["id"],
                {"title": m.get("title"), "handle": m.get("handle"), "source": "mine"},
            )
            entry["lastAccess"] = "ok"
            entry["boundTokenSlot"] = info["slot"]
    rows: list[dict] = []
    for entry in list(reg.get("youtube") or []):
        if not isinstance(entry, dict):
            continue
        cid = str(entry.get("id") or "").strip()
        if not cid:
            continue
        title = (entry.get("title") or "").strip()
        handle = (entry.get("handle") or "").strip()
        hint = (entry.get("hint") or "").strip()
        row = {
            "id": cid,
            "handle": handle or None,
            "title": title or None,
            "hint": hint or None,
            "access": None,
            "error": None,
            "lastAccess": entry.get("lastAccess"),
            "boundTokenSlot": entry.get("boundTokenSlot"),
        }
        if cid in owned:
            meta = owned[cid]
            _fill_missing(entry, {"title": meta.get("title"), "handle": meta.get("handle")})
            row["title"] = entry.get("title") or row["title"]
            row["handle"] = entry.get("handle") or row["handle"]
            row["access"] = "ok"
            entry["lastAccess"] = "ok"
            slot = meta.get("slot") or ""
            if slot:
                entry["boundTokenSlot"] = slot
            row["lastAccess"] = "ok"
            row["boundTokenSlot"] = entry.get("boundTokenSlot")
            rows.append(row)
            continue
        public = None
        pub_err = None
        if yt_client is not None:
            public, pub_err = _youtube_public_lookup(yt_client, cid)
        if public:
            _fill_missing(entry, {"title": public.get("title"), "handle": public.get("handle")})
            row["title"] = entry.get("title") or row["title"]
            row["handle"] = entry.get("handle") or row["handle"]
            expect_owner = bool(hint) or cid != LEGACY_CHANNEL_ID
            if entry.get("legacy") or cid == LEGACY_CHANNEL_ID:
                expect_owner = False
            row["access"] = "auth_needed" if expect_owner else "read_only"
            row["error"] = None
        elif pub_err == "404" or (yt_client is not None and not public):
            row["access"] = "lost"
            row["error"] = pub_err or "404"
        else:
            token_err = next((s["error"] for s in slots if s.get("error")), None)
            row["access"] = "auth_needed"
            row["error"] = token_err or "no_token"
        entry["lastAccess"] = row["access"]
        row["lastAccess"] = row["access"]
        rows.append(row)
    return rows, slots, backup_exists


def _tg_error_class(exc: BaseException) -> str:
    msg = str(exc)
    low = msg.lower()
    if "403" in msg or "forbidden" in low:
        return "403"
    if "400" in msg or "bad request" in low or "chat not found" in low:
        return "400"
    return msg[:120]


def _check_one_telegram(chat_id: str, username: str, bot_id: int | None) -> dict:
    access = "lost"
    status = None
    title = None
    err = None
    looked = (chat_id or "").strip()
    tries = []
    if looked:
        tries.append(looked)
    uname = (username or "").strip().lstrip("@")
    if uname:
        tries.append(f"@{uname}")
    chat = None
    last_err = None
    for target in tries:
        try:
            chat = telegram_api("getChat", {"chat_id": target}).get("result") or {}
            looked = str(chat.get("id") or target)
            title = str(chat.get("title") or chat.get("username") or "") or None
            last_err = None
            break
        except Exception as e:
            last_err = e
            chat = None
    if chat is None:
        return {
            "access": "lost",
            "status": None,
            "title": title,
            "error": _tg_error_class(last_err) if last_err else "400",
        }
    if bot_id is None:
        return {
            "access": "lost",
            "status": None,
            "title": title,
            "error": "no_bot_id",
        }
    try:
        member = (
            telegram_api(
                "getChatMember",
                {"chat_id": str(looked), "user_id": str(bot_id)},
            ).get("result")
            or {}
        )
        status = (member.get("status") or "").strip() or None
        if status in ("creator", "administrator", "member", "restricted"):
            access = "ok"
        else:
            access = "lost"
            err = status or "not_member"
    except Exception as e:
        access = "lost"
        err = _tg_error_class(e)
    return {"access": access, "status": status, "title": title, "error": err}


def _check_telegram_registry(reg: dict) -> list[dict]:
    rows: list[dict] = []
    cfg = load_telegram_cfg()
    if not cfg.get("token"):
        for entry in reg.get("telegram") or []:
            if not isinstance(entry, dict):
                continue
            rows.append(
                {
                    "id": str(entry.get("id") or ""),
                    "username": entry.get("username") or None,
                    "title": entry.get("title") or None,
                    "kind": entry.get("kind") or None,
                    "access": "lost",
                    "error": "telegram not configured",
                }
            )
        return rows
    bot_id = None
    try:
        me = telegram_api("getMe").get("result") or {}
        bot_id = me.get("id")
        if bot_id is not None:
            bot_id = int(bot_id)
    except Exception:
        bot_id = None
    for entry in list(reg.get("telegram") or []):
        if not isinstance(entry, dict):
            continue
        cid = str(entry.get("id") or "").strip()
        username = (entry.get("username") or "").strip()
        info = _check_one_telegram(cid, username, bot_id)
        if info.get("title"):
            _fill_missing(entry, {"title": info["title"]})
        rows.append(
            {
                "id": cid,
                "username": username or None,
                "title": entry.get("title") or info.get("title"),
                "kind": entry.get("kind") or None,
                "access": info["access"],
                "status": info.get("status"),
                "error": info.get("error"),
            }
        )
    return rows


def _check_mail_registry(reg: dict) -> list[dict]:
    rows: list[dict] = []
    for entry in list(reg.get("mail") or []):
        if not isinstance(entry, dict):
            continue
        addr = (entry.get("addr") or "").strip().lower()
        if not addr:
            continue
        try:
            tr = _mailbox_transport(addr)
            if tr.get("ready"):
                access = "ready"
                err = None
            else:
                access = "no_oauth"
                err = tr.get("hint") or "no_oauth"
            rows.append(
                {
                    "addr": addr,
                    "access": access,
                    "transport": tr.get("transport"),
                    "error": err,
                }
            )
        except Exception as e:
            rows.append(
                {
                    "addr": addr,
                    "access": "error",
                    "transport": None,
                    "error": classify_channel_error(e),
                }
            )
    return rows


def _access_ok_count(rows: list[dict], ok_values: tuple[str, ...]) -> tuple[int, int]:
    n = len(rows)
    ok_n = sum(1 for r in rows if (r.get("access") or "") in ok_values)
    return ok_n, n


def _yt_label(row: dict) -> str:
    return (row.get("title") or row.get("handle") or row.get("id") or "youtube").strip()


def _tg_label(row: dict) -> str:
    return (
        row.get("title")
        or (f"@{row['username']}" if row.get("username") else None)
        or row.get("id")
        or "telegram"
    )


def cmd_channels_status() -> dict:
    """Check every registry channel with every available key. Additive registry."""
    reg = merge_channels_registry(load_channels_registry())
    youtube_rows, token_slots, backup_exists = _check_youtube_registry(reg)
    telegram_rows = _check_telegram_registry(reg)
    mail_rows = _check_mail_registry(reg)
    try:
        save_channels_registry(reg)
    except Exception:
        pass
    card_sync: dict = {}
    try:
        card_sync = _sync_citizen_card(youtube_rows, token_slots)
    except Exception:
        card_sync = {"nodeOk": False, "error": "card_sync_failed"}
    pending_applied: list[dict] = []
    try:
        pending_applied = _apply_pending_video_updates()
    except Exception:
        pending_applied = []
    yt_ok, yt_n = _access_ok_count(youtube_rows, ("ok",))
    tg_ok, tg_n = _access_ok_count(telegram_rows, ("ok",))
    mail_ok, mail_n = _access_ok_count(mail_rows, ("ready",))
    summary = f"yt {yt_ok}/{yt_n} ok, mail {mail_ok}/{mail_n}, tg {tg_ok}/{tg_n}"
    lines = [f"Каналы Айи: {summary}."]
    if backup_exists:
        lines.append("Есть отозванный backup OAuth — не использую как рабочий ключ.")
    yt_bits = []
    for row in youtube_rows:
        acc = row.get("access") or "?"
        extra = ""
        if acc == "auth_needed" and row.get("hint"):
            extra = f", нужен вход {row['hint']}"
        elif row.get("error") and acc != "ok":
            extra = f", {row['error']}"
        yt_bits.append(f"{_yt_label(row)} — {acc}{extra}")
    if yt_bits:
        lines.append("YouTube: " + "; ".join(yt_bits) + ".")
    tg_bits = []
    for row in telegram_rows:
        acc = row.get("access") or "?"
        extra = f" ({row['error']})" if row.get("error") and acc != "ok" else ""
        tg_bits.append(f"{_tg_label(row)} — {acc}{extra}")
    if tg_bits:
        lines.append("Telegram: " + "; ".join(tg_bits) + ".")
    mail_bits = []
    for row in mail_rows:
        acc = row.get("access") or "?"
        mail_bits.append(f"{row.get('addr')} — {acc}")
    if mail_bits:
        lines.append("Почта: " + "; ".join(mail_bits) + ".")
    pending_now = load_pending_actions().get("actions") or []
    if pending_applied:
        done_ids = [a.get("videoId") for a in pending_applied if a.get("ok")]
        if done_ids:
            lines.append("Исполнила отложенные video-update: " + ", ".join(done_ids) + ".")
    waiting_n = sum(
        1
        for a in pending_now
        if isinstance(a, dict) and a.get("status") == "waiting_access"
    )
    if waiting_n:
        lines.append(f"В очереди ждут доступа: {waiting_n}.")
    if card_sync.get("kvazi") is not None:
        n_res = len(card_sync.get("resources") or [])
        lines.append(
            f"Карточка {card_sync.get('citizen_name') or grantor_name()}: "
            f"квази {card_sync.get('kvazi')}, слотов {n_res}, "
            f"usable {card_sync.get('usableCount')}."
        )
    paused = card_sync.get("pausedSlots") or []
    if paused:
        lines.append("Слоты на паузе (квази дателя не положительный): " + ", ".join(paused) + ".")
    if card_sync.get("notifyMessages"):
        lines.append("Дателя уведомила о мёртвом доступе.")
    return {
        "ok": True,
        "cmd": "channels-status",
        "youtube": youtube_rows,
        "telegram": telegram_rows,
        "mail": mail_rows,
        "summary": summary,
        "revokedBackupExists": backup_exists,
        "tokenSlots": token_slots,
        "registry": str(CHANNELS_REGISTRY),
        "pendingActions": pending_now,
        "pendingApplied": pending_applied,
        "cardSync": card_sync,
        "reply": "\n".join(lines),
    }


def grantor_name() -> str:
    return DEFAULT_GRANTOR


def detect_cmd(text: str) -> str:
    low = (text or "").lower().replace("ё", "е")
    if any(
        k in low
        for k in (
            "гугл аккаунт",
            "google account",
            "google-account",
            "кто залогинен",
            "userinfo",
            "oauth аккаунт",
            "algonizmail",
        )
    ):
        return "google-account"
    if any(
        k in low
        for k in (
            "channels-status",
            "реестр канал",
            "доступ ко всем канал",
            "проверка канал",
            "все каналы",
        )
    ):
        return "channels-status"
    if any(k in low for k in ("телеграм", "telegram", "тг канал", "tg канал")):
        if any(
            k in low
            for k in (
                "profile-update",
                "описан",
                "setchatdescription",
                "setmydescription",
            )
        ):
            return "telegram-profile-update"
        if any(k in low for k in ("статус", "status", "бот")):
            return "telegram-status"
        return "telegram-updates"
    if any(
        k in low
        for k in (
            "inbox",
            "входящ",
            "письм",
            "непрочитан",
            "прочитай почт",
            "почтов",
        )
    ):
        return "mail-inbox"
    if any(k in low for k in ("почт", "email", "imap", "mail-status", "ящик")):
        return "mail-status"
    if any(
        k in low
        for k in (
            "полезн",
            "usefulness",
            "кто коммент",
            "кто ответил",
            "гражданств ютуб",
        )
    ):
        return "usefulness"
    if any(k in low for k in ("pending", "нов", "событ", "коммент ждут", "что нового")):
        return "pending"
    if any(k in low for k in ("scope", "доступ", "oauth", "права")):
        return "scopes"
    if any(k in low for k in ("коммент", "comment")):
        return "comments"
    if any(k in low for k in ("watchlist", "лайк", "like")):
        return "watchlist"
    if any(k in low for k in ("статус", "канал", "подпис", "ютуб", "youtube")):
        return "status"
    return "help"


def format_reply(cmd: str, data: dict) -> str:
    if data.get("reply"):
        return str(data["reply"])
    if not data.get("ok") and data.get("error"):
        return f"Алгонизм-связной ошибка (`{cmd}`): {data['error']}"
    if cmd == "google-account":
        email = data.get("email") or "—"
        ch = data.get("youtube_channel")
        ch_s = f"{ch.get('title')} ({ch.get('id')})" if isinstance(ch, dict) else "канала YouTube нет"
        return (
            f"**Google-аккаунт Айи (связной):** {email} "
            f"(ожидаем algonizmail@gmail.com, match={data.get('email_match')}). "
            f"YouTube: {ch_s}. {data.get('note')}"
        )
    if cmd == "scopes":
        return (
            f"**Доступ Алгонизм-связной (Google/YouTube):** channel={data.get('configuredChannelId')}; "
            f"scopes={data.get('scopes')}; missing={data.get('missing')}; "
            f"max_access={data.get('max_access')}. {data.get('note')}"
        )
    if cmd == "help":
        return (
            "Алгонизм-связной (algonism-svyaznoy; legacy: quazar-youtube-agent / "
            "algonism-youtube): сначала Google-аккаунт (`google-account`), затем YouTube — "
            "status, comments, pending (все выданные каналы), usefulness, reply, "
            "comment-delete, scopes, "
            "watchlist, sync-likes. Почта — mail-status, mail-inbox "
            "(все выданные ящики: algonizmail, quazardr, …). "
            "Telegram — telegram-status, telegram-updates, telegram-handle-update, "
            "telegram-set-webhook, telegram-webhook-info, telegram-send, "
            "telegram-profile-update (описание канала/чата, бот, пин «о канале», "
            "один пост связи; без дублей, title не менять). "
            "Реестр всех когда-либо данных каналов — channels-status "
            "(YouTube + Telegram + почта; только добавляет, не забывает). "
            "Ролик: video-update --parent VIDEO_ID --text DESC [--handle TITLE] "
            "(все ключи; нет доступа — очередь pending-actions и просьба входа). "
            "Канал: channel-update --channel UC… [--text FOOTER] — заменить прежний "
            "короткий footer на полный блок связи (без дублей; полный brandingSettings, "
            "title/keywords не менять). "
            f"YOUTUBE_CHANNEL_ID={configured_channel_id() or '(mine, когда канал будет)'}. "
            f"Ключи: {SVYAZNOY_HOME}."
        )
    return json.dumps(data, ensure_ascii=False)[:1200]


def main() -> int:
    ap = argparse.ArgumentParser(
        prog="algonism-svyaznoy",
        description="Алгонизм-связной — внешние каналы (YouTube + mail + Telegram); "
        "binary: quazar-youtube-agent. Канон: Секретарь → связной → внешнее. "
        "channels-status: реестр всех когда-либо данных каналов. "
        "video-update: доступ по всем ключам, иначе очередь pending-actions. "
        "channel-update: заменить footer связи в описании канала (полный brandingSettings). "
        "telegram-profile-update: дописать YouTube в описания Telegram без затирания.",
    )
    ap.add_argument("text", nargs="*")
    ap.add_argument(
        "--cmd",
        choices=[
            "google-account",
            "status",
            "comments",
            "watchlist",
            "sync-likes",
            "pending",
            "reply",
            "comment-delete",
            "scopes",
            "help",
            "auto-reply-dry",
            "mail-status",
            "mail-inbox",
            "telegram-status",
            "telegram-updates",
            "telegram-handle-update",
            "telegram-set-webhook",
            "telegram-webhook-info",
            "telegram-send",
            "telegram-profile-update",
            "channels-status",
            "video-update",
            "channel-update",
            "pending-actions",
            "usefulness",
            "resolve-handle",
        ],
    )
    ap.add_argument("--handle", default="")
    ap.add_argument("--channel", default="")
    ap.add_argument("--parent", default="")
    ap.add_argument("--text", dest="reply_text", default="")
    ap.add_argument("--source-comment", default="")
    ap.add_argument("--bootstrap", action="store_true")
    ap.add_argument("--from", dest="citizen", default="")
    ap.add_argument("--limit", type=int, default=5)
    args = ap.parse_args()
    text = " ".join(args.text).strip()
    cmd = args.cmd or (detect_cmd(text) if text else "help")

    if cmd == "help":
        data = {"ok": True, "cmd": "help"}
    elif cmd == "google-account":
        data = cmd_google_account()
    elif cmd == "scopes":
        data = cmd_scopes()
    elif cmd == "pending":
        video_id = ""
        parent = (args.parent or "").strip()
        if parent and not parent.startswith("UC") and len(parent) >= 6:
            video_id = parent
        data = cmd_pending(
            bootstrap=args.bootstrap, channel_id=args.channel, video_id=video_id
        )
    elif cmd == "reply":
        data = cmd_reply(args.parent, args.reply_text, args.source_comment or None)
    elif cmd == "comment-delete":
        data = cmd_comment_delete(args.parent or args.source_comment or text)
    elif cmd == "mail-status":
        data = cmd_mail_status()
    elif cmd == "mail-inbox":
        data = cmd_mail_inbox(limit=args.limit, mailbox=args.channel)
    elif cmd == "telegram-status":
        data = cmd_telegram_status()
    elif cmd == "telegram-updates":
        data = cmd_telegram_updates(limit=args.limit)
    elif cmd == "telegram-handle-update":
        raw = (args.reply_text or "").strip()
        if not raw:
            raw = sys.stdin.read()
        data = cmd_telegram_handle_update(raw)
    elif cmd == "telegram-set-webhook":
        data = cmd_telegram_set_webhook()
    elif cmd == "telegram-webhook-info":
        data = cmd_telegram_webhook_info()
    elif cmd == "telegram-send":
        data = cmd_telegram_send(args.reply_text, args.channel, args.parent)
    elif cmd == "telegram-profile-update":
        data = cmd_telegram_profile_update()
    elif cmd == "channels-status":
        data = cmd_channels_status()
    elif cmd == "video-update":
        data = cmd_video_update(
            args.parent, args.reply_text, args.handle, args.channel
        )
    elif cmd == "channel-update":
        data = cmd_channel_update(args.channel, args.reply_text)
    elif cmd == "pending-actions":
        data = cmd_pending_actions(args.parent, args.handle)
    elif cmd == "usefulness":
        data = cmd_usefulness()
    elif cmd == "resolve-handle":
        data = cmd_resolve_handle(args.handle or text)
    elif cmd == "status":
        cid = configured_channel_id()
        helper_args = [cid] if cid else []
        data = run_helper("quazar-youtube-status.py", helper_args)
        if isinstance(data, dict):
            data["configuredChannelId"] = cid or None
    elif cmd == "comments":
        data = run_helper("quazar-youtube-my-comments.py", timeout=300)
    elif cmd == "watchlist":
        data = run_helper("quazar-youtube-watchlist.py")
    elif cmd == "sync-likes":
        data = run_helper("quazar-youtube-sync-likes.py", timeout=300)
    elif cmd == "auto-reply-dry":
        data = run_helper("quazar-youtube-auto-reply.py", ["--dry-run"], timeout=300)
    else:
        data = {"ok": False, "error": f"unknown cmd {cmd}"}

    reply = format_reply(cmd, data if isinstance(data, dict) else {"ok": False})
    result = {
        "ok": bool(data.get("ok")) if isinstance(data, dict) else False,
        "agent": "algonism-svyaznoy",
        "cmd": cmd,
        "citizen": args.citizen or None,
        "reply": reply,
        "data": data,
        "configuredChannelId": configured_channel_id() or None,
    }
    if isinstance(data, dict) and data.get("error"):
        result["ok"] = False
        result["error"] = data["error"]
    if cmd == "channels-status" and isinstance(data, dict):
        for key in (
            "youtube",
            "telegram",
            "mail",
            "summary",
            "pendingActions",
            "pendingApplied",
            "cardSync",
            "tokenSlots",
        ):
            if key in data:
                result[key] = data[key]
    if cmd == "video-update" and isinstance(data, dict):
        for key in (
            "videoId",
            "access",
            "owner_channel",
            "account_hint",
            "token_slot",
            "pending",
            "title",
        ):
            if key in data:
                result[key] = data[key]
    if cmd == "channel-update" and isinstance(data, dict):
        for key in (
            "channelId",
            "access",
            "owner_channel",
            "account_hint",
            "token_slot",
            "title",
            "titleUnchanged",
            "oldKept",
            "newPresent",
            "unchanged",
            "descriptionBefore",
            "descriptionAfter",
        ):
            if key in data:
                result[key] = data[key]
    if cmd == "telegram-profile-update" and isinstance(data, dict):
        for key in ("surfaces", "untouched", "wrote", "denied"):
            if key in data:
                result[key] = data[key]
    out(result)
    return 0 if result.get("ok") else 1


if __name__ == "__main__":
    raise SystemExit(main())
