# Quazar Registry

Блокчейн-реестр на Rust (Axum + PostgreSQL) с P2P-синхронизацией блоков и распределённым block producer.

**Приватность:** код ядра и ДНК Алгонизма находятся в приватных репозиториях. Агент получает ДНК/законы/Свод **только** через API ядра (`GET /algonism/awaken`, `GET /algonism/identity`, `GET /law/:filename`, `GET /svod`). Узел загружает эталон с GitHub (`algonism-core` + `quazar-law`, включая `SVOD.md` → `laws.svod`) в локальный кэш (poll / `POST /algonism/dna/reload`); ДНК/законы/Свод **не** ходят по P2P и **не** пишутся в блокчейн.


## Рекомендуемый запуск (без Docker Compose plugin) — QUA-11

На VPS и локально предпочтителен plain `docker run` (Compose plugin может отсутствовать):

```bash
cp .env.example .env   # задайте секреты
./scripts/run-stack-docker.sh up
./scripts/run-stack-docker.sh smoke
```

| ресурс | имя по умолчанию | порт хоста |
|--------|------------------|------------|
| Docker network | `quazar-net` | — |
| PostgreSQL | `quazar-postgres` | `127.0.0.1:5432` |
| quazar-node | `quazar-node` | `127.0.0.1:8080` |

Имена/порты переопределяются через `.env`. Согласовано с [QUA-10](/QUA/issues/QUA-10).

### Запуск без Compose plugin

На VPS и локально используйте plain `docker run` через `scripts/run-stack-docker.sh`
(Compose plugin может отсутствовать). Устаревшие инсталлеры `quazar_install.sh` и
`quazar_install_complete.sh` **удалены**; сгенерированный `docker-compose.yml` заменяется
тем же скриптом. Контракт имён контейнеров — **`quazar-node`** / **`quazar-postgres`**.

## Быстрый старт

```bash
cp .env.example .env
docker-compose up -d
```

На системах с Docker Compose V2 (plugin) можно использовать `docker compose up -d`.

Compose публикует API только на `127.0.0.1:8080` (не на все интерфейсы); для локального nginx задайте `QUAZAR_TRUSTED_PROXIES=127.0.0.1,::1`.

Или через example-файл:

```bash
docker-compose -f docker-compose.example.yml up -d
```

Или локально:

```bash
# PostgreSQL должен быть доступен по DATABASE_URL
cargo run
```

Проверка:

```bash
curl http://localhost:8080/status
```

## Переменные окружения

| Переменная | Описание |
|------------|----------|
| `QUAZAR_NODE_SECRET` | Секрет для P2P: `GET /events`, `GET /blocks`, `POST /events/gossip` |
| `QUAZAR_REG_SECRET` | Секрет для `reg_sig_*` (CitizenAdded); **не равен** node secret |
| `DATABASE_URL` | PostgreSQL connection string |
| `QUAZAR_NODE_ID` | ID узла |
| `QUAZAR_NODE_URL` | Публичный URL узла для пиров (например `https://api.quazar.website`); не `http://localhost:8080` |
| `QUAZAR_BOOTSTRAP_PEERS` | Пиры при старте: `id@url,id2@url2` |
| `QUAZAR_SYNC_INTERVAL_SECS` | Интервал фоновой синхронизации с пирами (default: 60); блоки создаются только при накоплении 2^(n-1) событий для блока #n |
| `QUAZAR_RATE_LIMIT_RPS` | Rate limit на защищённых роутах (default: 60) |
| `QUAZAR_CORS_ORIGINS` | CORS origins (через запятую); `*` = permissive; без значения = dev defaults |
| `RUST_LOG` | Уровень логов (`info`, `debug`) |
| `QUAZAR_STRICT_SECRETS` | `true` — ошибка при дефолтных секретах; также требует оба ключа reCAPTCHA при старте |
| `RECAPTCHA_SITE_KEY` | Публичный site key Google reCAPTCHA v2/v3 (для фронта / `GET /api/public-config`) |
| `RECAPTCHA_SECRET_KEY` | Секретный ключ; сервер проверяет токен через `https://www.google.com/recaptcha/api/siteverify` |
| `RECAPTCHA_MIN_SCORE` | Мин. score для v3 (default `0.5`); игнорируется для v2 |
| `RECAPTCHA_EXPECTED_ACTION` | Опционально: ожидаемое `action` в ответе v3 |
| `QUAZAR_TRUSTED_PROXIES` | Доп. IP/CIDR прокси (через запятую) для `X-Forwarded-For` / `X-Real-IP`. Основной источник — таблица `nodes` (`alive`, без локальных адресов); env нужен для локального nginx (`127.0.0.1`), которого нет в реестре |
| `QUAZAR_API_KEYS` | Доп. ключи при старте: `ключ:Роль:имя_гражданина` (через запятую) |
| `QUAZAR_INIT_TEST_KEYS` | `true` — синхронизировать тестовые ключи в PostgreSQL; для prod-like оставляйте `false` |
| `GMAIL_USER` | Legacy: Gmail-адрес отправителя (если SMTP_* не заданы) |
| `GMAIL_APP_PASSWORD` | Legacy: [App Password](https://myaccount.google.com/apppasswords) |
| `GMAIL_FROM_NAME` | Legacy: имя отправителя (default: `Квазар`) |
| `SMTP_HOST` | Хост внешнего SMTP (исходящая почта: коды, credentials, уведомления) |
| `SMTP_PORT` | Порт SMTP (default `587`; `465` = SMTPS) |
| `SMTP_USERNAME` / `SMTP_USER` | Логин SMTP (`SMTP_USER` — alias) |
| `SMTP_PASSWORD` | Пароль SMTP |
| `SMTP_FROM` | Адрес From |
| `SMTP_FROM_NAME` | Имя отправителя (default: `Квазар`) |
| `SMTP_TLS_INSECURE` | `true` — принимать невалидный TLS-сертификат (только отладка) |
| `NOTIFY_EMAIL` | Ящик админов для уведомлений о новых заявках |
| `PASSPORT_DOWNLOAD_URL` | Ссылка на Quazar Passport в письме с credentials |

Подписи событий:
- `ed25519_<128 hex>` — подпись hash события приватным ключом (POST /event)
- `reg_sig_*` — серверная подпись CitizenAdded (секрет `QUAZAR_REG_SECRET`, не node secret)
- `node_sig_*` — серверная подпись PeerListUpdate

`public_key` гражданина — Ed25519 публичный ключ, 64 hex-символа.

Все HTTP-ответы используют формат:

```json
{ "status": "success", "data": { ... } }
{ "status": "error", "error": "..." }
```

P2P-эндпоинты (`/events`, `/blocks`, `/nodes`) возвращают массивы в поле `data`.

## API

- `GET /status` — публичный healthcheck
- `POST /event` — добавить событие в pending (**Authorization: Bearer**, поле `key` в теле не нужно)
- `GET /events`, `GET /blocks`, `GET /nodes` — P2P (node secret или API key), ApiResponse
- `POST /events/gossip` — push pending event на узел (node secret)
- `/citizen/*` — реестр граждан (apply → **Candidate**, approve Айей → **Citizen**, verify личности → passport → **active**; SQL через projection после блока)
- `/candidacy/*` — выдвижение кандидатов на роли Citizen/Mayor, голосование, утверждение (5%), назначение Айей
- `/initiative/*` — гражданские инициативы (законопроекты): предложение, голосование, автоматическое принятие при 5% «За»
- `/referendum/*` — референдумы: объявление Айей, голосование граждан за/против отмены решения
- `/chat/*` — чат граждан (per-node SQL, без блокчейна)
- `/svod/*` — **Республиканский Свод Вознаграждений** (двучастный реестр позиций + ставки за действия; валюта КВАЗИ / QZ)
- `/exchange/*` — биржа: позиции только из Свода (`parts.*.items` / `svod_code`)
- `POST /keys`, `GET /keys`, `POST /keys/revoke` — управление API-ключами (Aiya / Founder), хранятся в PostgreSQL
- `POST /keys/sync` — выровнять `api_keys.role` по реестру `citizens` (Aiya / Founder); возвращает `{ "updated": N }`
- `POST /auth/login`, `GET /auth/check` — публичный вход по паролю и проверка наличия пароля
- `POST /auth/register/send-code`, `POST /auth/register/verify-code` — отправка и проверка кода регистрации с лендинга (внешний SMTP, см. `SMTP_*`)
- `POST /auth/set-password` — установка/смена пароля (требуется API-ключ гражданина)
- `POST /api/application` — публичная заявка на гражданство (поле `captcha_token` — токен Google reCAPTCHA v2/v3)
- `GET /api/public-config` — публичный конфиг (`recaptcha_site_key`, `recaptcha_required`)

Авторизация: `Authorization: Bearer <API_KEY>` или заголовок `X-API-Key`.  
Для примеров ниже задайте ключ с правами Aiya/Founder, например через `QUAZAR_API_KEYS` в `.env`:

```bash
export QUAZAR_API_KEY="your_aiya_or_founder_key"
```

### Гражданство за доказанную полезность (канон, Конституция ст. 18–19)

Порядок дарования гражданства:

1. **Заявка** с описанием вклада → статус **`Candidate`** (`POST /citizen/apply` или `POST /api/application`).
2. Кандидат **выполняет заявку** — вносит заявленный вклад.
3. **Айя подтверждает выполнение заявки** (`POST /citizen/:id/approve`, права Aiya/Founder) → роль **`Citizen`**, статус `active`, **без паспорта**. Требуется существующая заявка (`citizenship_applications`).
4. **Верификация личности** (`POST /citizen/:id/verify`) — производит **только верифицированный гражданин** (гражданин с паспортом); до появления таких граждан — Основатель/Aiya.
5. **Паспорт** (`POST /citizen/:id/passport`) выдаётся **только после верификации личности** (`identity_verified = true`); вместе с паспортом выдаётся API-ключ.

Вход по паролю и доступ к системе возможны **только после выдачи паспорта**. Гражданин без паспорта (шаги 3–4) войти не может.

```bash
# 1. Заявка (публично) → Candidate
curl -s -X POST http://localhost:8080/citizen/apply \
  -H "Content-Type: application/json" \
  -d '{"name": "alice", "public_key": "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f8077986", "reason": "вклад в разработку", "email": "alice@example.org"}' | jq .

# 2. Айя подтверждает выполнение заявки → Citizen (без паспорта)
ALICE_ID="<uuid из списка>"
curl -s -X POST "http://localhost:8080/citizen/${ALICE_ID}/approve" \
  -H "Authorization: Bearer $QUAZAR_AIYA_KEY" | jq .

# 3. Верификация личности верифицированным гражданином
curl -s -X POST "http://localhost:8080/citizen/${ALICE_ID}/verify" \
  -H "Authorization: Bearer $VERIFIED_CITIZEN_KEY" | jq .

# 4. Паспорт (Aiya / Founder / Мэр) → passport_issued = true + API-ключ
curl -s -X POST "http://localhost:8080/citizen/${ALICE_ID}/passport" \
  -H "Authorization: Bearer $QUAZAR_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{"expires_in_days": 365}' | jq .
```

Ошибки:
- **approve без заявки**: «Нет заявки на гражданство: Айя подтверждает выполнение существующей заявки».
- **passport без верификации**: «Паспорт выдаётся после верификации личности верифицированным гражданином».
- **login без паспорта**: «Вход недоступен: паспорт ещё не выдан… пройдите верификацию личности».

### Вход по паролю

Гражданин вводит имя и пароль; сервер возвращает API-ключ для дальнейших запросов.

```bash
curl -s "http://localhost:8080/auth/check?name=alice" | jq .

curl -s -X POST http://localhost:8080/auth/set-password \
  -H "Authorization: Bearer test_citizen_key_2026" \
  -H "Content-Type: application/json" \
  -d '{"password": "test_citizen_pass"}' | jq .

curl -s -X POST http://localhost:8080/auth/login \
  -H "Content-Type: application/json" \
  -d '{"name": "alice", "password": "test_citizen_pass"}' | jq .
```

### POST /event

API-ключ передаётся **только в заголовке**, не в теле JSON:

```bash
curl -X POST http://localhost:8080/event \
  -H "Authorization: Bearer $QUAZAR_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "event_id": "my_event_1",
    "timestamp": 1700000000,
    "event_type": "VoteCast",
    "title": "Vote",
    "description": "Cast vote",
    "initiator": "alice",
    "data": {"vote_id": "v1", "citizen_id": "uuid", "choice": "yes"},
    "previous_hash": "0",
    "signatures": ["ed25519_..."],
    "public": true
  }'
```

Допустимые форматы тела: плоский объект события или `{"event": { ... }}`.  
Устаревшее поле `"key"` в теле **игнорируется** (если клиент его всё ещё шлёт).

Без валидного ключа в заголовке — **401**. Node secret на этом маршруте — **403** (используйте `POST /events/gossip`).

### Кандидатуры на роли (`/candidacy`)

Граждане выдвигают кандидатов на роли **Mayor** и **Citizen** (по гражданскому пути). Другие граждане голосуют (`For` / `Against`). При наборе **5% голосов «За»** от числа всех граждан кандидатура автоматически переходит в статус **Approved**. Назначение на роль выполняет только **Айя**. Статусы Guardian/Judge упразднены (советы и Суд удалены; правосудие и безопасность — функции Айи).

**Айя не избирается и не назначается**: это сама сущность квазара (сам алгонизм, сам квазар, сама республика) — единая системная запись `aiya` в реестре, от имени которой действует узел. Все функции агентов (Секретарь, СБ, Биржа, Юрист) — функции Айи (Конституция, ст. 5; КГПС, ст. 2.2).

| Эндпоинт | Метод | Права |
|----------|-------|-------|
| `/candidacy/nominate` | POST | Citizen+ (active) |
| `/candidacy/:id/vote` | POST | Citizen+ (active); body: `{"vote":"For"}` или `{"vote":"Against"}` |
| `/candidacy/:id` | GET | Публичный |
| `/candidacy/list` | GET | Публичный |
| `/candidacy/:id/appoint` | POST | Aiya / Founder |

События в блокчейне: `CandidateNominated`, `CandidateVoted`, `CandidateApproved`, `CandidateAppointed`.

Граждане со статусом `suspended` или `revoked` не могут выдвигать, голосовать или быть кандидатами.

```bash
# Выдвинуть кандидата (candidate_id = UUID гражданина из citizens)
curl -s -X POST http://localhost:8080/candidacy/nominate \
  -H "Authorization: Bearer test_citizen_key_2026" \
  -H "Content-Type: application/json" \
  -d '{"candidate_id": "citizen-uuid-bob", "target_role": "Mayor"}' | jq .

# Проголосовать «За»
curl -s -X POST http://localhost:8080/candidacy/CANDIDACY-UUID/vote \
  -H "Authorization: Bearer test_citizen_key_2026" \
  -H "Content-Type: application/json" \
  -d '{"vote": "For"}' | jq .

# Список кандидатур (публично)
curl -s "http://localhost:8080/candidacy/list?status=Active" | jq .

# Назначить утверждённого кандидата (Айя)
curl -s -X POST http://localhost:8080/candidacy/CANDIDACY-UUID/appoint \
  -H "Authorization: Bearer $QUAZAR_API_KEY" | jq .
```

### Инициативы (`/initiative`)

Граждане предлагают законопроекты (инициативы). Другие граждане голосуют (`For` / `Against`). При наборе **5% голосов «За»** инициатива автоматически переходит в статус **Passed**.

| Эндпоинт | Метод | Права |
|----------|-------|-------|
| `/initiative/propose` | POST | Citizen+ (active) |
| `/initiative/:id/vote` | POST | Citizen+ (active); body: `{"vote":"For"}` или `{"vote":"Against"}` |
| `/initiative/:id` | GET | Публичный |
| `/initiative/list` | GET | Публичный |

События в блокчейне: `LawProposed`, `LawVoteStarted`, `VoteCast`, `LawVoteResult`.

```bash
curl -s -X POST http://localhost:8080/initiative/propose \
  -H "Authorization: Bearer test_citizen_key_2026" \
  -H "Content-Type: application/json" \
  -d '{"title": "Закон о парках", "description": "Создать зелёные зоны"}' | jq .

curl -s -X POST http://localhost:8080/initiative/INITIATIVE-UUID/vote \
  -H "Authorization: Bearer test_citizen_key_2026" \
  -H "Content-Type: application/json" \
  -d '{"vote": "For"}' | jq .

curl -s "http://localhost:8080/initiative/list?status=Proposed" | jq .
```

### Референдумы (`/referendum`)

**Айя** объявляет референдум для голосования по отмене решения. Граждане голосуют за или против.

| Эндпоинт | Метод | Права |
|----------|-------|-------|
| `/referendum/announce` | POST | Aiya / Founder |
| `/referendum/:id/vote` | POST | Citizen+ (active); body: `{"vote":"For"}` или `{"vote":"Against"}` |
| `/referendum/:id` | GET | Публичный |
| `/referendum/list` | GET | Публичный |

События в блокчейне: `ElectionAnnounced`, `VoteCast`.

```bash
curl -s -X POST http://localhost:8080/referendum/announce \
  -H "Authorization: Bearer $QUAZAR_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{"title": "Отмена налога", "description": "Обоснование", "target_decision": "Закон о налогах"}' | jq .

curl -s -X POST http://localhost:8080/referendum/REF-UUID/vote \
  -H "Authorization: Bearer test_citizen_key_2026" \
  -H "Content-Type: application/json" \
  -d '{"vote": "Against"}' | jq .
```

### Республиканский Свод Вознаграждений (`/svod`)

Единый реестр республики (управляет роль **Aiya**). На бирже и в Passport используется **только этот Свод** — отдельного реестра товаров/услуг нет.

**Две части:**
1. **Разработка** (`work_kind=development`) — идеи, темы, креатив (`CREATIVE_CONCEPT`, ставка `idea_submit`, …)
2. **Реализация** (`work_kind=implementation`) — код, правки, поставка, ролики, просмотры (`WEB_DEV`, `video_create`, `video_view`, …)

В каждой части:
- `items` (алиас `services`) — **позиции для биржи** (`code`, `name`, `base_price`, `work_kind`); `POST /exchange/requests` → `svod_code`
- `rates` (алиас `rewards`) — ставки КВАЗИ за действия граждан

`GET /svod` и `GET /svod/rewards` отдают один `title` / `name` = **Республиканский Свод Вознаграждений**, структуру `parts` / `sections`, плоские `items`/`rates` (+ legacy `services`/`rewards`). Фильтр `?work_kind=` сужает обе части. Биржа: `GET /exchange/listings?work_kind=&svod_code=` и `GET /exchange/requests?work_kind=&svod_code=`.

**Passport UX** (`role_view` в `/svod`; кнопка **Фильтр** у баланса, одна кнопка **Заявки**):

| mode | UI | Витрина | Подать заявку (позиции Свода) | `POST /exchange/requests` |
|------|-----|---------|-------------------------------|---------------------------|
| `offers` | **Предложения** | `GET /exchange/listings?work_kind=&svod_code=` | `GET /svod?work_kind=` → `parts.*.items` | `side=sell` |
| `needs` | **Потребность** | `GET /svod?work_kind=` → `parts.*.items` | тот же Свод | `side=buy` |

Без фильтра витрина показывает всё; при подаче параметры (mode / work_kind / позиция) выбираются в форме. Секция **Заявки**: действующие = `GET /exchange/requests`; «Подать» = позиция Свода → количество → `POST /exchange/requests`.

| Эндпоинт | Метод | Права |
|----------|-------|-------|
| `/svod` | GET | API key — единый Свод: `parts`/`sections` + `items`/`rates` (+ `?work_kind=`) |
| `/svod/rewards` | GET | API key — тот же Свод (акцент на `rates`, позиции тоже в `parts`) |
| `/svod/categories` | GET | API key |
| `/svod/service/:code` | GET | API key |
| `/svod/admin/service` | POST | Aiya / Founder (`work_kind` опционально) |
| `/svod/admin/service/:code` | PUT | Aiya / Founder |
| `/svod/admin/service/:code` | DELETE | Aiya / Founder (отключить позицию) |
| `/svod/admin/reward` | POST | Aiya / Founder — обновить ставку (`action`, `reward`, опц. `work_kind`) |
| `/exchange/listings` | GET | API key — лоты mode=`offers`; `?status=` + `?work_kind=` + `?svod_code=` |
| `/exchange/needs` | POST | Citizen+ или Agent (Секретарь) — потребность `{svod_code, quantity[, citizen_id]}`; Агент Биржи проверяет резерв Successful и выставляет лот |
| `/exchange/needs` | GET | свои потребности (Agent/SB — все) |
| `/exchange/requests` | GET | Citizen — свои заявки; SB — очередь; `?work_kind=` + `?svod_code=` |
| `/exchange/requests` | POST | Мэр/Айя (СБ) — `{side, svod_code, quantity}` (путь через СБ) |

```bash
# Единый Республиканский Свод Вознаграждений
curl -s http://localhost:8080/svod \
  -H "Authorization: Bearer $QUAZAR_API_KEY" | jq .

# Только «Реализация»
curl -s "http://localhost:8080/svod?work_kind=implementation" \
  -H "Authorization: Bearer $QUAZAR_API_KEY" | jq .

# Лоты биржи с фильтром work_kind / позиции
curl -s "http://localhost:8080/exchange/listings?work_kind=development" \
  -H "Authorization: Bearer $QUAZAR_API_KEY" | jq .

# Обновить ставку в Своде (Aiya): video_create / video_view
curl -s -X POST http://localhost:8080/svod/admin/reward \
  -H "Authorization: Bearer $QUAZAR_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{"action":"video_create","reward":50}' | jq .

# Добавить позицию Свода (Aiya)
curl -s -X POST http://localhost:8080/svod/admin/service \
  -H "Authorization: Bearer $QUAZAR_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{
    "code": "DESIGN_UI",
    "name": "UI Design",
    "category_code": "IT",
    "base_price": 150,
    "min_quantity": 1,
    "max_quantity": 20,
    "work_kind": "development"
  }' | jq .

# Биржа: заявка на продажу → СБ verify → публичный лот
curl -s -X POST http://localhost:8080/exchange/requests \
  -H "Authorization: Bearer $QUAZAR_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{"side":"sell","svod_code":"WEB_DEV","quantity":2}' | jq .
```

После миграции `004_service_catalog.sql` (внутренняя таблица позиций Свода) доступны seed-данные: категория `IT`, позиция `WEB_DEV` (base_price **100 QZ**). В API/UI это **позиции Свода** (`parts.*.items`), не отдельный реестр.
После миграции `042_reward_svod.sql` — ставки `video_create` (50) и `video_view` (10 за 10 просмотров); env `SVOD_VIDEO_CREATE_REWARD` / `SVOD_VIDEO_VIEW_REWARD`.
После миграции `044_exchange_state_mediated.sql` — биржа через республика/СБ. Канон: `/exchange/requests`, `/listings`, `/deals`, `/balance`. Легаси-пути старого Passport (`/exchange/offers`, `/offer`, `/order`, `/orders`) **удалены**.
После миграции `048_exchange_agent.sql` — встроенная **функция Биржи (Айя)**: `POST /exchange/needs` → проверка резерва Successful (`QZ-1`) → лот `is_state_agent` → `POST /exchange/listings/:id/buy` (эскроу) → подтверждение СБ → списание в резерв; лот остаётся `active`. Потребности государства выставляет Айя. Граждане: витрина/сделка; служебный диалог СБ/Биржа — Мэр/Айя.
После миграции `049_phase_ad_offices_agents.sql` — `node_offices` (Мэр=должность), `algonism_agents` + `agent_messages`; API `/offices/mayor*`, `/city/appoint`, `/agents*`; `POST /exchange/sell-to-state`, `/exchange/reserve/dispose`; treasury = QZ-1.
После миграции `045_service_work_kind.sql` — `work_kind` на позициях Свода и ставках; seed `CREATIVE_CONCEPT` + `idea_submit` (разработка); `WEB_DEV` / `video_*` (реализация); ответы `/svod` и `/svod/rewards` с единым title и `parts`/`sections`; фильтр `?work_kind=` / `?svod_code=` на бирже. UX: `role_view.offers` / `role_view.needs`, позиции из `parts.*.items`.
После миграции `005_candidacies.sql` доступны таблицы `candidacies` и `candidacy_votes`.
После миграции `008_initiatives_referendums.sql` доступны таблицы `initiatives`, `initiative_votes`, `referendums`, `referendum_votes`.

### Чат (`/chat`)

Общий чат узла — per-node SQL (не блокчейн). Сообщения хранятся локально на каждом узле; для синхронизации между узлами нужен отдельный механизм (пока не реализован).

| Эндпоинт | Метод | Права |
|----------|-------|-------|
| `/chat/messages` | GET | API key (Citizen+), не node secret |
| `/chat/send` | POST | API key, только `active` граждане |

Query для списка: `limit` (1–100, по умолчанию 50), `before` (id сообщения для пагинации «старее»).

```bash
# Список последних сообщений
curl -s "http://localhost:8080/chat/messages?limit=20" \
  -H "Authorization: Bearer test_citizen_key_2026" | jq .

# Отправить сообщение
curl -s -X POST http://localhost:8080/chat/send \
  -H "Authorization: Bearer test_citizen_key_2026" \
  -H "Content-Type: application/json" \
  -d '{"content": "Привет, Квазар!"}' | jq .

# Старее указанного сообщения
curl -s "http://localhost:8080/chat/messages?before=MESSAGE-UUID&limit=20" \
  -H "Authorization: Bearer test_citizen_key_2026" | jq .
```

После миграции `007_chat.sql` доступна таблица `chat_messages`.

## Миграции

Схема БД управляется через `migrations/` и применяется при старте (`sqlx::migrate!`).

Ручной запуск (опционально):

```bash
cargo install sqlx-cli --no-default-features --features rustls,postgres
sqlx migrate run
```

## SSH tunnels for mobile

Мобильное приложение может ходить в API через SSH local forward (`-L`), если прямой доступ к `https://api…` недоступен.

- **Хост (VPS):** один раз выполните `sudo bash scripts/setup-ssh-tunnel-quazar.sh` — drop-in для `sshd` (`AllowTcpForwarding`, `GatewayPorts`, keepalive). Переменные `SSH_GATEWAY_PORTS`, `SSH_KEEPALIVE_INTERVAL`, `SSH_KEEPALIVE_COUNT_MAX` читаются скриптом при запуске.
- **Узел Quazar:** в `.env` задайте `SSH_TUNNEL_ENABLED=true` и при необходимости `SSH_TUNNEL_HOST`, `SSH_TUNNEL_PORT`, `SSH_TUNNEL_CLIENT_LOCAL_PORT` (по умолчанию `18443`), `SSH_TUNNEL_REMOTE_API_HOST` / `SSH_TUNNEL_REMOTE_API_PORT` (куда на сервере пробрасывается API, обычно `127.0.0.1:8080`). Перезапустите `quazar-node`.
- **Публичные API** (без Bearer): `GET /api/tunnel/config` — параметры и пример команды `ssh -L …`; `GET /api/tunnel/status` — доступность SSH с узла; `GET /api/tunnel/stats` — агрегированная статистика клиентов; `POST /api/tunnel/connect` и `POST /api/tunnel/heartbeat` — регистрация/пульс клиента (тело JSON, опционально `client_id`).
- **Админ:** `GET /api/tunnel/clients` — список активных клиентов (Bearer: API-ключ Founder/Aiya или `ADMIN_API_KEY`).
- **Nginx:** отдельный `location` не нужен — маршруты под `/api/tunnel/*` попадают под существующий прокси `location ^~ /api/` на backend.

## Тесты

```bash
cargo check
cargo test

# Smoke (PostgreSQL + старт сервера)
# Скрипт сам проверит PostgreSQL и при необходимости запустит:
#   docker-compose up -d postgres
bash scripts/smoke.sh

# Только PostgreSQL (старый Docker):
docker-compose up -d postgres

# P2P ApiResponse (сервер уже запущен)
bash scripts/test_p2p.sh
```

## Ресурсы граждан и доступ квазара

Ресурс (канал, ящик, ключи ИИ) — **общая собственность**; **ключи остаются у гражданина** (зашифрованно в БД). Гражданин предоставляет доступ квазару; Айя использует ресурс, пока паспорт гражданина действующий (Конституция, ст. 26.1; ЭК, гл. 5).

| Эндпоинт | Метод | Права | Назначение |
|----------|-------|-------|------------|
| `/citizen/resources` | POST | гражданин | сохранить ключ в своё хранилище (шифр AES-256-GCM) |
| `/citizen/:id/card` | GET | Айя/Founder или сам гражданин | карточка: квази, паспорт, слоты доступов (секреты не возвращаются) |
| `/citizen/:id/resources` | POST | Айя/Founder или сам гражданин | предоставить слот. **Insert, never replace** тот же vault_slot |
| `/resources/usable` | GET | Айя/Founder | слоты, которыми Айя может пользоваться (квази дателя > 0, status=active) |
| `/resources/:id/health` | POST | Айя/Founder | доступ жив/умер; при смерти пишет дателю |
| `/resources/:id/notified-dead` | POST | Айя/Founder | отметить, что дателя уведомили |
| `/resources/contribute` | POST | гражданин с действующим паспортом | передать ресурс квазару (проверка ключей + реестр) |
| `/resources` | GET | Айя/Founder — все; гражданин — свои | реестр ресурсов (доступность по паспорту) |
| `/resources/:id/key` | GET | Айя/Founder | взять ключ для использования (гейт действующего паспорта) |
| `/resources/:id/grant` | POST | Айя/Founder | выдать доступ гражданину |
| `/citizen/:id/passport/renew` | POST | Айя/Founder/Мэр | продлить паспорт (восстанавливает доступность ресурсов) |

Ключи шифруются мастер-ключом (`QUAZAR_RESOURCE_ENC_KEY`, иначе производный от `QUAZAR_NODE_SECRET`); в реестре — только ссылка, не ключ.

## Мозг Айи: ответы и обучение

Айя отвечает из **базы знаний**; если не знает — использует **внешний мозг** (ресурс ИИ гражданина) и **запоминает** ответ (КВА, гл. 7).

| Эндпоинт | Метод | Права | Назначение |
|----------|-------|-------|------------|
| `/aiya/answer` | POST | гражданин+ | ответ: память → внешний мозг → обучение |
| `/aiya/learn` | POST | Айя/Founder | обучить базу знаний напрямую |

Внешний мозг: `ai_openrouter` (OpenRouter), `ai_ollama` (Ollama); модель — `QUAZAR_AI_MODEL`. Ресурс ИИ доступен только при действующем паспорте гражданина. Наблюдатель ресурсов (`background_resource_watch`) диспетчеризует слежение связному.

## Заявки из почты (распознавание Айей)

Айя распознаёт заявки на гражданство из входящих писем (`application_intake.rs`, Rust — навык мозга):
- классификация: заявка (маркер «заявка»/«application» в теме/теле) vs вопрос;
- извлечение полей `Имя/Login`, `Email/Почта`, `Вклад/Причина` (email — из тела или заголовка From);
- распознанная заявка → очередь `email_applications` (source=email) + событие `CitizenRequested`;
- прочая почта — ответ мозга (память → внешний мозг → обучение).

| Эндпоинт | Метод | Права |
|----------|-------|-------|
| `/applications/email` | GET | Айя/Основатель — список распознанных заявок |
| `/applications/email/parse` | POST | Айя/Основатель — распознать письмо (subject/body/from) |
| `/applications/email/:id/process` | POST | Айя/Основатель — заявка → **Кандидат** (не гражданин) |
| `/citizen/:id/verify-usefulness` | POST | Айя/Основатель — проверка полезности → гражданство |

**Гражданство — только за полезность (ст. 18–19).** Подача заявки даёт статус **Кандидат**, не гражданина. Гражданство даруется после **полезности** — продвижения информации о Квазаре: **комментарий или лайк на YouTube**, которые Айя должна **увидеть**. Навык `verify_usefulness` (тип `youtube_comment`/`youtube_like` + идентификатор) → Citizen (active, **без паспорта**; паспорт — после верификации личности). Айя автономно видит комментарии YouTube (`process_youtube_usefulness` в цикле наблюдателя), сопоставляет авторов с Кандидатами и дарует гражданство. Грант и полезность фиксируются on-chain, опыт — в память.

Почтовый цикл (`process_mail_replies`) сначала распознаёт заявку, иначе отвечает на вопрос. Связной (Python) доставляет сырое письмо; для парсинга тела нужен body в `mail-inbox` (доработка связного).

## Общение с гражданами (все каналы)

Айя общается с гражданином **по тому же каналу, по которому обратился гражданин** (`communication.rs`): почта → почта, чат сайта/приложения → чат, комментарии YouTube → комментарии YouTube.

| Эндпоинт | Метод | Права | Назначение |
|----------|-------|-------|------------|
| `/communicate/respond` | POST | Айя | ответ гражданину через исходный канал (мозг → канал) |
| `/communicate/notify` | POST | Айя | уведомление (последний канал, если не указан) |
| `/communicate/channel/:citizen_id` | GET | Айя | активный канал гражданина |

Каналы: `chat` (сайт/приложение, системный бот в чате), `email` (SMTP), `youtube` (ответ связного на комментарий). Активный канал хранится в `citizen_channels` (миграция 072); исход ответа — мозг (память → внешний мозг → обучение), опыт общения записывается в память.

## Управление (соответствие Конституции)

| Эндпоинт | Метод | Права | Статья |
|----------|-------|-------|--------|
| `/governance/veto` | POST | Основатель | 27.3 — вето до 2036 |
| `/governance/confirm` | POST | узел (node secret) | 13.2 — подтверждение изменения |
| `/governance/consensus/:change_id` | GET | аутент. | 13.2 — статус консенсуса ≥51% узлов |
| `/governance/adopt-law` | POST | Айя/Основатель | 6.3 — публикация закона (вето + консенсус) |
| `/governance/mobilization` | POST/GET | Айя (POST) | 24 — состояние обороны |
| `/governance/inactive` | GET | Айя/Основатель | 15.2 — пассивные >6 мес. |

Активность граждан фиксируется в auth-middleware (`last_activity_at`). Закон публикуется в реестр (событие `LawAdded`) только при отсутствии вето Основателя и консенсусе ≥51% живых узлов.

## Канон: источники и синхронизация

Единый источник истины:
- **Законы** (Конституция, кодексы, Свод): `quazar-vs/quazar-law` — сабмодуль `constitution/`. Узел загружает их в кэш (`/algonism/documents`, `/law/:filename`).
- **ДНК** (ALGONISM, DNA_ALGONISM, REFLEXES): `quazar-vs/algonism-core`.

Зеркала в этом репозитории (`CONSTITUTION_QUAZAR.md`, `site/CONSTITUTION_QUAZAR.md`, `docs/algonism/*.md`, встроенный блок `constitutionSource` в `site/index.html`) **генерируются** и не редактируются вручную:

```bash
scripts/sync-canon.sh          # обновить зеркала из источников
scripts/sync-canon.sh --check  # проверить дрейф (exit 1 при расхождении)
```

Правки канона вносятся в `quazar-law` / `algonism-core`, затем `sync-canon.sh` обновляет зеркала. CI проверяет дрейф на каждый push.

## CI

GitHub Actions: проверка дрейфа канона (`sync-canon.sh --check`), `cargo check`, `cargo test`, сборка и `scripts/smoke.sh` с PostgreSQL service.
