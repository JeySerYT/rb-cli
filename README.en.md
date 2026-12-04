<p align="center">
  <img src="assets/banner.svg" alt="rb-tui: config sync, TTFT/TPS benchmarks and a local dashboard for the ReformBoss model catalog" width="100%">
</p>

[![tests](https://github.com/JeySerYT/rb-cli/actions/workflows/tests.yml/badge.svg)](https://github.com/JeySerYT/rb-cli/actions/workflows/tests.yml)
[![release](https://img.shields.io/github/v/release/JeySerYT/rb-cli?include_prereleases&label=release)](https://github.com/JeySerYT/rb-cli/releases)

CLI and local dashboard for the ReformBoss model catalog: config sync,
TTFT/TPS benchmarks, alerts, and export to OpenCode, Claude Code, and Codex.

[Русский](README.md) | **English**

- Auto-updates the catalog against your config: adds new models, removes stale ones.
- Measures TTFT, TPS, and health score for every model.
- Works with OpenCode, Claude Code, Cursor, Cline, Roo Code, Codex, Continue, aider.
- Desktop notifications, Slack, Discord, generic webhook.
- Local dashboard with search, filters, sparklines, CSV/JSON/HTML export.

## Install

**Linux and macOS:**

```bash
curl -fsSL https://raw.githubusercontent.com/JeySerYT/rb-cli/main/install.sh | sh
```

**Windows (PowerShell):**

```powershell
irm https://raw.githubusercontent.com/JeySerYT/rb-cli/main/install.ps1 | iex
```

Archives for all platforms are on the [Releases](https://github.com/JeySerYT/rb-cli/releases) page.

## Quick start

```bash
rb-tui setup           # API key + agent configs in one step
rb-tui                 # interactive mode
rb-tui test            # probe models
rb-tui stats top 10    # top by TTFT
rb-tui serve           # dashboard at http://127.0.0.1:9090
rb-tui serve stop      # and stop it without hunting for the window
```

Full command list: `rb-tui --help`. Common scenarios: [docs/guide.en.md](docs/guide.en.md).

## Telemetry

Nothing is sent by default: the receiver URL is empty and the queue stays local
in `CACHE/telemetry.jsonl`. It holds the version, OS, command or model name and
measured numbers - no keys, no gateway URLs, no file paths.

```bash
rb-tui config telemetry-dump                     # inspect the queue
rb-tui config settings telemetry_enabled=false   # turn it off
```

Three more switches: `RB_TUI_TELEMETRY=0`, the `--no-telemetry` flag on any
command, and an empty `telemetry_endpoint`. Sending only happens once you set
the URL yourself; a GitHub Actions + Gist receiver is described in
[docs/guide.en.md](docs/guide.en.md#telemetry).

## License

MIT – [LICENSE](LICENSE).