# Changelog

All notable changes to rb-tui. The format is based on [Keep a Changelog](https://keepachangelog.com/ru/1.1.0/),
and versions follow [Semantic Versioning](https://semver.org/lang/ru/).

## [0.8.3] - 2026-12-23

### Added

- Probes now catch "weird" model answers: reasoning-only replies (the model
  thinks and then stops without saying anything) and empty `content` now
  produce status `NO` with the reason "reasoning only, no answer" or "empty
  answer". Upstream errors (`upstream_model_unavailable`,
  `upstream_unavailable`, `do_request_failed`) are logged to `agent.log` as
  "weird answers", and if the status page lists the model as up the line notes
  the contradiction.

### Fixed

- The catalog is reachable again: Cloudflare blocks requests with the default
  `Python-urllib/3.12` User-Agent using error code 1010 (HTTP 403). API calls,
  probes and webhooks now identify as `rb-tui/<version>`.
- `rb-tui doctor` no longer crashes with `UnboundLocalError: live` when the API
  catalog request fails; it prints the error and exits with code 1.

## [0.8.2] - 2026-12-12

### Fixed

- Notifications no longer rattle in a burst. Previously every event in a cycle
  (each new model, each dead model, each anomaly) was shown as a separate toast,
  and Windows played a sound for each one. Now a whole `sync` cycle collapses
  into a single toast: new models first, then dead models, then anomalies.
  `notify_changes` replaces the three previous calls.
- Toast sound is off by default (`<audio silent="true"/>`). Set
  `RB_TUI_NOTIFY_SOUND=1` to bring it back.
- New models are never re-announced: the `new:<id>` dedup key lives for 7 days,
  so `--sync` on a catalog with no additions no longer repeats a toast every
  five minutes.
- Toast bodies are clipped to 8 lines, with the rest folded into a "... and N
  more" line, because Windows does not show bodies taller than the screen.
- Autostart now runs the installed `rb-tui` instead of a Python interpreter
  path. The old `agent.vbs` pointed at a `uv` Python that no longer exists, and
  the agent had been silently dead since December 4.
- `rb-tui agent status` reports `agent.log` freshness: if the last cycle was
  more than 30 minutes ago it says the agent is silent and suggests a reinstall.
- `update` no longer hangs on endless `ping` retries. The old `.cmd` looped
  `move` over a locked exe up to 30 times without noticing the background agent
  was holding it; agents running `rb-tui agent run` are now stopped before the
  replace, and after 10 attempts the script writes an error to
  `%TEMP%\rb-tui-update.log` and exits.

## [0.8.1] - 2026-12-12

### Added

- `tools/telemetry-worker`: a Cloudflare Worker relay for telemetry. The client
  posts a batch to the worker, the worker checks size and `install` and calls
  `repository_dispatch`, and the workflow stores events in a Gist. The GitHub
  token stays in worker secrets, the client holds none. `GET /health` checks a
  deployment, and the tests run without network (`npm test`).
- `RB_TUI_TELEMETRY_ENDPOINT` overrides the send address for a single run, so a
  custom relay can be tested before it becomes the default endpoint.
- Gateway status from `https://reformboss.com/status`: the agent refreshes it
  every 10 minutes on clock boundaries (19:10, 19:20, …), and the cache lives in
  `status.json`. Data comes from `/api/status.json` (model state, 1h and 24h
  uptime, latency) and `/api/usage.json` (tokens per second and request volume),
  with HTML parsing kept as a fallback. `probe_forbidden` means the probe is
  forbidden, not that the model is down. `sync` hides models that have been down
  for more than 6 hours (`REFORMBOSS_STATUS_HIDE_AFTER_HOURS`), skips new models
  that are down, restores models that recovered, and changes nothing when the
  page did not answer. `RB_TUI_STATUS=0` disables polling, `RB_TUI_STATUS_URL`
  overrides the address.
- Automatic model selection: `rb_tui.picker` ranks the catalog by family
  (DeepSeek first), class, uptime, latency, and tokens per second. `sync` and
  the agent set `model` and `small_model` to the best healthy model; `down` and
  `probe_forbidden` entries are never chosen. `REFORMBOSS_AUTO_MODEL=0` disables
  selection, while `REFORMBOSS_MODEL` and `REFORMBOSS_SMALL_MODEL` pin a model.
- `rb-tui models`: a catalog table with status, uptime, speed, latency, and the
  selection score; `--json` for machine output, `--all` shows down models, and
  `--limit N` sets the list length.
- `rb-tui report` and `rb-tui agent status` print the gateway status line,
  including overall speed and success rate.
- A Rust core in `rust/rb-tui`: `version`, `config check`, `config settings` and
  `config normalize-names`. Config and cache paths, JSONC parsing, atomic
  writes, backups and settings are ported. Tests compare `pretty_name` and
  config edits with the Python behaviour; Python remains the reference for now.

### Fixed

- `deepseek-v4-1-flash` now renders as `DeepSeek V4.1 Flash`: a single digit
  after the version continues the dot, while sizes such as `glm-4-9b` stay
  `GLM 4 9B`.
- `sync` repoints `model` and `small_model` when they point to a model that
  disappeared from the catalog or is down according to status; with a live
  report the refs are rewritten to the selected model even when the old one
  still works. Other providers (`other/model`) are untouched.
- `config check` reports when `model` or `small_model` point outside
  `reformboss.models` or outside the latest catalog.
- `sync` does not add models that recently failed and comments out new models
  that failed a probe. `SKIP`/`THROTTLE` are not verdicts: they are key rate
  limits, not dead models.
- A new OpenCode config is written in V2 format right away: `providers` plus the
  `@opencode/ai/providers/openai-compatible` package. An existing legacy
  `provider` is not rewritten without asking, but updating a V2 provider adds
  `package` and `name` when they are missing.

### Changed

- The fallback primary order without status is updated for the current catalog:
  `deepseek-v4.1-flash-1017`, `deepseek-v4.1-flash`, the legacy
  `deepseek-v4-1-flash` and `deepseek-v4-flash`, then `deepseek-v4-pro`.

## [0.8.0] - 2026-12-05

### Fixed

- `--api-key` now requires `--path` when exporting an agent config: the key goes
  only into the file, and the console shows the path instead. The secret no
  longer ends up in the terminal, CI logs or shell history.
- `rb-tui agent log N` accepts the positional line count promised by the
  changelog (previously only `--lines N` worked).
- `rb-tui bench` no longer prints its header twice, and a zero TTS is shown as
  `0.0s` instead of `-s`.
- A plain rate limit (`429`, `rate_limited`, `quota`) no longer aborts the whole
  `test`/`probe`/`agent` run on the first model: the model is retried 3 times,
  then skipped as `ЛИМИТ`, and the run continues. The 15-minute pause is still
  set only by an explicit probe detection (`catalog_probe_detected`,
  `probe detected`, `temporarily blocked`). A rate-limit skip is not written to
  metrics, so a model does not become "dead" because of key limits.
- Command parsing now works on Python 3.10–3.14: Python 3.10 passed positional
  `default=SUPPRESS` values into `type()`, while Python 3.14 removed the private
  `HelpFormatter._format_actions_usage` method.

### Added

- `rb-tui config prune-unstable` and menu key `h`: hide dead and unstable models
  from the config. Lines are commented out in the jsonc with a
  `// спрятана по замерам с DATE` note, one backup for the whole edit, and an edit
  that would break JSON is never written. `--dry-run` lists candidates,
  `--dead-only` keeps unstable ones, `-y` skips the question; without `-y` in a
  non-interactive session nothing is written and the exit code is 1. Models
  without measurements and other providers are left alone.
- Human model names: new `sync`/`setup` entries are written as `GLM 5.3`,
  `Kimi K3`, `Claude Haiku 5.5`, `Liquid LFM 3 1.7B Free` instead of
  `Atr Glm 5 3`. The `atr-` prefix is dropped, dotted versions stay intact, and
  known brands and acronyms keep their own casing.
- `rb-tui config normalize-names` rewrites the names of models already in the
  ReformBoss config, makes a backup and leaves other providers alone.
- Consent-based telemetry: a local queue in `CACHE/telemetry.jsonl` (version,
  OS, command or model name, TTFT/TPS/elapsed/tokens - no keys, URLs or file
  paths). Nothing is sent until `telemetry_endpoint` is set. Four off switches:
  `rb-tui config settings telemetry_enabled=false`, `RB_TUI_TELEMETRY=0`, the
  `--no-telemetry` flag on any command, and an empty endpoint. Inspect the queue
  before sending with `rb-tui config telemetry-dump`, send by hand with
  `rb-tui config telemetry-send`.
- A receiver for your own repository: `.github/workflows/telemetry.yml` and
  `tools/telemetry_receiver.py` validate the batch and append it to a Gist with
  counters per version, OS and model.
- `rb-tui diag` and crash reports now show the telemetry state (without the
  receiver URL, which may contain a secret).
- Commands instead of a wall of flags: `rb-tui sync`, `rb-tui probe gpt-5`,
  `rb-tui stats top 5 --sort tps`, `rb-tui agent install --every 600`,
  `rb-tui config settings backups_keep=10`, `rb-tui serve stop`,
  `rb-tui debug 50`, `rb-tui version`. Every command has its own help.
- `serve status` and `serve stop`: the dashboard writes `serve.json` into the
  cache folder, so it can be stopped from another terminal instead of hunting
  for the window with Ctrl+C.
- `agent log [N]` – the tail of `agent.log` straight from the console.
- rb-tui settings in `CACHE/settings.json` (`rb-tui config settings`):
  `backups_enabled`, `backups_keep`, `backups_days`, plus backup auto-cleanup
  in the background agent. On a clean system without a config folder the
  cleanup no longer crashes.
- Menu item `s` in the interactive screen for the same settings.

### Changed

- `rb-tui --help` fits one screen: 16 commands instead of 66 flat flags. Old
  flags (`--sync`, `--top 5`, `--probe-model`, `--serve-port`) and old verbs
  (`daemon`, `watch`, `schedule`, `config-check`) keep working, they are just
  hidden from the help.
- TPS is now recorded for single-chunk answers too: previously the metric only
  appeared once a second chunk arrived, so half of the live models had no TPS.

## [0.7.0-beta.3] - 2026-12-04

### Added

- `--daemon --every SEC --probe-budget N`: a background agent that re-reads the
  catalog, edits the config only when the model set changed, and probes one
  least-recently-checked model per cycle. `--once` runs a single cycle; a
  single-instance lock keeps two agents from overlapping.
- The debug folder (`CACHE/debug`): JSON Lines events and errors, full
  traceback files, secret redaction, rotation, and hooks for uncaught
  exceptions, threads, unraisable errors, and warnings. `--debug-log [N]`,
  `--debug-clear`, and the interactive `x` item.
- Interactive `o` refreshes the catalog without restarting the tool.
- Short subcommands: `rb-tui sync`, `rb-tui daemon`, `rb-tui schedule install`,
  and the rest of `_SUBCOMMANDS`.
- Global `--key` and `--base-url` for every command, and `-y` as an alias for
  `--yes`.
- Flags now reject conflicting combinations instead of silently ignoring them.

### Changed

- `--schedule install` now autostarts the daemon (Windows `wscript` + `Run`
  key, Linux systemd user service, macOS launchd `KeepAlive`), not a one-shot
  sync. Autostart from source uses the current interpreter and module.
- Probe limits are deliberately soft while debugging: budget 50, 1-second
  pause, 15-minute cooldown, and no daily limit (`REFORMBOSS_DAILY_BUDGET=0`).
- The probe prompt asks for five sentences about the model, and TPS is computed
  over the generation window (`total - TTFT`) using gateway `usage` tokens
  when available.
- The interactive screen is three status lines plus a compact wrapped menu;
  the full report is shown only with `r`.

### Fixed

- A failed config edit in the agent no longer calls `sys.exit(1)` and kills
  the daemon; `auto_sync` returns a boolean and the caller decides.
- An agent autostart no longer points at an older installed binary without
  `--daemon`.

## [0.7.0-beta.2] - 2026-12-03

### Added

- `install.sh` falls back to the Intel macOS build under Rosetta when the Apple
  Silicon archive is missing from the release, and says so.
- `--schedule install|status|remove`: run the sync at login. Windows uses an
  `HKCU\...\Run` entry without admin rights, Linux a systemd user timer (cron
  fallback), macOS launchd. Before this the sync only ran on a manual `--sync`,
  so the Windows config could only grow.
- `--test-notify` now verifies that the toast was actually shown and exits 1
  when Windows drops it.

### Changed

- Windows and Linux now publish without waiting for macOS. macOS builds in
  `release-macos.yml` and appends its archives to the finished release, and
  `release-macos-backfill.yml` retries every 6 hours while a macOS archive is
  missing. macOS tests run on `main` instead of gating every pull request.
- `--stats` and the home screen no longer present probe history as the catalog:
  the history count is labelled, the health score is broken down by
  status/success/TTFT/TPS, and stale config entries are counted.
- The interactive mode clears the screen, shows a compact header, and waits for
  Enter after an action instead of reprinting the full report and menu.
- The sync removes models missing for more than 3 days
  (`REFORMBOSS_PRUNE_AFTER_DAYS`) instead of after three runs; counters are
  saved only after a successful edit; a stale IDE cache no longer removes live
  models.

## [0.7.0-beta.1] - 2026-12-02

### Added

- Groups and new items in the interactive menu: metrics overview, anomalies,
  model trend, config check, diff, tags, filters, update, and notifications.
- Quarantine for a corrupted `metrics-history.json`: the file is moved aside to
  `.corrupt-*` instead of being overwritten with an empty data set.
- Masking of webhook tokens in crash reports and command-line arguments.
- Catalog from the local iishko-ide cache: `--source auto|api|ide`,
  `--ide-cache`, `--catalog-json`. The cache is read without a key or network,
  and tokens and `device.json` are never touched.
- Catalog export to other agents' configs: `--export-agent` (OpenCode, Claude
  Code, Codex CLI, Cursor, Cline, Roo, Kilo, Continue, aider), `--export-path`,
  `--export-model`, `--api-key`, `--list-agents`.
- The report shows the catalog source, the iishko-ide cache path, and its age.
- One-step setup: `rb-tui --setup` finds or asks for the key, verifies it against
  the gateway, saves it to the rb-tui cache, and writes the `reformboss` provider
  into the agents installed on the machine (`--agent`, `--key`, `--base-url`,
  `--dry-run`). Existing configs are edited in place with a `.bak-<timestamp>`
  backup and re-parsed before saving; stale `model` and `small_model` are
  repointed to a live model.
- `rb-tui --doctor` reports the key source, catalog size, provider model count,
  stale models, dead `model`/`small_model` references, and per-agent setup state.
- `rb-tui --uninstall` removes the cache, the saved key, and the binary with its
  PATH entry (`--keep-cache`, `--restore-config`, `--yes`, `--dry-run`), plus
  `uninstall.ps1` and `uninstall.sh`.
- `install.ps1` and `install.sh` can run `--setup` right after install
  (`RB_TUI_SETUP=1`).

### Changed

- `CONFIG` now has a single source of truth (`utils.get_config()`); `--config`
  no longer depends on the list of modules that imported it.
- Console and cache directory setup is performed on demand rather than at import.
- JSONC edits work with multiline model entries; block search takes strings and
  comments into account.
- `cli.main()` has been split into `cli.py`, `commands.py`, and `interactive.py`.
- Beta tags are published as pre-releases; installers live at permanent raw URLs
  and obtain the version via the GitHub API.
- The HTTP dashboard serves requests in parallel.

### Fixed

- `system_fingerprint` is extracted from SSE – model substitution detection works again.
- Success rates in alerts and webhooks are displayed as percentages.
- HTML/CSV export escapes data and suppresses formulas.
- The installer aborts the installation when the checksum file is missing.
- The probe budget is deducted only after successful requests.
- Metric timestamps are stored with an offset; old entries are still readable.
- `install.sh`, `install.ps1`, and `--update` work when all releases are pre-releases.
- `{env:VAR}` in `apiKey` is resolved from the environment for probes too, not
  only inside the OpenCode config; `REFORMBOSS_API_KEY` and
  `REFORMBOSS_API_BASE_URL` are supported.
- Commands that need no key (catalog, report, export) no longer fail at startup;
  the key is required only for probes, benchmarks, and `--sync`.

> The version has not been bumped: work continues under `0.6.0-beta.1` and will
> be included in the next prerelease.

## [0.6.0-beta.1] - 2026-11-22

Full Windows and macOS support: the config is located according to OpenCode rules,
the console no longer crashes on cp1251, installation takes a single command,
and errors are reported in Issues using a template.

### Added

#### Config and paths

- OS-specific lookup of the global OpenCode config: `%APPDATA%\opencode` on Windows,
  `~/Library/Application Support/opencode` on macOS, the XDG directory on Linux,
  then `~/.config/opencode` and the machine directory.
- `opencode.jsonc` takes precedence over `opencode.json`; if the `reformboss`
  provider exists only in another file in the list, that file wins.
- Path override: `--config <PATH>` and `RB_TUI_CONFIG`. If no config is found,
  the list of paths checked is printed.
- Cache on Windows: `%LOCALAPPDATA%\rb-tui`.

#### Console

- `rb_tui/console.py`: UTF-8 output with `errors="replace"`, ANSI via
  `SetConsoleMode`, and an Enter pause before the window closes.
- The API key is read as `utf-8-sig` – a BOM from Notepad no longer causes a 401.
- `os.replace` is retried if the file is locked by an antivirus or a second instance.
- Model selection without `fzf`: numbers `1,3,5`, range `2-4`, `all`.

#### Notifications and reports

- Desktop notifications on macOS (`osascript`) and Windows (toast via PowerShell).
- Crash reports: the three most recent `crash-*.log` files, a secrets sanitizer,
  `--diag`, and `--report-bug`.
- A GitHub Issue form with a pre-filled body – no token is baked into the binary.
- The `RB_TUI_NO_REPORT_PROMPT` and `RB_TUI_NO_CRASH_HOOK` variables.
- The `.github/ISSUE_TEMPLATE/bug_report.md` template.

#### Builds

- Intel Mac: `rb-tui-darwin-x86_64.tar.gz` on `macos-15-intel`.

### Changed

- Backups take the config filename into account: `opencode.json` and `opencode.jsonc`.
- `install.sh`: `shasum -a 256` verification, Rosetta detection, and a hint
  for `~/.zshrc`.
- `install.ps1`: removes the Mark-of-the-Web, warns about SmartScreen, and
  reports ARM64.
- Failed update checks are cached; a found version is retained if the current
  one has not changed.
- CI: Ubuntu 3.10/3.12/3.14, Windows, and macOS; smoke tests of `--version` and
  `--diag` for every built binary.

### Fixed

- Emoji no longer crash startup when output is redirected to cp1251.
- `chmod` permission checks are skipped on Windows.
- The Windows window no longer closes immediately after an error.

## [0.5.0-beta.2] - 2026-11-22

Automatic update checks and one-command installation for Windows.

### Added

- On every launch, the standalone binary checks for a new version and prints
  `↑ a new version is available`; the result is cached for an hour
  (`RB_TUI_UPDATE_TTL`, `RB_TUI_NO_UPDATE_CHECK`).
- `install.ps1`: downloads the zip, verifies sha256, unpacks it to
  `%LOCALAPPDATA%\rb-tui\bin`, and adds the directory to `PATH`.
- Release notes are taken from `CHANGELOG.md` rather than auto-generated from commits.

### Changed

- Manual `--update-check` and `--update` queries go directly to GitHub to avoid
  showing a stale version from the cache.

## [0.5.0-beta.1] - 2026-11-22

Honest numbers, full history, and dashboard v2.

### Added

- `--trend <model>` – TTFT/TTS/TPS sparklines across the entire history.
- `--prune-metrics [N]` – history retention, 90 days by default.
- `--sort ttft|tps|rate|combined` for `--top`.
- `--watch-interval`, `--watch-runs`, and passing `--probe-budget` to `--watch`.
- `--test-notify` – diagnostics for desktop notifications.
- `--config-check` verifies the key file, 600 permissions, baseURL, empty model
  names, and divergence from the latest catalog.
- Webhooks: correct payloads for Slack, Discord, and generic, with retries.
- `--update` and `--update-check`: the binary fetches the release from GitHub,
  verifies `sha256`, checks that the new file launches, and atomically replaces
  the old one; the source can be overridden via `RB_TUI_REPO`.
- Dashboard v2: model card with KPIs, sparklines, the last 12 probes, the last
  error, and fingerprint history.
- Filters by provider and tag, labels for errors and fingerprint changes in the table.
- CSV/JSON export from the dashboard: `/export.csv`, `/export.json`.
- `/health` with version and uptime, `/api/model/<id>` for the card.
- A warning when starting the dashboard on a non-loopback host.
- One-command installation: `curl -fsSL .../install.sh | sh`.
- The Linux binary finds the system CA bundle automatically and works on Arch/CachyOS.
- The release workflow runs only after tests pass.

### Changed

- `--bench` (3 requests), `--compare` (6), and `--speed` (1) check and deduct the
  daily budget via the guard – the limit cannot be bypassed with another flag.
- TPS is calculated by a single formula everywhere: `tokens / total`; the terminal
  and dashboard no longer show different numbers.
- `--bench` and `--compare` now use streaming: TTFT, TTS, and TPS instead of full
  response time presented as TTFT.
- Metrics, config, catalog state, tags, and alerts are written atomically
  (`tmp + os.replace`).
- Config edits target `providers.reformboss.models` rather than the first `models`
  block; both `providers` and `provider` are supported.
- The JSONC parser accepts trailing commas before `}` and `]`.
- Full probe history in `metrics-history.jsonl`; the hot tail in
  `metrics-history.json` has been increased to 200 entries per model.
- `system_fingerprint` changes are tracked in `--anomalies`, `--info`, the
  dashboard, and notifications.
- New anomalies: TTS spike, TPS drop, absolute TTFT threshold.
- Health score now takes TPS into account.
- Alert deduplication: 12 hours for anomalies, 24 hours for dead models.
- `--group-by-owner` uses the real `owned_by` value from the catalog.
- Linux x86_64 and Windows builds no longer require AVX.
- CI: `compileall`, package installation, and a smoke test of `rb-tui --version`;
  92 tests.

### Fixed

- Truncated JSON after a crash no longer loses history.
- On Windows, the update is applied immediately after exit – a running `.exe`
  cannot be overwritten in place.

## [0.4.0-beta.1] - 2026-11-22

Streaming metrics and a new dashboard.

### Added

- TTFT is measured from the stream (`stream: true`); TTS (time to second token)
  and TPS have been added.
- The `dashboard_view.py` module: dashboard data is collected separately and
  covered by tests.
- Dashboard rewritten: off-black theme, KPI cards, search, status filters,
  sorting, sticky table.
- Dashboard auto-refresh every 30 seconds via `/api/view`; `/api/metrics` is
  kept for compatibility.
- CSV and HTML export: TTS and TPS have been added.
- `--stats`, `--info`, and the test table display TTS and TPS.

### Changed

- A probe generates a short, predictable response so that TTS and TPS are meaningful.
- If a provider does not support streaming, the request is retried without it.
- Test count is now 52.

## [0.3.0-beta.1] - 2026-11-22

Installation without Python and not only via pip.

### Added

- Standalone binary built with PyInstaller: `packaging/rb-tui.spec`, 12 MB,
  no Python required.
- `install.sh` – one-command installation via `curl … | sh` with sha256 verification.
- GitHub Actions: releases for `linux-x86_64`, `linux-arm64`, `darwin-arm64`,
  `windows-x86_64`.
- GitHub Actions: tests on Python 3.10, 3.12, and 3.14.
- `scripts/build-binary.sh` – local build of a release archive.

### Changed

- README: four installation methods – curl, binary, uv, pip.

## [0.2.0-beta.3] - 2026-11-22

### Added

- Automated tests: 42 `unittest` tests, no network required (guard, probe,
  metrics, export, version).
- `LICENSE` file (MIT).

### Changed

- README: sections on tests and license; the wheel includes `LICENSE`.

### Fixed

- `--version` reports the same version from source and after `pip install`.

## [0.2.0-beta.2] - 2026-11-22

Gentle testing: the tool no longer looks like a mass API polling operation.

### Added

- The `guard.py` module: probe budget, rotation, daily limit, cooldown.
- Probes only for models in the live catalog; missing models are not probed.
- A batch of 10 models per run (`--probe-budget`), rotating to models that have
  not been checked in a long time.
- A 3-second pause plus random jitter between requests.
- Daily limit of 80 probes.
- On `catalog_probe_detected` or `token_concurrency_limit`, the run stops
  immediately and the tool enters a 6-hour cooldown; no more false `dead` results.
- `--probe-model <model>` – probe a single model.
- `--probe-reset` – clear the probe pause.
- Errors are saved in metrics (`msg`) and shown in the test table.

### Fixed

- Installation: correct build backend and version reading after `pip install`.
- `--json`, `--export-html`, and `--export-csv` write to stdout when called
  without an argument.
- The dashboard listens on `127.0.0.1` by default; a clear message is shown when
  the port is in use.
- `--test` in an interactive terminal actually runs the test instead of opening
  the menu.

## [0.2.0-beta.1] - 2026-11-22

### Added

- `--top N` – top models by TTFT.
- `--stats` – overall statistics with a health score.
- `--json`, `--export-html`, `--export-csv` – metric export.
- `--history <model>` – ASCII chart of TTFT.
- `--diff` – comparison with the latest config backup.
- `--bench <model>` – benchmark across 3 tasks.
- `--compare <A> <B>` – A/B comparison of models.
- `--speed <model>` – measure tokens/s.
- Desktop notifications about new and dead models.
- `--webhook <URL>` – summary to Slack or Discord.
- `--serve` – HTTP dashboard on localhost:9090.
- `--config-check` – config validation.
- `--prune-backups` – removal of old backups.
- Automatic rollback when the config is corrupted.
- `--fuzzy <query>` – search and recommendations.
- `--filter <tag>` and `--tag <model> <tag>` – model tags.
- `--info <model>` – detailed information.
- `--lifetime` – model lifetimes.
- `--watch` – watch mode.
- `--anomalies` – anomaly detection.
- `--group-by-owner` – grouping by provider.
- Health score – an overall score for the provider.
- Model fingerprint (`system_fingerprint`).

### Changed

- Complete overhaul: from a monolithic script to the `rb-tui` pip package.
- 13 modules in `rb_tui/` with clear separation of responsibilities.
- The systemd timer runs every hour instead of once a day.

## [0.1.0] - 2026-10-25

### Added

- First release: the monolithic `reformboss-tui` script.
- Reconciliation of the ReformBoss catalog with `opencode.json`.
- Interactive TUI with `fzf`.
- `--sync`, `--report`, `--test`.
- TTFT measurements and metric history.

[unreleased]: https://github.com/JeySerYT/rb-cli/compare/v0.7.0-beta.2...HEAD
[0.7.0-beta.2]: https://github.com/JeySerYT/rb-cli/compare/v0.7.0-beta.1...v0.7.0-beta.2
[0.6.0-beta.1]: https://github.com/JeySerYT/rb-cli/compare/v0.5.0-beta.2...v0.6.0-beta.1
[0.5.0-beta.2]: https://github.com/JeySerYT/rb-cli/compare/v0.5.0-beta.1...v0.5.0-beta.2
[0.5.0-beta.1]: https://github.com/JeySerYT/rb-cli/compare/v0.4.0-beta.1...v0.5.0-beta.1
[0.4.0-beta.1]: https://github.com/JeySerYT/rb-cli/compare/v0.3.0-beta.1...v0.4.0-beta.1
[0.3.0-beta.1]: https://github.com/JeySerYT/rb-cli/compare/v0.2.0-beta.3...v0.3.0-beta.1
[0.2.0-beta.3]: https://github.com/JeySerYT/rb-cli/compare/v0.2.0-beta.2...v0.2.0-beta.3
[0.2.0-beta.2]: https://github.com/JeySerYT/rb-cli/compare/v0.2.0-beta.1...v0.2.0-beta.2
[0.2.0-beta.1]: https://github.com/JeySerYT/rb-cli/compare/v0.1.0...v0.2.0-beta.1
[0.1.0]: https://github.com/JeySerYT/rb-cli/releases/tag/v0.1.0
