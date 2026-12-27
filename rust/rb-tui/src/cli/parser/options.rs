//! Разбор опций и легаси-флагов командной строки.

use super::{
    agent_choices, check_choice, check_choice_static, is_command, optional_int, optional_value,
    parse_int, reject_inline_flag, value_after, Args, SCHEDULE_CHOICES, SORT_CHOICES,
    SOURCE_CHOICES,
};

#[allow(clippy::too_many_arguments)]
pub(super) fn apply_option(
    args: &mut Args,
    cmd: Option<&str>,
    name: &str,
    inline: Option<&str>,
    argv: &[String],
    i: &mut usize,
    command_missing: bool,
) -> Result<(), String> {
    // Специфичные для команды опции с теми же именами, что у легаси-флагов.
    match (cmd, name) {
        (Some("models"), "--json") => {
            reject_inline_flag(name, inline)?;
            args.models_json = true;
            return Ok(());
        }
        (Some("models"), "--all") => {
            reject_inline_flag(name, inline)?;
            args.models_all = true;
            return Ok(());
        }
        (Some("models"), "--limit") => {
            let raw = value_after(name, inline, argv, i)?;
            args.limit = Some(parse_int(name, &raw)?);
            return Ok(());
        }
        (Some("bench"), "--speed") => {
            reject_inline_flag(name, inline)?;
            args.speed_only = true;
            return Ok(());
        }
        (Some("stats"), "--html") => {
            let value = optional_value(inline, argv, i, command_missing).unwrap_or_default();
            args.export_html = Some(value);
            return Ok(());
        }
        (Some("stats"), "--csv") => {
            let value = optional_value(inline, argv, i, command_missing).unwrap_or_default();
            args.export_csv = Some(value);
            return Ok(());
        }
        (Some("config"), "--backups") => {
            let value = optional_int(name, inline, argv, i, command_missing, 30)?;
            args.prune_backups = Some(value);
            return Ok(());
        }
        (Some("config"), "--metrics") => {
            let value = optional_int(name, inline, argv, i, command_missing, 90)?;
            args.prune_metrics = Some(value);
            return Ok(());
        }
        (Some("config"), "--dead-only") => {
            reject_inline_flag(name, inline)?;
            args.dead_only = true;
            return Ok(());
        }
        (Some("config"), "--path") => {
            let raw = value_after(name, inline, argv, i)?;
            args.export_path = Some(raw);
            return Ok(());
        }
        (Some("config"), "--model") => {
            let raw = value_after(name, inline, argv, i)?;
            args.export_model = Some(raw);
            return Ok(());
        }
        (Some("test"), "--model") => {
            let raw = value_after(name, inline, argv, i)?;
            args.probe_model = Some(raw);
            return Ok(());
        }
        (Some("serve"), "--stop") => {
            reject_inline_flag(name, inline)?;
            args.serve_action = Some("stop".to_string());
            return Ok(());
        }
        (Some("serve"), "--status") => {
            reject_inline_flag(name, inline)?;
            args.serve_action = Some("status".to_string());
            return Ok(());
        }
        (Some("serve"), "--host") => {
            let raw = value_after(name, inline, argv, i)?;
            args.serve_host = Some(raw);
            return Ok(());
        }
        (Some("serve"), "--port") => {
            let raw = value_after(name, inline, argv, i)?;
            args.serve_port = Some(parse_int(name, &raw)?);
            return Ok(());
        }
        (Some("agent"), "--interval") => {
            let raw = value_after(name, inline, argv, i)?;
            args.watch_interval = Some(parse_int(name, &raw)?);
            return Ok(());
        }
        (Some("agent"), "--runs") => {
            let raw = value_after(name, inline, argv, i)?;
            args.watch_runs = Some(parse_int(name, &raw)?);
            return Ok(());
        }
        (Some("agent"), "--lines") => {
            let value = optional_int(name, inline, argv, i, command_missing, 20)?;
            args.agent_log = Some(value);
            return Ok(());
        }
        (Some("debug"), "--clear") => {
            reject_inline_flag(name, inline)?;
            args.debug_clear = true;
            return Ok(());
        }
        (Some("debug"), "--notify") => {
            reject_inline_flag(name, inline)?;
            args.test_notify = true;
            return Ok(());
        }
        (Some("debug"), "--report") => {
            let value = optional_value(inline, argv, i, command_missing).unwrap_or_default();
            args.report_bug = Some(value);
            return Ok(());
        }
        (Some("update"), "--check") => {
            reject_inline_flag(name, inline)?;
            args.check_only = true;
            return Ok(());
        }
        _ => {}
    }

    match name {
        // Глобальные опции.
        "--version" => {
            reject_inline_flag(name, inline)?;
            args.version = true;
        }
        "--yes" => {
            reject_inline_flag(name, inline)?;
            args.yes = true;
        }
        "--no-telemetry" => {
            reject_inline_flag(name, inline)?;
            args.no_telemetry = true;
        }
        "--config" => args.config = Some(value_after(name, inline, argv, i)?),
        "--key" => args.key = Some(value_after(name, inline, argv, i)?),
        "--base-url" => args.base_url = Some(value_after(name, inline, argv, i)?),

        // Плоские флаги прежних версий (и опции команд с тем же смыслом).
        "--sync" => {
            reject_inline_flag(name, inline)?;
            args.sync = true;
        }
        "--report" => {
            reject_inline_flag(name, inline)?;
            args.report = true;
        }
        "--test" => {
            reject_inline_flag(name, inline)?;
            args.test = true;
        }
        "--probe-model" => args.probe_model = Some(value_after(name, inline, argv, i)?),
        "--probe-budget" => {
            let value = optional_int(
                name,
                inline,
                argv,
                i,
                command_missing,
                crate::guard::DEFAULT_BUDGET as i64,
            )?;
            args.probe_budget = Some(value);
        }
        "--probe-reset" => {
            reject_inline_flag(name, inline)?;
            args.probe_reset = true;
        }
        "--top" => {
            let value = optional_int(name, inline, argv, i, command_missing, 10)?;
            args.top = Some(value);
        }
        "--sort" => {
            let raw = value_after(name, inline, argv, i)?;
            check_choice_static(name, &raw, &SORT_CHOICES)?;
            args.sort = Some(raw);
        }
        "--trend" => args.trend = Some(value_after(name, inline, argv, i)?),
        "--stats" => {
            reject_inline_flag(name, inline)?;
            args.stats = true;
        }
        "--json" => {
            let value = optional_value(inline, argv, i, command_missing).unwrap_or_default();
            args.json = Some(value);
        }
        "--export-html" => {
            let value = optional_value(inline, argv, i, command_missing).unwrap_or_default();
            args.export_html = Some(value);
        }
        "--export-csv" => {
            let value = optional_value(inline, argv, i, command_missing).unwrap_or_default();
            args.export_csv = Some(value);
        }
        "--history" => args.history = Some(value_after(name, inline, argv, i)?),
        "--diff" => {
            reject_inline_flag(name, inline)?;
            args.diff = true;
        }
        "--bench" => args.bench = Some(value_after(name, inline, argv, i)?),
        "--compare" => {
            let first = value_after(name, inline, argv, i)?;
            let second = value_after(name, None, argv, i)?;
            args.compare = Some(vec![first, second]);
        }
        "--speed" => args.speed = Some(value_after(name, inline, argv, i)?),
        "--serve" => {
            reject_inline_flag(name, inline)?;
            args.serve = true;
        }
        "--serve-host" => args.serve_host = Some(value_after(name, inline, argv, i)?),
        "--serve-port" => {
            let raw = value_after(name, inline, argv, i)?;
            args.serve_port = Some(parse_int(name, &raw)?);
        }
        "--config-check" => {
            reject_inline_flag(name, inline)?;
            args.config_check = true;
        }
        "--prune-backups" => {
            let value = optional_int(name, inline, argv, i, command_missing, 30)?;
            args.prune_backups = Some(value);
        }
        "--prune-metrics" => {
            let value = optional_int(name, inline, argv, i, command_missing, 90)?;
            args.prune_metrics = Some(value);
        }
        "--test-notify" => {
            reject_inline_flag(name, inline)?;
            args.test_notify = true;
        }
        "--debug-log" => {
            let value = optional_int(name, inline, argv, i, command_missing, 40)?;
            args.debug_log = Some(value);
        }
        "--debug-clear" => {
            reject_inline_flag(name, inline)?;
            args.debug_clear = true;
        }
        "--settings" => {
            let mut values: Vec<String> = Vec::new();
            if let Some(value) = inline {
                values.push(value.to_string());
            }
            while *i + 1 < argv.len() {
                let next = &argv[*i + 1];
                if next == "--" || (next.starts_with('-') && next != "-") {
                    break;
                }
                if command_missing && is_command(next) {
                    break;
                }
                *i += 1;
                values.push(next.clone());
            }
            args.settings = Some(values);
        }
        "--schedule" => {
            let raw = value_after(name, inline, argv, i)?;
            check_choice_static(name, &raw, &SCHEDULE_CHOICES)?;
            args.schedule = Some(raw);
        }
        "--fuzzy" => args.fuzzy = Some(value_after(name, inline, argv, i)?),
        "--filter" => args.filter = Some(value_after(name, inline, argv, i)?),
        "--info" => args.info = Some(value_after(name, inline, argv, i)?),
        "--lifetime" => {
            reject_inline_flag(name, inline)?;
            args.lifetime = true;
        }
        "--tag" => {
            let first = value_after(name, inline, argv, i)?;
            let second = value_after(name, None, argv, i)?;
            args.tag = Some(vec![first, second]);
        }
        "--watch" => {
            reject_inline_flag(name, inline)?;
            args.watch = true;
        }
        "--watch-interval" => {
            let raw = value_after(name, inline, argv, i)?;
            args.watch_interval = Some(parse_int(name, &raw)?);
        }
        "--watch-runs" => {
            let raw = value_after(name, inline, argv, i)?;
            args.watch_runs = Some(parse_int(name, &raw)?);
        }
        "--daemon" => {
            reject_inline_flag(name, inline)?;
            args.daemon = true;
        }
        "--every" => {
            let raw = value_after(name, inline, argv, i)?;
            args.every = Some(parse_int(name, &raw)?);
        }
        "--once" => {
            reject_inline_flag(name, inline)?;
            args.once = true;
        }
        "--anomalies" => {
            reject_inline_flag(name, inline)?;
            args.anomalies = true;
        }
        "--group-by-owner" => {
            reject_inline_flag(name, inline)?;
            args.group_by_owner = true;
        }
        "--webhook" => args.webhook = Some(value_after(name, inline, argv, i)?),
        "--update" => {
            reject_inline_flag(name, inline)?;
            args.update = true;
        }
        "--update-check" => {
            reject_inline_flag(name, inline)?;
            args.update_check = true;
        }
        "--source" => {
            let raw = value_after(name, inline, argv, i)?;
            check_choice_static(name, &raw, &SOURCE_CHOICES)?;
            args.source = raw;
        }
        "--ide-cache" => args.ide_cache = Some(value_after(name, inline, argv, i)?),
        "--catalog-json" => {
            let value = optional_value(inline, argv, i, command_missing).unwrap_or_default();
            args.catalog_json = Some(value);
        }
        "--list-agents" => {
            reject_inline_flag(name, inline)?;
            args.list_agents = true;
        }
        "--export-agent" => {
            let raw = value_after(name, inline, argv, i)?;
            // Python: tuple(agents.targets()) + ("all",).
            let choices = agent_choices();
            check_choice(name, &raw, &choices)?;
            args.export_agent = Some(raw);
        }
        "--export-path" => args.export_path = Some(value_after(name, inline, argv, i)?),
        "--export-model" => args.export_model = Some(value_after(name, inline, argv, i)?),
        "--api-key" => args.api_key = Some(value_after(name, inline, argv, i)?),
        "--setup" => {
            reject_inline_flag(name, inline)?;
            args.setup = true;
        }
        "--agent" => {
            let raw = value_after(name, inline, argv, i)?;
            let choices = agent_choices();
            check_choice(name, &raw, &choices)?;
            args.agents.get_or_insert_with(Vec::new).push(raw);
        }
        "--dry-run" => {
            reject_inline_flag(name, inline)?;
            args.dry_run = true;
        }
        "--doctor" => {
            reject_inline_flag(name, inline)?;
            args.doctor = true;
        }
        "--uninstall" => {
            reject_inline_flag(name, inline)?;
            args.uninstall = true;
        }
        "--restore-config" => {
            reject_inline_flag(name, inline)?;
            args.restore_config = true;
        }
        "--keep-cache" => {
            reject_inline_flag(name, inline)?;
            args.keep_cache = true;
        }
        "--diag" => {
            reject_inline_flag(name, inline)?;
            args.diag = true;
        }
        "--report-bug" => {
            let value = optional_value(inline, argv, i, command_missing).unwrap_or_default();
            args.report_bug = Some(value);
        }
        _ => return Err(format!("unrecognized arguments: {name}")),
    }
    Ok(())
}
