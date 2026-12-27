# rb-tui guide

Language: [Russian](guide.md) | **English**

Walkthrough of the main scenarios. Full command list: `rb-tui --help`, and
per command: `rb-tui <command> --help`.

## Setup

```bash
rb-tui setup      # key plus configs for OpenCode, Claude Code and other agents
rb-tui doctor     # check everything at once: key, catalog, agent configs
```

## Catalog and config

```bash
rb-tui                       # interactive mode: diff, checks, debugging
rb-tui sync                  # reconcile the catalog, update config, probe models
rb-tui sync --probe-budget 0 # config only, do not spend probes
rb-tui report                # report: what is in the catalog and in the config
rb-tui config                # is the config healthy?
rb-tui config settings       # what rb-tui itself has configured
```

### Hide weak models

Models that consistently fail (`dead`) or only answer half the time (`unstable`)
can be taken out of OpenCode's picker without deleting anything: rb-tui comments
them out in the jsonc and takes a single backup for the whole edit.

```bash
rb-tui config prune-unstable --dry-run   # list candidates, config untouched
rb-tui config prune-unstable             # asks for confirmation
rb-tui config prune-unstable --dead-only # dead only, keep unstable
rb-tui config prune-unstable -y          # no question (for scripts)
```

In the interactive menu this is key `h`. Models without measurements (`unknown`)
and healthy ones (`stable`) are left alone, as are other providers' models. Each
hidden entry keeps a `// спрятана по замерам с DATE` comment; uncomment the line
or restore the backup to bring it back. An edit that would break JSON is not
written at all. Without `--yes` in a non-interactive session the command writes
nothing and exits with code 1.

## Probing models

```bash
rb-tui test                       # probe a batch (TTFT, TPS, health)
rb-tui test --model deepseek-v4   # this model only
rb-tui probe deepseek-v4          # one model, respecting the cooldown
rb-tui bench deepseek-v4          # benchmark on typical tasks
rb-tui bench a b                  # compare two models
rb-tui bench a --speed            # tokens/s only
```

## Metrics

```bash
rb-tui stats                      # summary over all recorded probes
rb-tui stats top 10               # top by TTFT; --sort tps | rate | combined
rb-tui stats history deepseek-v4  # measurement table for a model
rb-tui stats trend deepseek-v4    # latency chart
rb-tui stats anomalies            # what degraded
rb-tui stats owners               # group by owner
rb-tui stats search fast          # fuzzy search across the catalog
rb-tui stats --json out.json      # dump metrics (also --html, --csv)
```

## Background agent

Every 5 minutes it reconciles the catalog and probes one model, so a full pass
covers the list within a day:

```bash
rb-tui agent install                   # add to autostart
rb-tui agent install --every 600 --probe-budget 2
rb-tui agent                           # is it installed?
rb-tui agent cycle                     # one cycle right now
rb-tui agent run                       # loop in this terminal, no autostart
rb-tui agent watch --runs 3            # poll the catalog N times
rb-tui agent log --lines 30           # tail of agent.log
rb-tui agent remove                    # drop from autostart
```

## Settings and cleanup

```bash
rb-tui config settings backups_enabled=off  # stop copying the config
rb-tui config settings backups_keep=10      # keep at most N copies
rb-tui config settings                      # current settings and file path
rb-tui config prune                         # backups older than 30, metrics than 90 days
rb-tui config prune --backups 7             # backups only
rb-tui config tag deepseek-v4 work          # tag a model for filtering
rb-tui config agents                        # where we can write configs
```

## Telemetry

Nothing leaves the machine by default: the receiver URL is empty. Locally rb-tui
keeps a queue in `CACHE/telemetry.jsonl` - version, OS, Python, the command or
model name and the measured numbers (TTFT, TPS, elapsed time, tokens). No keys,
no gateway URLs, no file paths, no request text.

```bash
rb-tui config telemetry-dump                     # what is queued and where it goes
rb-tui config settings telemetry_enabled=false   # turn it off completely
rb-tui --no-telemetry stats top 5                # skip collection for one run
RB_TUI_TELEMETRY=0 rb-tui sync                   # same via the environment (CI)
rb-tui config settings telemetry_endpoint=https://your-receiver/v1
rb-tui config telemetry-send                     # send the queue by hand
```

Sending is background and opt-in: `telemetry_endpoint` receives a POST of
`{"install": "<installation hash>", "events": [...]}`. A receiver for your own
GitHub repository lives in `.github/workflows/telemetry.yml` and
`tools/telemetry_receiver.py`; it appends events to a Gist. Inspect events
before anything is sent with `rb-tui config telemetry-dump`.

## Notifications

```bash
rb-tui debug --notify                # test desktop notifications
rb-tui stats --webhook https://...   # summary to Slack, Discord or generic
Every event from a single cycle (`sync` or the agent) collapses into one toast:
new models, dead models and anomalies arrive as one list, so Windows does not
play a sound several times in a row. Sound is off by default; set
`RB_TUI_NOTIFY_SOUND=1` to bring it back. Bodies are clipped to 8 lines, and new
models are not re-announced for 7 days.
```

## Catalog without the API

iishko-ide keeps a local copy of the catalog, rb-tui reads it without gateway
requests:

```bash
rb-tui --source ide report
rb-tui --source ide config export --path ./configs
```

## Export to other agents

```bash
rb-tui config export opencode
rb-tui config export codex --model deepseek-v4.1-flash
rb-tui --source ide config export all --path ./configs
```

## Dashboard

```bash
rb-tui serve                 # http://127.0.0.1:9090 - search, filters, cards
rb-tui serve --port 9091     # another port
rb-tui serve status          # is it running and where
rb-tui serve stop            # stop it without hunting for the Ctrl+C window
```

## Debugging and updates

```bash
rb-tui diag                 # diagnostics for a bug report
rb-tui debug                # last 40 entries from the debug folder
rb-tui debug 50             # last 50
rb-tui debug --clear        # wipe the logs
rb-tui debug --report       # open an issue with the diagnostics attached
rb-tui update --check       # check for a new version
rb-tui update               # update the binary
rb-tui uninstall --dry-run  # show what would be removed
```

## Legacy flat flags

`--sync`, `--serve-port`, `--top 5`, `--probe-model` and the other 60 flags keep
working: there is no need to rewrite scripts or the commands from older READMEs.
They are hidden from `--help` so the help fits on one screen. The only new
top-level verbs are `rb-tui version` and `rb-tui serve stop`.
