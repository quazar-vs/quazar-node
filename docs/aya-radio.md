# eSIM Айи — идентификация, не радио

Айя уже в интернете (VPS). eSIM на отдельном телефоне — **только идентификация** и открытие интернет-возможностей: аккаунт Telegram (вход номером eSIM), бот канала (@BotFather), канал.

Не используем:

- голосовую связь / «радио»
- SMS-шлюз
- звонки (`termux-telephony-call`)
- Termux-модем и хаб `127.0.0.1:8765`

Хабы `quazar-aya-radio`, nginx `/aya-radio/`, SMS-команды связного сняты.

Telegram-контур (бот + канал, `svyaznoy/telegram.env`) остаётся. См. секцию Telegram в `docs/algonism-svyaznoy.md`.
