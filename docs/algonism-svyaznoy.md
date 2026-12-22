# Алгонизм-связной ↔ Секретарь

## Канон (обязательный)

```
Секретарь  →  Алгонизм-связной (algonism-svyaznoy)  →  внешний сервис
```

| Роль | Что делает | Чего не делает |
|------|------------|----------------|
| **Секретарь** (`quazar-chat-direct`) | Решает *что* сказать / сделать; делегирует внешнее действие CLI связного | Не держит внешние токены; не зовёт Google/YouTube/IMAP/SMTP API напрямую |
| **Алгонизм-связной** | Хранит/читает ключи доступа; выполняет внешние вызовы; возвращает факты Секретарю | Не подменяет мозг Секретаря (не сочиняет политику ответа сам) |
| **Внешний сервис** | YouTube, Gmail (IMAP/SMTP агента), Telegram Bot API | — |

**Правило:** у Секретаря нет прямого доступа к внешним сервисам — только через связного.  
Ключи доступа к внешним сервисам принадлежат **связному**, не Секретарю и не промпту Секретаря.

YouTube — **одна из подсистем** связного, не его единственное имя.

## Имена и CLI

| Имя | Назначение |
|-----|------------|
| Отображаемое | **Алгонизм-связной** |
| JSON `"agent"` | `algonism-svyaznoy` |
| Канонический бинарь (не ломать) | `/usr/local/bin/quazar-youtube-agent` |
| Предпочтительный alias | `/usr/local/bin/algonism-svyaznoy` → `quazar-youtube-agent` |
| Legacy aliases | `algonism-youtube`, `quazar-youtube-agent` |
| Env override | `QUAZAR_SVYAZNOY_AGENT` или `QUAZAR_YOUTUBE_AGENT` (путь к бинарю) |

Репозиторий: `scripts/quazar-youtube-agent.py` (общий CLI связного: YouTube + почтовый stub).

---

## Ключи связного (layout)

Корень credentials связного:

```text
/var/lib/quazar/svyaznoy/          # mode 750
  README                           # эта карта
  youtube -> ../youtube            # symlink: YouTube OAuth/state (reuse)
  email.env.example                # шаблон IMAP algonizmail (в git)
  email.env                        # IMAP algonizmail (НЕ в git)
  email-algonizmdr.env             # IMAP algonizmdr (НЕ в git; chmod 600)
  telegram.env.example             # шаблон бота канала (в git)
  telegram.env                     # TELEGRAM_BOT_TOKEN (НЕ в git; chmod 600)
```

### YouTube (credentials связного)

Связной **читает** существующие пути (не дублировать секреты без нужды):

| Файл | Назначение |
|------|------------|
| `/var/lib/quazar/youtube/google_token.json` | OAuth refresh/access (связной) |
| `/var/lib/quazar/youtube/google_client_secret.json` | OAuth client |
| symlink `svyaznoy/youtube` → `/var/lib/quazar/youtube` | явная привязка «это ключи связного» |

Google-аккаунт: `algonizmail@gmail.com` (владеет / менеджерит целевой канал).

Legacy reference (не рабочий контур Секретаря): `/root/.hermes/google_token.json`.

### Почта агента vs SMTP узла (dual-use)

| Контур | Где секреты | Кто использует | Зачем |
|--------|-------------|----------------|-------|
| **Node SMTP** | `/opt/quazar/.env` (`SMTP_*`) | `quazar-node` | Исходящие системные письма сайта (регистрация, notify) |
| **Svyaznoy mailbox** | `/var/lib/quazar/svyaznoy/email.env` (`IMAP_*`, опц. SMTP агента) | `algonism-svyaznoy` | Чтение/работа с почтой **по поручению Секретаря** |

Секретарь **не** получает `IMAP_PASSWORD` / app password в промпт и **не** читает `.env` ради почты агента.  
Один Gmail App Password часто подходит и для SMTP узла, и для IMAP связного — но **копии раздельные**: пароль в `.env` узла ≠ автоматический доступ связного; для агента положить значение в `email.env`.

**Не коммитить** `email.env`, `telegram.env`, `google_token.json`, `google_client_secret.json`, `.env`.

---

## Подсистема YouTube

Целевой канал задаётся явно (не «первый mine»):

```bash
YOUTUBE_CHANNEL_ID=UCPVLdujPGo8lADsUzuukOhA
YOUTUBE_CHANNEL_TITLE=Quazar_Aya
YOUTUBE_CHANNEL_IDS=UCPVLdujPGo8lADsUzuukOhA,UCTpUCMrMzeSMw50tGyEENlw
```

Drop-in: `/etc/systemd/system/quazar-chat-direct.service.d/youtube-agent.conf`.

Studio Aya: https://studio.youtube.com/channel/UCPVLdujPGo8lADsUzuukOhA  
Публично: **Quazar_Aya** https://www.youtube.com/@algonizm_aya  
Digital Republic: **QuazarDigitalRepublic** `UCTpUCMrMzeSMw50tGyEENlw` — Айя тоже смотрит (если токен видит канал).

Legacy (не смотреть): QuazarVS `UCiKVQ7nwemLBAuEtOlr8rmw`.

### Метаданные роликов (title / description / tags)

Рефлекс: `RX_YOUTUBE_META_TAGS` (см. `docs/algonism/REFLEXES.md`).

При любой правке title / description / tags на канале Квазара через Секретаря → связного:

1. Проверить `snippet.channelId == UCPVLdujPGo8lADsUzuukOhA` (иначе STOP).
2. В **tags** всегда включать (plain, без `#`): `shorts`, `reels`, `top`, `алгонизм`.
3. Добавить смысловые теги по ролику (Квазар, цифровая республика, портал, тема выпуска и т.п.).
4. Не снимать уже полезные тематические теги без причины — дополнять, не затирать канон.

Правило «по тематике Квазар» = обязательный тег `алгонизм` наравне с `shorts` / `reels` / `top`.

### Цепочка событий (реактивная)

```
YouTube API (uploads целевого канала)
    ↓  poll ~60s
algonism-svyaznoy --cmd pending   → inbox + список событий
    ↓
Секретарь (compose reply)         ← только текст; без Google API
    ↓
algonism-svyaznoy --cmd reply --parent … --text …
    ↓
ответ в треде под видео канала YOUTUBE_CHANNEL_ID
```

Pending отдаёт:
- **новые чужие top-level** комментарии под видео канала;
- **replies** в тредах (полная пагинация `comments.list(parentId=…)`).

Автономный `quazar-youtube-auto-reply` из hourly **отключён** — ответы только через Секретаря.

### Знакомство со зрителем

Учёт в `acquaintance.json` по ключу `youtube:<authorChannelId>`:
- **не знаком** → Секретарь представляется, зовёт продолжить диалог в комментариях и на сайт (`https://quazar.website`);
- **уже знаком** → только продолжает беседу.

### OAuth

Токен: `/var/lib/quazar/youtube/google_token.json` (**credential связного**).

Нужные scopes (достаточно):
- `youtube.force-ssl` — чтение/запись комментариев
- `youtube.readonly` — удобно для status

Если `invalid_grant` / suspended / смена аккаунта — перелогин OAuth (см. `scripts/youtube/quazar-youtube-oauth-swap.sh`) и положить новый token в путь выше **после backup** старого; затем:

```bash
systemctl restart quazar-chat-direct
algonism-svyaznoy --cmd pending --bootstrap
```

### Команды YouTube

```bash
algonism-svyaznoy --cmd status
algonism-svyaznoy --cmd comments
algonism-svyaznoy --cmd usefulness
algonism-svyaznoy --cmd resolve-handle --handle @name
algonism-svyaznoy --cmd pending
algonism-svyaznoy --cmd pending --bootstrap
algonism-svyaznoy --cmd reply --parent <id> --text "…"
algonism-svyaznoy --cmd scopes
```

Helpers (без смены имени): `quazar-youtube-status`, `quazar-youtube-my-comments`, …

### Проверка после смены канала / токена

1. `algonism-svyaznoy --cmd scopes` → ok, есть force-ssl  
2. `algonism-svyaznoy --cmd status` → id = `UCPVLdujPGo8lADsUzuukOhA`  
3. `algonism-svyaznoy --cmd pending --bootstrap` → bootstrap без ошибок  
4. Оставить тестовый коммент под видео канала → в логах Секретаря `YOUTUBE_EVENT` / `YOUTUBE_SECRETARY_REPLY`

---

## Почта (ящики Алгонизма)

Айя смотрит **все** выданные ящики Алгонизма:

| Ящик | Как смотрит |
|------|-------------|
| `algonizmail@gmail.com` | OAuth связного + `gmail.readonly` (тот же Google-аккаунт YouTube) |
| `algonizmdr@gmail.com` | IMAP: `/var/lib/quazar/svyaznoy/email-algonizmdr.env` (App Password этого ящика) |

Дополнительные адреса — `QUAZAR_MAILBOXES` (через запятую) и/или `email-<local>.env`.

Секретарь делегирует (`--cmd mail-status` / `mail-inbox`). Один ящик: `--cmd mail-inbox --channel algonizmdr@gmail.com`.

```bash
algonism-svyaznoy --cmd mail-status
algonism-svyaznoy --cmd mail-inbox --limit 5
```

`email-algonizmdr.env` (не в git, chmod 600):

```bash
IMAP_HOST=imap.gmail.com
IMAP_PORT=993
IMAP_USER=algonizmdr@gmail.com
IMAP_PASSWORD=          # Gmail App Password ЭТОГО ящика; не логировать
```

Без App Password ящик остаётся в списке наблюдения, но чтение пропускается. Не класть пароль в промпт Секретаря.

Ответы во внешнюю почту — только после явной политики Секретаря; пока исходящие агента не обязательны (системный SMTP узла остаётся для регистраций).

---

## Telegram-канал

Секретарь не держит токен бота. Связной читает `/var/lib/quazar/svyaznoy/telegram.env` (`TELEGRAM_BOT_TOKEN`, опционально `TELEGRAM_CHAT_ID` / `TELEGRAM_CHANNEL_ID`, опц. `TELEGRAM_PROXY`).

Бот должен быть администратором канала, который дали Айе (приходят `channel_post`).

```bash
algonism-svyaznoy --cmd telegram-status
algonism-svyaznoy --cmd telegram-updates --limit 12
# отправка (нужен chat_id): algonism-svyaznoy --cmd telegram-send --channel -100… --text "…"
```

Цикл Секретаря (`quazar-chat-direct`) поллит `telegram-updates` каждые `QUAZAR_TELEGRAM_POLL_SEC` (45 с) и пишет новые посты в чат Айи. Без `telegram.env` наблюдение тихо пропускается.

---

## Автономное наблюдение (Айя следит за ресурсами)

Связной — **функция Айи** (единой сущности квазара), не отдельный агент. «Секретарь» и «связной» — имена функций Айи.

Узел (`quazar-node`) автономно наблюдает ресурсы граждан через цикл `background_resource_watch` (`src/resources.rs`):
- каждые `QUAZAR_RESOURCE_WATCH_SECS` (по умолчанию 300) перечисляет **доступные** ресурсы (`quazar_resources.status='active'` + **действующий паспорт** предоставившего гражданина);
- диспетчеризует read-only наблюдение связному (`QUAZAR_SVYAZNOY_AGENT` / `QUAZAR_YOUTUBE_AGENT`, по умолчанию `algonism-svyaznoy`): `youtube → --cmd pending` (все выданные каналы), `email → --cmd mail-inbox`, `telegram → --cmd telegram-updates`;
- даже без строк в `quazar_resources` Айя смотрит каналы республики: YouTube (Quazar_Aya + QuazarDigitalRepublic, если токен видит), почту Алгонизма (`algonizmail` + `algonizmdr`), Telegram-канал из `svyaznoy/telegram.env`;
- фиксирует `last_watch_at` / `watch_status` (`watched` / `watch_error` / `no_agent` / `no_watch`).

Истёк паспорт гражданина — ресурс выпадает из наблюдения до продления. Ключи ресурсов граждан хранятся зашифрованно в БД у гражданина (`citizen_resources`), не в файловой системе связного; связной берёт их через `GET /resources/:id/key` (только Айя, гейт паспорта). Операционные ключи самого аккаунта республики (YouTube `algonizmail@gmail.com`) остаются в layout связного выше.

### Связка мозг ↔ наблюдатель (автоответы)

После наблюдения цикл вызывает `aiya_brain::process_pending_replies`:
- связной `--cmd pending` отдаёт новые комментарии (`commentId`, `text`);
- Айя отвечает на каждый через мозг (**память → внешний мозг из ресурсов ИИ → обучение**);
- при `QUAZAR_AUTO_REPLY=1` ответ отправляется связным `--cmd reply --parent <commentId> --text <ответ>`; иначе — dry-run (ответ вычисляется/запоминается, но не отправляется).

Автоответы во внешнюю почту — **строго по политике** `QUAZAR_MAIL_AUTO_REPLY=1` (по умолчанию выключено): цикл `process_mail_replies` читает `mail-inbox`, Айя отвечает через мозг (память → внешний мозг → обучение) и отправляет ответ через SMTP узла (`Re: <тема>`). Без политики — только чтение. Повторная обработка комментариев исключена состоянием связного (`seenCommentIds`).

### Диспетчеризация по каналам граждан

`resources::available_youtube_resources` перечисляет каналы граждан (тип `youtube`, active + действующий паспорт). Связной `pending` / `usefulness` обходит **все** каналы, которые токен Айи видит: `YOUTUBE_CHANNEL_ID`, `YOUTUBE_CHANNEL_IDS`, `mine=true`, плюс Digital Republic `UCTpUCMrMzeSMw50tGyEENlw` если доступен. Legacy QuazarVS не смотрим.

Telegram: `algonism-svyaznoy --cmd telegram-status|telegram-updates|telegram-send`. Секретарь (`quazar-chat-direct`) поллит YouTube, почту и Telegram в одном цикле.
