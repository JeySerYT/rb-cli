# Релей телеметрии rb-tui

Cloudflare Worker принимает `POST` от `rb-tui`, проверяет пакет и вызывает
`repository_dispatch` в репозитории. Дальше
[`.github/workflows/telemetry.yml`](../../.github/workflows/telemetry.yml)
складывает события в Gist. Клиент не хранит токенов GitHub.

## Что делает воркер

- `POST /` с телом `{"install": "<hex>", "events": [...]}` - принимает до
  200 событий и до 64 КБ, отбрасывает события без `kind`.
- `GET /health` - `{"ok": true}` для проверки после деплоя.
- `OPTIONS /` - CORS-предзапрос.
- Ошибка GitHub возвращается как `502` без токена в тексте.

Поля событий чистятся в `tools/telemetry_receiver.py`: воркер только не даёт
гонять мусор в GitHub и раздувать пакет.

## Деплой

Нужен аккаунт Cloudflare (бесплатного плана хватает).

```bash
cd tools/telemetry-worker
npx wrangler@4 login
npx wrangler@4 secret put GH_TOKEN   # PAT с правом repo
npx wrangler@4 deploy
```

`GH_REPO` задан в `wrangler.toml`. Если репозиторий другой, поменяй его там
или задай секретом:

```bash
npx wrangler@4 secret put GH_REPO
```

После деплоя wrangler печатает адрес вида
`https://rb-tui-telemetry.<account>.workers.dev`. Его нужно прописать как
`telemetry_endpoint` по умолчанию в `rb_tui/settings.py`, иначе клиенты
продолжат копить очередь локально.

Проверка:

```bash
curl https://rb-tui-telemetry.<account>.workers.dev/health
curl -X POST https://rb-tui-telemetry.<account>.workers.dev/ \
  -H 'Content-Type: application/json' \
  -d '{"install":"0123456789abcdef","events":[{"kind":"cli","command":"sync"}]}'
```

## Тесты

```bash
cd tools/telemetry-worker
npm test
```

Тесты не ходят в сеть: `fetch` подменяется заглушкой.

## Защита

Публичный релей может спамить `repository_dispatch`. Базовые меры уже есть:
лимит размера, лимит событий, проверка `install`, отсутствие токена в ответах.
Если начнётся спам, включи Cloudflare Rate Limiting для `POST /` или WAF-правило
по частоте запросов с одного IP.
