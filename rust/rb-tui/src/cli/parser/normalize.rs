//! Позиционные аргументы команд и нормализация в плоские атрибуты.

use super::{
    check_choice_static, parse_int, Args, AGENT_ACTIONS, CONFIG_ACTIONS, SERVE_ACTIONS, STATS_VIEWS,
};

pub(super) fn assign_positionals(
    args: &mut Args,
    cmd: Option<&str>,
    positionals: &[String],
) -> Result<(), String> {
    let extra = |rest: &[String]| -> Result<(), String> {
        if rest.is_empty() {
            Ok(())
        } else {
            Err(format!("unrecognized arguments: {}", rest.join(" ")))
        }
    };
    match cmd {
        None => extra(positionals),
        Some("config") => {
            if let Some(first) = positionals.first() {
                check_choice_static("ACTION", first, &CONFIG_ACTIONS)?;
                args.action = Some(first.clone());
                args.args = Some(positionals[1..].to_vec());
            } else {
                args.args = Some(Vec::new());
            }
            Ok(())
        }
        Some("stats") => {
            if let Some(first) = positionals.first() {
                check_choice_static("ВИД", first, &STATS_VIEWS)?;
                args.view = Some(first.clone());
            }
            if let Some(second) = positionals.get(1) {
                args.value = Some(second.clone());
            }
            extra(positionals.get(2..).unwrap_or(&[]))
        }
        Some("serve") => {
            if let Some(first) = positionals.first() {
                check_choice_static("ACTION", first, &SERVE_ACTIONS)?;
                args.action = Some(first.clone());
            }
            extra(positionals.get(1..).unwrap_or(&[]))
        }
        Some("agent") => {
            if let Some(first) = positionals.first() {
                check_choice_static("ACTION", first, &AGENT_ACTIONS)?;
                args.action = Some(first.clone());
            }
            if let Some(second) = positionals.get(1) {
                args.count = Some(parse_int("N", second)?);
            }
            extra(positionals.get(2..).unwrap_or(&[]))
        }
        Some("debug") => {
            if let Some(first) = positionals.first() {
                args.count = Some(parse_int("N", first)?);
            }
            extra(positionals.get(1..).unwrap_or(&[]))
        }
        Some("probe") => {
            let Some(first) = positionals.first() else {
                return Err("the following arguments are required: MODEL".to_string());
            };
            args.model = Some(first.clone());
            extra(positionals.get(1..).unwrap_or(&[]))
        }
        Some("bench") => {
            let Some(first) = positionals.first() else {
                return Err("the following arguments are required: MODEL".to_string());
            };
            args.model = Some(first.clone());
            if let Some(second) = positionals.get(1) {
                args.other = Some(second.clone());
            }
            extra(positionals.get(2..).unwrap_or(&[]))
        }
        Some(_) => extra(positionals),
    }
}

/// Команда -> плоские атрибуты, которые читает диспетчер.
pub(super) fn normalize(args: &mut Args) {
    let Some(cmd) = args.command.clone() else {
        return;
    };
    match cmd.as_str() {
        "sync" | "report" | "test" | "doctor" | "setup" | "uninstall" | "diag" | "models" => {
            match cmd.as_str() {
                "sync" => args.sync = true,
                "report" => args.report = true,
                "test" => args.test = true,
                "doctor" => args.doctor = true,
                "setup" => args.setup = true,
                "uninstall" => args.uninstall = true,
                "diag" => args.diag = true,
                "models" => args.models = true,
                _ => {}
            }
        }
        "probe" => {
            args.probe_model = args.model.clone();
        }
        "bench" => {
            if args.speed_only {
                args.speed = args.model.clone();
            } else if let Some(other) = args.other.clone() {
                if let Some(model) = args.model.clone() {
                    args.compare = Some(vec![model, other]);
                }
            } else {
                args.bench = args.model.clone();
            }
        }
        "stats" => {
            let quiet = args.json.is_some()
                || args.export_html.is_some()
                || args.export_csv.is_some()
                || args.webhook.is_some();
            let view = match args.view.clone() {
                Some(view) => Some(view),
                None if quiet => None,
                None => Some("summary".to_string()),
            };
            match view.as_deref() {
                Some("summary") => args.stats = true,
                Some("top") => {
                    args.top = match args.value.as_deref().filter(|value| !value.is_empty()) {
                        Some(value) => value.trim().parse::<i64>().ok(),
                        None => Some(10),
                    };
                }
                Some("owners") => args.group_by_owner = true,
                Some("search") => args.fuzzy = args.value.clone(),
                Some("history") => args.history = args.value.clone(),
                Some("trend") => args.trend = args.value.clone(),
                Some("info") => args.info = args.value.clone(),
                Some("filter") => args.filter = args.value.clone(),
                Some("lifetime") => args.lifetime = true,
                Some("anomalies") => args.anomalies = true,
                _ => {}
            }
        }
        "serve" => {
            args.serve = true;
            if args.serve_action.is_none() {
                args.serve_action =
                    Some(args.action.clone().unwrap_or_else(|| "start".to_string()));
            }
        }
        "agent" => {
            let action = args.action.clone().unwrap_or_else(|| "status".to_string());
            match action.as_str() {
                "status" => args.schedule = Some("status".to_string()),
                "cycle" => {
                    args.daemon = true;
                    args.once = true;
                }
                "run" => args.daemon = true,
                "watch" => args.watch = true,
                "log" => {
                    if args.agent_log.is_none() {
                        args.agent_log = Some(args.count.unwrap_or(20));
                    }
                }
                "install" | "remove" => args.schedule = Some(action.clone()),
                _ => {}
            }
        }
        "config" => {
            let action = args.action.clone().unwrap_or_else(|| "check".to_string());
            match action.as_str() {
                "check" => args.config_check = true,
                "settings" => {
                    if args.settings.is_none() {
                        args.settings = Some(args.args.clone().unwrap_or_default());
                    }
                }
                "prune" => {
                    if args.prune_backups.is_none() && args.prune_metrics.is_none() {
                        args.prune_backups = Some(30);
                        args.prune_metrics = Some(90);
                    }
                }
                "prune-unstable" => args.prune_unstable = true,
                "normalize-names" => args.normalize_names = true,
                "tag" => {
                    args.tag = Some(args.args.clone().unwrap_or_default());
                }
                "agents" => args.list_agents = true,
                "telemetry-dump" => args.telemetry_dump = true,
                "telemetry-send" => args.telemetry_send = true,
                "export" => {
                    args.export_agent = Some(
                        args.args
                            .as_ref()
                            .and_then(|items| items.first())
                            .cloned()
                            .unwrap_or_else(|| "all".to_string()),
                    );
                }
                _ => {}
            }
        }
        "update" => {
            if args.check_only {
                args.update_check = true;
            } else {
                args.update = true;
            }
        }
        "debug" => {
            if !(args.debug_clear || args.test_notify || args.report_bug.is_some()) {
                args.debug_log = match args.count {
                    Some(count) if count != 0 => Some(count),
                    _ => Some(40),
                };
            }
        }
        "version" => args.version = true,
        _ => {}
    }
}
