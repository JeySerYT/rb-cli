<p align="center">
  <img src="assets/banner.svg" alt="rb-tui: сверка конфига, замеры TTFT/TPS и локальный дашборд для каталога моделей ReformBoss" width="100%">
</p>

[![tests](https://github.com/JeySerYT/rb-tui/actions/workflows/tests.yml/badge.svg)](https://github.com/JeySerYT/rb-tui/actions/workflows/tests.yml)
[![release](https://img.shields.io/github/v/release/JeySerYT/rb-tui?include_prereleases&label=release)](https://github.com/JeySerYT/rb-tui/releases)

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
curl -fsSL https://raw.githubusercontent.com/JeySerYT/rb-tui/main/install.sh | sh
```

**Windows (PowerShell):**

```powershell
irm https://raw.githubusercontent.com/JeySerYT/rb-tui/main/install.ps1 | iex
```

Архивы под все платформы – на странице [Releases](https://github.com/JeySerYT/rb-tui/releases).

## Быстрый старт

```bash
rb-tui --setup         # ключ + конфиги агентов за один шаг
rb-tui                 # интерактивный режим
rb-tui --test          # проверить модели
rb-tui --top 10        # топ по TTFT
rb-tui --serve         # дашборд на http://127.0.0.1:9090
```

Полный список команд: `rb-tui --help`. Разбор основных сценариев – [docs/guide.md](docs/guide.md).

## Лицензия

MIT – [LICENSE](LICENSE).