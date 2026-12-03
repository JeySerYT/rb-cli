<p align="center">
  <img src="assets/logo.svg" width="88" alt="ReformBoss Catalog">
</p>

# ReformBoss Catalog

[![tests](https://github.com/JeySerYT/rb-tui/actions/workflows/tests.yml/badge.svg)](https://github.com/JeySerYT/rb-tui/actions/workflows/tests.yml)
[![release](https://img.shields.io/github/v/release/JeySerYT/rb-tui?include_prereleases&label=release)](https://github.com/JeySerYT/rb-tui/releases)
[![python](https://img.shields.io/badge/python-3.10%2B-blue)](pyproject.toml)
[![license](https://img.shields.io/github/license/JeySerYT/rb-tui)](LICENSE)

CLI and local dashboard for the ReformBoss model catalog.

`rb-tui` reconciles the ReformBoss model catalog with `opencode.json`, carefully checks
model availability, collects TTFT/TTS/TPS, highlights anomalies, and delivers all
of it in the terminal and in a local web dashboard. It runs as a standalone binary
on Linux, macOS, and Windows — no Python needed.

## Contents

- [Features](#features)
- [Installation](#installation)
- [Quick start](#quick-start)
- [Commands](#commands)
- [Configuration](#configuration)
- [Dashboard](#dashboard)
- [Careful testing](#careful-testing)
- [Bug reports](#bug-reports)
- [Updating](#updating)
- [Development](#development)
- [License](#license)

## Features

- Reconcile the catalog with the config and safely edit `providers.reformboss.models`.
- Read the catalog from the local iishko-ide cache - no API key or network needed,
  and no catalog requests that the gateway may treat as probing.
- Export the catalog as ready-to-paste config fragments for OpenCode, Claude Code,
  Codex CLI, Cursor, Cline, Roo Code, Kilo Code, Continue, and aider.
- Checks with a budget, rotation, and cooldown — no mass API polling.
- TTFT, TTS, TPS, success rate, health score, and history in JSONL.
- Anomalies: latency spikes, TPS drops, and `system_fingerprint` changes.
- Desktop notifications and summaries to Slack, Discord, or a generic webhook.
- Local dashboard with search, filters, a model card, and export.
- Standalone binaries and self-updating from GitHub Releases.
- Crash report with a ready-to-fill Issue form — no token baked into the binary.

## Installation

### One command

**Linux and macOS:**

```bash
curl -fsSL https://raw.githubusercontent.com/JeySerYT/rb-tui/main/install.sh | sh
```

**Windows (PowerShell):**

```powershell
irm https://raw.githubusercontent.com/JeySerYT/rb-tui/main/install.ps1 | iex
```

The installers download the binary, verify sha256 (`sha256sum` or
`shasum -a 256`), and add it to `PATH`. The directory can be overridden with
`RB_TUI_INSTALL_DIR`, the version with `RB_TUI_VERSION`, and the repository with
`RB_TUI_REPO`. Set `RB_TUI_SETUP=1` to run `rb-tui --setup` right after
installation, so the key and agent configs are in place in one command.

### Manually

Download the archive for your system from the
[Releases](https://github.com/JeySerYT/rb-tui/releases) page:

| Platform | Archive |
|---|---|
| Linux x86_64 | `rb-tui-linux-x86_64.tar.gz` |
| Linux ARM64 | `rb-tui-linux-arm64.tar.gz` |
| macOS Apple Silicon | `rb-tui-darwin-arm64.tar.gz` |
| macOS Intel | `rb-tui-darwin-x86_64.tar.gz` |
| Windows x86_64 | `rb-tui-windows-x86_64.zip` |

Windows on ARM64 uses `windows-x86_64.zip` via x64 emulation.
Extract it and place `rb-tui` (or `rb-tui.exe`) in a directory on `PATH`.

macOS archives can appear a little later than the Linux and Windows ones: the
hosted macOS runner is sometimes not assigned for a while. If the Apple Silicon
archive is missing from a release, `install.sh` falls back to the Intel build,
which runs under Rosetta (`softwareupdate --install-rosetta` if it is not
installed yet).

### From source

```bash
git clone https://github.com/JeySerYT/rb-tui
cd rb-tui
pip install -e .
```

> [!NOTE]
> The binaries are not signed. Windows may show SmartScreen — "More info" →
> "Run anyway"; the installer removes the Mark-of-the-Web itself.
> A macOS archive downloaded manually gets quarantined:
> `xattr -d com.apple.quarantine ./rb-tui`. Installing via `curl | sh`
> and `irm | iex` does not set a quarantine.

## Quick start

```bash
rb-tui --setup         # one step: key + configs for the agents you have
rb-tui                 # interactive mode
rb-tui --report        # what's in the catalog and config
rb-tui --test          # check a batch of models
rb-tui --top 10        # top by TTFT
rb-tui --serve         # dashboard at http://127.0.0.1:9090
rb-tui --source ide --catalog-json            # catalog from the iishko-ide cache
rb-tui --source ide --export-agent all --export-path ./agent-configs
```

### Zero-config setup

`rb-tui --setup` does the whole routine for a new user: it takes the key, checks
it against the gateway, and writes the `reformboss` provider into the agents
installed on the machine. Then `rb-tui` itself works without env variables.

```bash
rb-tui --setup                  # asks for the key only if it is not found
rb-tui --setup --agent all      # every supported agent
rb-tui --setup --dry-run        # show the plan, write nothing
rb-tui --doctor                 # verify key, catalog, and agent configs
```

The key is taken from `--key`, then the OpenCode config, then
`REFORMBOSS_API_KEY` / `IISHKO_API_KEY` / `REFORMBOSS_DIRECT_API_KEY`, then the
key saved by an earlier `--setup`, and only after that it asks for input. The
key is stored in the rb-tui cache (`%LOCALAPPDATA%\rb-tui\key.txt` on Windows,
`~/.config/reformboss-tui/key.txt` elsewhere) with `0600` where the OS allows it.

Edits are never blind: the provider is inserted into the existing
JSON/JSONC/TOML, a `<file>.bak-<timestamp>` copy is made, and the result is
parsed again before saving. If parsing fails, the file is left untouched.

| Agent | What `--setup` writes |
|---|---|
| OpenCode | `provider.reformboss` in the global config; stale `model` / `small_model` are repointed to a live model |
| Claude Code | `env` in `~/.claude/settings.json` |
| Codex CLI | `~/.codex/config.toml`, created or with the provider tables appended |
| Continue | `~/.continue/config.yaml` when missing, otherwise a snippet |
| aider | `~/.aider.conf.yml` when missing, otherwise a snippet |
| Cline / Roo / Kilo / Cursor | a ready snippet in the rb-tui cache plus a short instruction |

> [!NOTE]
> The gateway is OpenAI-compatible. Claude Code needs an Anthropic-compatible
> endpoint, so point it at a proxy such as `claude-code-router`; `--setup` still
> records the values in `~/.claude/settings.json`.

### Interactive mode

`rb-tui` with no arguments opens the main screen: catalog/config reconciliation,
a status line (health, stable/unstable/dead, number of checks), and a grouped menu:

- **Catalog** — add new models, remove missing ones, availability test, summary to the log;
- **Metrics** — summary with a top list, anomalies, trend, and model card;
- **Tools** — config check, diff, tags, filter, update, notifications;
- **q** — quit.

The screen is cleared and redrawn after every action, and the result waits for Enter; `q` quits, `Ctrl+C` and `EOF` end the session.

## Commands

Full list: `rb-tui --help`.

### Catalog and config

| Command | What it does |
|---|---|
| `rb-tui --sync` | Reconcile the catalog, update the config, and check a batch |
| `rb-tui --daemon --every 300` | Background agent: reconcile the catalog and probe one model every 5 minutes |
| `rb-tui --schedule install` | Autostart the agent at login (Windows `Run` key, Linux systemd user service, macOS launchd) |
| `rb-tui --schedule status` | Check whether the agent is installed |
| `rb-tui --schedule remove` | Remove the agent from autostart |
| `rb-tui --report` | Catalog report |
| `rb-tui --diff` | Diff the config against the latest backup |
| `rb-tui --config-check` | Check JSONC, key, permissions, baseURL, and catalog |
| `rb-tui --config <PATH>` | Specify the config manually |
| `rb-tui --prune-backups [N]` | Delete backups older than N days |

### Setup and diagnostics

| Command | What it does |
|---|---|
| `rb-tui --setup` | Key plus agent configs in one step (asks for the key if needed) |
| `rb-tui --key <KEY>` | API key for any command (overrides the config) |
| `rb-tui --agent <TARGET\|all>` | Limit `--setup` to specific agents (repeatable) |
| `rb-tui --dry-run` | Show the `--setup` plan without writing files |
| `rb-tui --doctor` | Check the key, catalog, and agent configs |

### Catalog sources and other agents

| Command | What it does |
|---|---|
| `rb-tui --source auto\|api\|ide` | Catalog source: `auto` (IDE cache first, then API), `ide`, `api` (default `auto`) |
| `rb-tui --ide-cache <PATH>` | `models-cache.json` of iishko-ide (or a saved `GET /v1/models` dump) |
| `rb-tui --catalog-json [PATH]` | Catalog with metadata as JSON (stdout without a path) |
| `rb-tui --list-agents` | Export targets and their destinations |
| `rb-tui --export-agent <TARGET\|all>` | Config fragment for one agent or all of them |
| `rb-tui --export-path <PATH>` | Where to write the fragment (stdout without a path; for `all` a directory) |
| `rb-tui --export-model <MODEL>` | Primary model for the fragment (default: first in the catalog) |
| `rb-tui --api-key <KEY>` | Key to embed in the fragment (default: `${REFORMBOSS_API_KEY}` placeholder) |

Export targets:

| Target | Destination |
|---|---|
| `opencode` | `providers.reformboss` block of `opencode.json` / `opencode.jsonc` |
| `claude` | `env` block of `~/.claude/settings.json` |
| `codex` | `~/.codex/config.toml` |
| `continue` | `models` list of `~/.continue/config.yaml` |
| `cline` / `roo` / `kilo` | "OpenAI Compatible" profile values (settings live in VS Code storage, so copy the fields) |
| `cursor` | Values for Cursor → Settings → Models (Cursor has no config file) |
| `aider` | `.aider.conf.yml` |
| `openai` | Reference JSON for any other OpenAI-compatible agent |

### Checks and metrics

| Command | What it does |
|---|---|
| `rb-tui --test` | Check a batch of models |
| `rb-tui --probe-model <model>` | Probe a single model |
| `rb-tui --probe-budget N` | Batch size per run (default 50; `0` skips probes) |
| `rb-tui --probe-reset` | Clear the pause after a protection trip |
| `rb-tui --daemon --every SEC` | Background agent; one probe per cycle (`--once` for one cycle) |
| `rb-tui --bench <model>` | Benchmark on 3 tasks |
| `rb-tui --compare <A> <B>` | A/B comparison of models |
| `rb-tui --speed <model>` | Measure tokens/s |

### Analytics

| Command | What it does |
|---|---|
| `rb-tui --top [N]` | Top models; `--sort ttft\|tps\|rate\|combined` |
| `rb-tui --stats` | Summary: statuses and health score |
| `rb-tui --trend <model>` | TTFT/TTS/TPS sparklines |
| `rb-tui --history <model>` | ASCII chart of TTFT |
| `rb-tui --info <model>` | Metrics, fingerprint, last error |
| `rb-tui --anomalies` | Anomalies and fingerprint changes |
| `rb-tui --lifetime` | When a model appeared |
| `rb-tui --fuzzy <query>` | Find and recommend a model |
| `rb-tui --filter <tag>` | Filter by tag |
| `rb-tui --tag <model> <tag>` | Set a tag |
| `rb-tui --group-by-owner` | Group by `owned_by` |
| `rb-tui --prune-metrics [N]` | Delete history older than N days |

### Dashboard and monitoring

| Command | What it does |
|---|---|
| `rb-tui --serve` | Dashboard at `127.0.0.1:9090` |
| `rb-tui --serve-host <host>` | Different address (non-loopback — no authorization) |
| `rb-tui --watch` | Watch every 5 minutes |
| `rb-tui --watch-interval SEC` | Different interval |
| `rb-tui --watch-runs N` | Limit the number of runs |

### Export and notifications

| Command | What it does |
|---|---|
| `rb-tui --json [path]` | Metrics to JSON |
| `rb-tui --export-html [path]` | HTML report |
| `rb-tui --export-csv [path]` | CSV |
| `rb-tui --webhook <URL>` | Summary to Slack, Discord, or generic |
| `rb-tui --test-notify` | Test desktop notifications |

### Maintenance

| Command | What it does |
|---|---|
| `rb-tui --diag` | Diagnostics for a bug report |
| `rb-tui --debug-log [N]` | Show the debug folder and the last N records |
| `rb-tui --debug-clear` | Clear the debug logs |
| `rb-tui --report-bug [FILE]` | Open an Issue with the saved report |
| `rb-tui --update-check` | Check for a new version |
| `rb-tui --update` | Update the binary |
| `rb-tui --uninstall` | Remove the cache, key, and binary |
| `rb-tui --version` | Version |

### Background agent and debugging

`--schedule install` registers a hidden agent that runs `--daemon --every 300 --probe-budget 1`
at login. Each cycle re-reads the catalog, edits the config only when the model set
changed, and probes one least-recently-checked model, so the whole catalog is covered
in a day.

Every unexpected error, failed probe, and agent cycle is written to the debug folder
(`%LOCALAPPDATA%\rb-tui\debug` on Windows, `~/.cache/...` elsewhere) as JSON Lines plus
full traceback files. Secrets are redacted.

```bash
rb-tui --debug-log 80     # folder, size, last records
rb-tui --debug-clear      # wipe the logs
```

While debugging, limits are deliberately soft: `REFORMBOSS_PROBE_BUDGET` (default 50),
`REFORMBOSS_PROBE_DELAY` (default 1 s), `REFORMBOSS_COOLDOWN` (default 15 min), and
`REFORMBOSS_DAILY_BUDGET` (default `0`, unlimited).

## Configuration

rb-tui looks for the global OpenCode config the same way OpenCode itself does.

| OS | Config directories | rb-tui cache |
|---|---|---|
| Linux | `$XDG_CONFIG_HOME/opencode`, `~/.config/opencode`, `/etc/opencode` | `~/.config/reformboss-tui` |
| macOS | `~/Library/Application Support/opencode`, `~/.config/opencode`, `/Library/Application Support/opencode` | `~/.config/reformboss-tui` |
| Windows | `%APPDATA%\opencode`, `~/.config/opencode`, `%ProgramData%\opencode` | `%LOCALAPPDATA%\rb-tui` |

The directory is checked for `opencode.jsonc` and `opencode.json` (`.jsonc` takes priority).
If `reformboss` is present only in the other file in the list, that one wins.
Override: `--config <path>`, `RB_TUI_CONFIG`, or `OPENCODE_CONFIG_DIR`.

### Catalog without the API

iishko-ide stores the last successful gateway catalog locally. rb-tui can read
that cache instead of calling `GET /v1/models`, so browsing and exporting the
catalog needs neither an API key nor network access:

```bash
rb-tui --source ide --report
rb-tui --source ide --catalog-json catalog.json
```

| OS | Default cache |
|---|---|
| Windows | `%USERPROFILE%\.iishko-ide\userdata\iishko\models-cache.json` |
| Linux / macOS | `~/.iishko-ide/userdata/iishko/models-cache.json` |

The base directory is `$IISHKO_HOME` when set; the IDE uses the `dev` profile
directory instead of `userdata` when it runs against a dev server, and rb-tui
picks the newest of the two. Override the file with `--ide-cache <PATH>` or
`RB_TUI_IDE_CACHE`.

The cache holds only the model list; it is read-only for rb-tui. Device tokens,
`device.json`, and `account.json` are never opened, and no credentials are copied
or extracted - the gateway restrictions stay intact. The report shows the cache
path and its age; if the list looks stale, open iishko-ide once to refresh it.
If the cache is missing, `--source auto` falls back to the API when a key is
available, while `--source ide` fails with the list of paths it checked.

### Exporting the catalog to other agents

```bash
rb-tui --source ide --export-agent opencode
rb-tui --source ide --export-agent codex --export-model deepseek-v4.1-flash
rb-tui --source ide --export-agent all --export-path ./agent-configs
```

`--export-agent all --export-path <DIR>` writes one `reformboss.<target>.<ext>`
file per agent. Without `--export-path` the fragment goes to stdout, so it can be
piped or reviewed first. rb-tui never edits another agent's config in place:
Cline/Roo/Kilo keep their state in VS Code storage, Cursor has no config file,
and the remaining configs are better reviewed before merging.

Codex reads the key from `REFORMBOSS_API_KEY`; other fragments keep the
`${REFORMBOSS_API_KEY}` placeholder unless `--api-key` is passed.
### Environment variables

| Variable | Meaning |
|---|---|
| `RB_TUI_CONFIG` | Path to the OpenCode config |
| `RB_TUI_IDE_CACHE` | Path to the iishko-ide `models-cache.json` or a saved catalog dump |
| `IISHKO_HOME` | iishko-ide data directory (default `~/.iishko-ide`) |
| `REFORMBOSS_API_KEY` | API key if the config uses `{env:REFORMBOSS_API_KEY}` or if no config is present |
| `REFORMBOSS_API_BASE_URL` | API base URL override |
| `RB_TUI_REPO` | Update repository, defaults to `JeySerYT/rb-tui` |
| `RB_TUI_UPDATE_TTL` | Update check interval, seconds (`0` — every run) |
| `RB_TUI_NO_UPDATE_CHECK` | `1` — don't check for updates |
| `RB_TUI_NO_CRASH_HOOK` | `1` — disable crash interception |
| `RB_TUI_NO_REPORT_PROMPT` | `1` — don't prompt, just print the link |
| `REFORMBOSS_PROBE_BUDGET` | Models per run |
| `REFORMBOSS_PROBE_DELAY` | Delay between requests, seconds |
| `REFORMBOSS_DAILY_BUDGET` | Daily probe limit |
| `REFORMBOSS_COOLDOWN` | Pause after a protection trip, seconds |

### Metrics history

- `metrics-history.jsonl` — full history, one JSON record per line;
- `metrics-history.json` — the last 200 probes per model for fast queries;
- cache directory — in the table above.

## Dashboard

`rb-tui --serve` starts a local panel. It has search, filters by status,
provider, and tag, sorting, auto-refresh every 30 seconds, and a model card
with sparklines and recent probes. Export: `/export.csv`,
`/export.json`. Endpoints: `/health`, `/api/view`, `/api/metrics`,
`/api/model/<id>`.

## Careful testing

The ReformBoss API treats mass polling as suspicious, so rb-tui:

- checks only models from the live catalog;
- takes a batch of 50 models (`--probe-budget`) in rotation;
- keeps a 1-second pause + random jitter (`REFORMBOSS_PROBE_DELAY`);
- has no daily request limit by default while debugging
  (`REFORMBOSS_DAILY_BUDGET`, `0` means unlimited);
- stops and pauses for 15 minutes on the first protection detection
  (`REFORMBOSS_COOLDOWN`); already collected results are kept, and untested
  models are not marked dead;
- the background agent probes one model per cycle, so a 5-minute interval needs
  only 288 requests per day.

## Bug reports

An unhandled error is saved to the cache (the last three reports), secrets
are scrubbed, and the console offers to open an Issue:

```text
[Enter] open an Issue on GitHub with the filled-in report
[v]     show the report
[n]     exit without reporting
```

The Issue form opens in the browser with the fields filled in: no token is baked into
the binary. `rb-tui --diag` prints the same diagnostics without network access,
`rb-tui --report-bug` opens an Issue from the latest report. In pipes and CI
nothing is prompted.

## Updating

```bash
rb-tui --update-check
rb-tui --update
```

The binary checks for a new version on every run (at most once an hour),
verifies sha256, and atomically replaces itself. On Windows, the replacement is applied after
exit. When running from source, `--update` does not work: update via `pip`.

## Uninstalling

```powershell
rb-tui --uninstall              # asks once before deleting
rb-tui --uninstall --dry-run    # show what would go
rb-tui --uninstall --yes        # no questions (installers use this)
irm https://raw.githubusercontent.com/JeySerYT/rb-tui/main/uninstall.ps1 | iex
```

```bash
rb-tui --uninstall --yes
curl -fsSL https://raw.githubusercontent.com/JeySerYT/rb-tui/main/uninstall.sh | sh
```

`--uninstall` removes only what belongs to rb-tui: the cache (metrics, saved key,
catalog state, probe pauses, agent snippets) and, when running as a binary, the
binary itself plus its PATH entry. Other agents' configs are left alone. Two
opt-outs:

| Flag | Effect |
|---|---|
| `--keep-cache` | Keep metrics and the saved key |
| `--restore-config` | Restore the OpenCode config from the newest `.bak-*` made before `--setup` |

Config backups (`opencode.json.bak-*`) are never deleted automatically. If a
binary cannot delete itself (for example it was moved), the script prints the
path so you can remove it by hand.

## Development

```bash
python3 -m unittest discover -s tests -v
```

Tests do not access the network: API, probes, and updates are mocked.

The ANSI and wide-character width helper has an optional Rust implementation in
`rust/rb_tui_rs` (PyO3). Without it, `rb_tui/textfit.py` uses the same logic in
Python, so the build stays optional:

```bash
pip install maturin
maturin develop --manifest-path rust/rb_tui_rs/Cargo.toml
```

The shipped binaries use the Python fallback; the Rust module is an accelerator
for development builds.

```
rb_tui/
├── cli.py              # argparse and routing
├── commands.py         # shared flows: probes, bench, watch
├── agent.py            # background daemon loop
├── interactive.py      # menu when launched with no arguments
├── schedule.py         # autostart: Windows Run, systemd, launchd
├── paths.py            # config and cache per OS
├── config.py           # reading and editing JSONC
├── probe.py            # TTFT, TTS, TPS, bench, compare
├── guard.py            # budget, rotation, cooldown
├── metrics.py          # history, statuses, anomalies
├── render.py           # terminal tables
├── textfit.py          # ANSI-aware width (optional Rust backend)
├── dashboard.py        # HTTP server and HTML
├── dashboard_view.py   # dashboard view-model
├── alerts.py           # notifications and webhooks
├── export.py           # JSON, HTML, CSV
├── sync.py             # synchronization and rollback
├── update.py           # self-update
├── debug.py            # debug folder, JSONL, tracebacks
├── crash.py            # crash report
├── console.py          # UTF-8, ANSI, pause
└── utils.py            # colors, JSONC, atomic writes
```

Build script for the binary: `scripts/build-binary.sh`. A release is a `v*` tag;
the workflow builds five platforms and publishes archives with checksums. Betas
(`*-beta.*`) are marked as pre-releases. The installers live at permanent URLs in
the repository root and are not copied into every release.

## License

MIT — see [LICENSE](LICENSE).
