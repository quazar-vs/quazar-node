# Документы на сайте (знакомство без private GitHub)

Гость читает **действующие** тексты с узла, не из закрытых репозиториев.

| Что | URL |
|-----|-----|
| Каталог | `GET /algonism/documents` |
| Тело документа | `GET /algonism/documents/:id` (`constitution`, `dna`, `ek`, …) |
| Совместимость | `GET /law/:filename` |
| Страница документов | https://quazar.website/documents.html |
| Алгонизм (индексируемая страница) | https://quazar.website/algonism.html |
| Sitemap | https://quazar.website/sitemap.xml |

Индексация: канон только `https://quazar.website/algonism.html`. HTTP `:80` обязан 301 на HTTPS для всех URI (кроме ACME). `/algonism` → `.html`. API `/algonism/*` и `/law/*` — `X-Robots-Tag: noindex`. Главная не дублирует полный текст заключения.

Узел подтягивает эталон с GitHub (`GITHUB_TOKEN`) в кэш; сайт ходит только на узел.
