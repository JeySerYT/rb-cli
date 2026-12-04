# rb-tui guide

Language: [Русский](guide.md) | **English**

The main scenarios. Full flag list: `rb-tui --help`.

## Setup

```bash
rb-tui --setup         # API key + configs for OpenCode, Claude Code and other agents
rb-tui --doctor        # check everything at once: key, catalog, configs
```

## Catalog and config

```bash
rb-tui                # interactive mode: sync, probes, debugging
rb-tui --sync          # sync the catalog, update the config, probe models
rb-tui --report        # report: what is in the catalog and in the config
```

## Probing models

```bash
rb-tui --test          # probe a batch of models (TTFT, TPS, health)
rb-tui --probe-model deepseek-v4   # probe a single model
rb-tui --top 10        # top by TTFT; --sort tps | rate | combined
rb-tui --trend deepseek-v4  # latency chart
```

## Background agent

Every 5 minutes it syncs the catalog and probes one model, so the whole list is covered in a day:

```bash
rb-tui --schedule install    # add to autostart
rb-tui --schedule status     # check that it is running
rb-tui --schedule remove     # remove from autostart
```

## Notifications

```bash
rb-tui --test-notify               # check desktop notifications
rb-tui --webhook https://...       # summary to Slack, Discord or a generic endpoint
```

## Catalog without the API

iishko-ide keeps a local copy of the catalog, and rb-tui reads it without calling the gateway:

```bash
rb-tui --source ide --report
rb-tui --source ide --catalog-json catalog.json
```

## Export to other agents

```bash
rb-tui --source ide --export-agent opencode
rb-tui --source ide --export-agent codex --export-model deepseek-v4.1-flash
rb-tui --source ide --export-agent all --export-path ./configs
```

## Dashboard

```bash
rb-tui --serve         # http://127.0.0.1:9090: search, filters, model cards
```

## Debugging and updates

```bash
rb-tui --diag               # diagnostics for a bug report
rb-tui --debug-log 50       # latest entries from the debug folder
rb-tui --update-check       # check for a new version
rb-tui --update             # update the binary
```
