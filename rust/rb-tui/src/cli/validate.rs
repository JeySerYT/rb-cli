//! Смысловая проверка аргументов: опции без действия и конфликты флагов.
//!
//! Порт `_validate_args` / `_validate_command` из `rb_tui/cli.py`.
//! Возвращает текст ошибки; вывод и код возврата делает вызывающий код.

use super::parser::Args;

fn validate_command(args: &Args, cmd: &str) -> Result<(), String> {
    let action = args.action.as_deref();
    let view = args.view.as_deref();

    if cmd == "stats" && args.sort.is_some() && view != Some("top") {
        return Err("--sort нужен для top: rb-tui stats top 5 --sort tps".to_string());
    }
    if cmd == "stats" {
        if view == Some("top") && args.value.is_some() && args.top.is_none() {
            return Err("stats top: N должно быть целым числом".to_string());
        }
        if matches!(view, Some("search" | "history" | "trend" | "info" | "filter"))
            && args.value.as_deref().map(str::is_empty).unwrap_or(true)
        {
            return Err(format!(
                "stats {}: нужен аргумент",
                view.unwrap_or_default()
            ));
        }
    }

    if cmd == "agent" {
        if args.every.is_some() && !matches!(action, Some("run" | "install" | "cycle")) {
            return Err("--every работает с `rb-tui agent run|install|cycle`".to_string());
        }
        if args.probe_budget.is_some() && !matches!(action, Some("run" | "install" | "cycle")) {
            return Err(
                "--probe-budget работает с `rb-tui agent run|install|cycle`".to_string(),
            );
        }
        if (args.watch_interval.is_some() || args.watch_runs.is_some())
            && action != Some("watch")
        {
            return Err("--interval и --runs работают с `rb-tui agent watch`".to_string());
        }
        if args.agent_log.is_some() && action != Some("log") {
            return Err("--lines работает с `rb-tui agent log`".to_string());
        }
        if args.count.is_some() && action != Some("log") {
            return Err("число строк работает с `rb-tui agent log [N]`".to_string());
        }
    }

    if cmd == "config" {
        if (args.prune_backups.is_some() || args.prune_metrics.is_some())
            && action != Some("prune")
        {
            return Err("--backups и --metrics работают с `rb-tui config prune`".to_string());
        }
        if args.dead_only && action != Some("prune-unstable") {
            return Err("--dead-only работает с `rb-tui config prune-unstable`".to_string());
        }
        if args.dry_run && action != Some("prune-unstable") {
            return Err("--dry-run работает с `rb-tui config prune-unstable`".to_string());
        }
        if args.yes && action != Some("prune-unstable") {
            return Err("--yes работает с `rb-tui config prune-unstable`".to_string());
        }
        if (args.export_path.is_some()
            || args.export_model.is_some()
            || args.api_key.is_some())
            && action != Some("export")
        {
            return Err(
                "--path, --model и --api-key работают с `rb-tui config export`".to_string(),
            );
        }
        let extra_args = args
            .args
            .as_ref()
            .is_some_and(|items| !items.is_empty());
        if action == Some("tag") {
            let count = args.args.as_ref().map(Vec::len).unwrap_or(0);
            if count != 2 {
                return Err("нужны MODEL и TAG: rb-tui config tag gpt-5 work".to_string());
            }
        } else if extra_args
            && matches!(
                action,
                Some(
                    "check"
                        | "prune"
                        | "prune-unstable"
                        | "normalize-names"
                        | "agents"
                        | "telemetry-dump"
                        | "telemetry-send"
                )
            )
        {
            return Err(format!(
                "лишние аргументы для `rb-tui config {}`",
                action.unwrap_or_default()
            ));
        }
    }

    if cmd == "bench" && args.speed_only && args.other.is_some() {
        return Err("--speed измеряет одну модель: rb-tui bench MODEL --speed".to_string());
    }

    if cmd == "debug"
        && args.count.is_some()
        && (args.debug_clear || args.test_notify || args.report_bug.is_some())
    {
        return Err("число строк имеет смысл только в `rb-tui debug [N]`".to_string());
    }

    Ok(())
}

/// Не дать флагам молча игнорироваться.
pub fn validate_args(args: &Args) -> Result<(), String> {
    if let Some(cmd) = args.command.as_deref() {
        return validate_command(args, cmd);
    }

    let mut active: Vec<&str> = Vec::new();
    if args.version {
        active.push("--version");
    }
    if args.diag {
        active.push("--diag");
    }
    if args.report_bug.is_some() {
        active.push("--report-bug");
    }
    if args.update_check {
        active.push("--update-check");
    }
    if args.update {
        active.push("--update");
    }
    if args.probe_reset {
        active.push("--probe-reset");
    }
    if args.prune_backups.is_some() {
        active.push("--prune-backups");
    }
    if args.prune_metrics.is_some() {
        active.push("--prune-metrics");
    }
    if args.test_notify {
        active.push("--test-notify");
    }
    if args.debug_log.is_some() {
        active.push("--debug-log");
    }
    if args.debug_clear {
        active.push("--debug-clear");
    }
    if args.agent_log.is_some() {
        active.push("agent log");
    }
    if args.settings.is_some() {
        active.push("--settings");
    }
    if args.schedule.is_some() {
        active.push("--schedule");
    }
    if args.list_agents {
        active.push("--list-agents");
    }
    if args.setup {
        active.push("--setup");
    }
    if args.doctor {
        active.push("--doctor");
    }
    if args.uninstall {
        active.push("--uninstall");
    }
    if args.catalog_json.is_some() {
        active.push("--catalog-json");
    }
    if args.export_agent.is_some() {
        active.push("--export-agent");
    }
    if args.diff {
        active.push("--diff");
    }
    if args.config_check {
        active.push("--config-check");
    }
    if args.info.is_some() {
        active.push("--info");
    }
    if args.history.is_some() {
        active.push("--history");
    }
    if args.trend.is_some() {
        active.push("--trend");
    }
    if args.lifetime {
        active.push("--lifetime");
    }
    if args.anomalies {
        active.push("--anomalies");
    }
    if args.stats {
        active.push("--stats");
    }
    if args.top.is_some() {
        active.push("--top");
    }
    if args.json.is_some() {
        active.push("--json");
    }
    if args.export_html.is_some() {
        active.push("--export-html");
    }
    if args.export_csv.is_some() {
        active.push("--export-csv");
    }
    if args.group_by_owner {
        active.push("--group-by-owner");
    }
    if args.tag.is_some() {
        active.push("--tag");
    }
    if args.serve {
        active.push("--serve");
    }
    if args.fuzzy.is_some() {
        active.push("--fuzzy");
    }
    if args.filter.is_some() {
        active.push("--filter");
    }
    if args.bench.is_some() {
        active.push("--bench");
    }
    if args.compare.is_some() {
        active.push("--compare");
    }
    if args.speed.is_some() {
        active.push("--speed");
    }
    if args.watch {
        active.push("--watch");
    }
    if args.daemon {
        active.push("--daemon");
    }
    if args.sync {
        active.push("--sync");
    }
    if args.report {
        active.push("--report");
    }
    if args.test {
        active.push("--test");
    }
    if args.probe_model.is_some() {
        active.push("--probe-model");
    }

    if active.len() > 1 {
        let only_report_test = active
            .iter()
            .all(|name| matches!(*name, "--report" | "--test"));
        let only_report_probe = active
            .iter()
            .all(|name| matches!(*name, "--report" | "--probe-model"));
        if !(only_report_test || only_report_probe) {
            let mut names: Vec<&str> = active.clone();
            names.sort_unstable();
            return Err(format!("выбери одно действие: {}", names.join(", ")));
        }
    }

    if args.probe_budget.is_some()
        && !(args.sync || args.test || args.watch || args.daemon)
        && args.schedule.as_deref() != Some("install")
    {
        return Err(
            "--probe-budget работает с --sync, --test, --watch, --daemon или --schedule install"
                .to_string(),
        );
    }
    if args.every.is_some() && !(args.daemon || args.schedule.as_deref() == Some("install")) {
        return Err("--every работает с --daemon или --schedule install".to_string());
    }
    if args.once && !args.daemon {
        return Err("--once работает только с --daemon".to_string());
    }
    if args.sort.is_some() && args.top.is_none() {
        return Err("--sort работает только с --top".to_string());
    }
    if args.watch_interval.is_some() && !args.watch {
        return Err("--watch-interval работает только с --watch".to_string());
    }
    if args.watch_runs.is_some() && !args.watch {
        return Err("--watch-runs работает только с --watch".to_string());
    }
    if (args.serve_host.is_some() || args.serve_port.is_some()) && !args.serve {
        return Err("--serve-host и --serve-port работают только с --serve".to_string());
    }
    if (args.export_path.is_some() || args.export_model.is_some() || args.api_key.is_some())
        && args.export_agent.is_none()
    {
        return Err(
            "--export-path, --export-model и --api-key работают только с --export-agent"
                .to_string(),
        );
    }
    if args.agents.as_ref().is_some_and(|items| !items.is_empty()) && !args.setup {
        return Err("--agent работает только с --setup".to_string());
    }
    if args.dry_run && !(args.setup || args.uninstall) {
        return Err("--dry-run работает с --setup или --uninstall".to_string());
    }
    if (args.restore_config || args.keep_cache || args.yes) && !args.uninstall {
        return Err(
            "--restore-config, --keep-cache и --yes работают только с --uninstall".to_string(),
        );
    }
    Ok(())
}
