<p align="center">
  <img src="assets/banner.svg" alt="rb-tui: сверка конфига, замеры TTFT/TPS и локальный дашборд для каталога моделей ReformBoss" width="100%">
</p>

[![tests](https://github.com/JeySerYT/rb-cli/actions/workflows/tests.yml/badge.svg)](https://github.com/JeySerYT/rb-cli/actions/workflows/tests.yml)
[![release](https://img.shields.io/github/v/release/JeySerYT/rb-cli?include_prereleases&label=release)](https://github.com/JeySerYT/rb-cli/releases)

CLI и локальный дашборд для каталога моделей ReformBoss: сверка конфига,
замеры TTFT/TPS, алерты и экспорт в OpenCode, Claude Code и Codex.

**Русский** | [English](README.en.md)

- Автообновление каталога: сверка с конфигом, добавление новых моделей, удаление пропавших.
- Замер TTFT, TPS и health score для каждой модели.
- Работает с OpenCode, Claude Code, Cursor, Cline, Roo Code, Codex, Continue, aider.
- Desktop-уведомления, Slack, Discord, generic webhook.
- Локальный дашборд: поиск, фильтры, спарклайны, экспорт в CSV/JSON/HTML.

## Установка

**Linux и macOS:**

```bash
curl -fsSL https://raw.githubusercontent.com/JeySerYT/rb-cli/main/install.sh | sh
```

**Windows (PowerShell):**

```powershell
irm https://raw.githubusercontent.com/JeySerYT/rb-cli/main/install.ps1 | iex
```

Архивы под все платформы – на странице [Releases](https://github.com/JeySerYT/rb-cli/releases).

## Быстрый старт

```bash
rb-tui setup           # ключ + конфиги агентов за один шаг
rb-tui                 # интерактивный режим
rb-tui test            # проверить модели
rb-tui stats top 10    # топ по TTFT
rb-tui serve           # дашборд на http://127.0.0.1:9090
rb-tui serve stop      # и остановить его без поиска окна
```

Полный список команд: `rb-tui --help`. Разбор основных сценариев – [docs/guide.md](docs/guide.md).

## Телеметрия

По умолчанию ничего не отправляется: адрес приёмника пуст, а очередь лежит
локально в `CACHE/telemetry.jsonl`. В ней только версия, ОС, имя команды или
модели и числа замеров – без ключей, адресов шлюза и путей к файлам.

```bash
rb-tui config telemetry-dump                     # посмотреть очередь
rb-tui config settings telemetry_enabled=false   # выключить
```

Ещё три способа: `RB_TUI_TELEMETRY=0`, флаг `--no-telemetry` у любой команды и
пустой `telemetry_endpoint`. Отправка включается только когда адрес задан
вручную; свой приёмник на GitHub Actions + Gist – в
[docs/guide.md](docs/guide.md#телеметрия).

## Лицензия

MIT – [LICENSE](LICENSE).