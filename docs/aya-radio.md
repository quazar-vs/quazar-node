# Радио Айи (eSIM на телефоне, мозг на VPS)

Канон: **eSIM нельзя поставить на VPS.** Телефон Айи = радио; узел = мозг.

```
Android (eSIM, Termux)  --HTTPS /aya-radio/-->  nginx :443  -->  127.0.0.1:8765 hub.py
                                                          -->  svyaznoy/radio/{heartbeat,inbox,outbox}
Секретарь  →  algonism-svyaznoy --cmd radio-status|sms-inbox|sms-send
```

Токен `RADIO_TOKEN` только в `/var/lib/quazar/svyaznoy/radio.env` (VPS, chmod 600) и в `~/radio.env` на телефоне. Не в git, не в `.env` узла, не в чат.

## Завести телефон

1. Отдельный Android **24/7** (не тот, с которого пишете как человек). eSIM / симкарта Айи.
2. Termux + **Termux:API** + **Termux:Boot**.
3. Telegram-аккаунт Айи входить **номером этой eSIM**. Бот канала (@BotFather, `telegram.env`) — **отдельно**, это не радио.
4. Скопировать `scripts/aya-radio/termux-agent.sh` на телефон. В `~/radio.env`: `RADIO_TOKEN=…` (тот же, что на VPS) и `RADIO_URL=https://quazar.website/aya-radio`. `chmod 600 ~/radio.env`.
5. Termux:Boot: запуск `termux-agent.sh`. Разрешения SMS / телефон.
6. На VPS: `systemctl enable --now quazar-aya-radio`. Проверка: `algonism-svyaznoy --cmd radio-status` (без телефона `online: false`, не падает).

## HTTP (только HTTPS quazar.website)

Хабы слушает `127.0.0.1:8765`. Nginx `location ^~ /aya-radio/` **только** в server `:443` `quazar.website` (как `hermes-gateway.conf`). На `:80` и на IP **не** публиковать. `Authorization` прокидывается.

GET `/status`, `/jobs` (и с префиксом `/aya-radio/…`).  
POST `/heartbeat`, `/inbox`, `/jobs/ack`. Без токена → 401.

Мутации: заголовок `Sec-Fetch-Site` не `same-origin`/`none` → 403; нет заголовка — ок. Origin с Host не сверяется.

## Связной

- `radio-status` — heartbeat.json, онлайн если свежий
- `sms-inbox` — входящие из `radio/inbox`
- `sms-send --channel <номер> --text "…"` — JSON в `radio/outbox`; телефон шлёт SMS и ack
