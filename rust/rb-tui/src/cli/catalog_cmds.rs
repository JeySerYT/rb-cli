//! Команды каталога, экспорта и управления процессом дашборда.

use std::io;
use std::path::Path;

use chrono::Local;
use serde_json::json;

use super::helpers;
use super::parser::Args;
use crate::app::AppPaths;
use crate::catalog;
use crate::console;
use crate::dashboard;
use crate::uninstall;
use crate::utils::Paint;
use crate::{agents, picker, status};

/// Команды до чтения конфига: `models`, `uninstall`, экспорт каталога и
/// `serve stop/status`.
pub fn dispatch(paint: &Paint, paths: &AppPaths, args: &Args) -> Option<i32> {
    if args.models {
        return Some(run_models(paint, paths, args));
    }

    if args.uninstall {
        let options = uninstall::RunOptions {
            restore: args.restore_config,
            keep_cache: args.keep_cache,
            dry_run: args.dry_run,
            yes: args.yes,
            interactive: None,
        };
        let mut out = io::stdout();
        let (_lines, code) = uninstall::run(paths, options, *paint, &mut out);
        if code != 0 {
            console::wait_before_exit(helpers::WAIT_MESSAGE);
        }
        return Some(code);
    }

    if args.catalog_json.is_some()
        || args
            .export_agent
            .as_deref()
            .is_some_and(|value| !value.is_empty())
    {
        return Some(run_export(paint, paths, args));
    }

    if args.serve && matches!(args.serve_action.as_deref(), Some("stop") | Some("status")) {
        return Some(run_serve_control(paint, paths, args));
    }

    None
}

fn run_models(paint: &Paint, paths: &AppPaths, args: &Args) -> i32 {
    let (settings_map, _cfg_models) = helpers::optional_config(paths);
    let (base, key) = helpers::base_and_key(paths, &settings_map);
    let catalog = match catalog::fetch(
        &args.source,
        Some(&base),
        key.as_deref(),
        helpers::ide_cache(args),
    ) {
        Ok(catalog) => catalog,
        Err(err) => return helpers::fail(paint, &format!("  каталог недоступен: {err}")),
    };
    let live = catalog.models;
    let mut report = None;
    if status::enabled() {
        report = status::refresh_if_due(
            paths,
            args.models_json,
            &live,
            Local::now(),
            std::time::Duration::from_secs(status::TIMEOUT_SECONDS),
        );
    }
    let live_report = report
        .as_ref()
        .filter(|item| item.ok)
        .map(picker::Report::from_status);
    let (primary, small) = picker::choose(&live, live_report.as_ref());
    let show_all = args.models_all;
    let rows = picker::rank(&live, live_report.as_ref(), show_all);

    if args.models_json {
        let payload = json!({
            "count": live.len(),
            "primary": primary,
            "small_model": small,
            "status": report.as_ref().map(|item| item.to_value()),
            "models": rows.iter().map(|row| row.to_dict()).collect::<Vec<_>>(),
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_string())
        );
        return 0;
    }

    println!("{}", paint.bold("  МОДЕЛИ REFORMBOSS"));
    let status_text = if report.is_some() {
        status::status_line(report.as_ref(), Local::now())
    } else {
        "статус: нет данных".to_string()
    };
    println!(
        "{}",
        paint.dim(&format!(
            "  каталог: {} моделей   {status_text}",
            live.len()
        ))
    );
    println!();
    let limit = args
        .limit
        .filter(|value| *value > 0)
        .unwrap_or(20)
        .max(1) as usize;
    for line in picker::explain(&live, live_report.as_ref(), limit, show_all) {
        println!("  {line}");
    }
    if !show_all && rows.len() < live.len() {
        println!(
            "{}",
            paint.dim(&format!(
                "  скрыто недоступных: {} (показать: rb-tui models --all)",
                live.len() - rows.len()
            ))
        );
    }
    println!();
    if let Some(primary) = primary {
        println!("  {}  model: reformboss/{primary}", paint.green("выбор"));
    }
    if let Some(small) = small {
        println!(
            "  {}  small_model: reformboss/{small}",
            paint.dim("малая")
        );
    }
    if report.as_ref().map(|item| !item.ok).unwrap_or(true) {
        println!(
            "{}",
            paint.dim("  статус недоступен: выбор без uptime и скорости, только по семейству")
        );
    }
    0
}

fn run_export(paint: &Paint, paths: &AppPaths, args: &Args) -> i32 {
    let (settings_map, _cfg_models) = helpers::optional_config(paths);
    let (base, key) = helpers::base_and_key(paths, &settings_map);
    let catalog = match catalog::fetch(
        &args.source,
        Some(&base),
        key.as_deref(),
        helpers::ide_cache(args),
    ) {
        Ok(catalog) => catalog,
        Err(err) => return helpers::fail(paint, &format!("  каталог недоступен: {err}")),
    };
    let live = catalog.models;

    if let Some(target_path) = &args.catalog_json {
        let meta = catalog.meta.to_json();
        let payload = json!({
            "source": meta.get("source").cloned().unwrap_or(serde_json::Value::Null),
            "path": meta.get("path").cloned().unwrap_or(serde_json::Value::Null),
            "fetched_at": meta.get("fetched_at").cloned().unwrap_or(serde_json::Value::Null),
            "count": live.len(),
            "models": catalog.details.iter().map(|detail| detail.to_json()).collect::<Vec<_>>(),
        });
        let text = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_string())
            + "\n";
        if target_path.is_empty() {
            print!("{text}");
        } else {
            if let Err(error) = agents::write_output(&text, Some(Path::new(target_path))) {
                return helpers::fail(paint, &format!("  {error}"));
            }
            println!("  экспорт: {target_path}");
        }
        return 0;
    }

    let api_key = args.api_key.as_deref();
    let export_path = args
        .export_path
        .as_deref()
        .filter(|value| !value.is_empty());
    if api_key.is_some_and(|value| !value.is_empty()) && export_path.is_none() {
        return helpers::fail(
            paint,
            "  --api-key требует --path: конфиг с ключом в консоль не печатаю",
        );
    }
    let target = args.export_agent.as_deref().unwrap_or_default();
    let primary = args.export_model.as_deref();
    let path = export_path.map(Path::new);
    let rendered = if target == "all" {
        match agents::render_all(&catalog.details, &base, api_key, primary) {
            Ok(rendered) => agents::write_many(&rendered, path),
            Err(error) => Err(error),
        }
    } else {
        match agents::render(target, &catalog.details, &base, api_key, primary) {
            Ok(text) => agents::write_output(&text, path),
            Err(error) => Err(error),
        }
    };
    let out = match rendered {
        Ok(out) => out,
        Err(error) => return helpers::fail(paint, &format!("  {error}")),
    };
    if let Some(export_path) = export_path {
        println!("  экспорт: {export_path}");
    } else {
        print!("{out}");
        if !out.ends_with('\n') {
            println!();
        }
    }
    0
}

fn run_serve_control(paint: &Paint, paths: &AppPaths, args: &Args) -> i32 {
    let host = args
        .serve_host
        .as_deref()
        .filter(|value| !value.is_empty());
    let port = helpers::port_option(args.serve_port);
    if args.serve_action.as_deref() == Some("stop") {
        let (ok, message) = dashboard::stop_serve(paths, host, port);
        let text = format!("  {message}");
        println!(
            "{}",
            if ok {
                paint.green(&text)
            } else {
                paint.yellow(&text)
            }
        );
        return if ok { 0 } else { 1 };
    }
    let info = dashboard::serve_status(paths, host, port);
    if info.running {
        let uptime = info.uptime.unwrap_or(0);
        let mins = uptime / 60;
        let secs = uptime % 60;
        let pid = info
            .pid
            .map(|value| value.to_string())
            .unwrap_or_else(|| "None".to_string());
        println!(
            "{}",
            paint.green(&format!(
                "  дашборд работает: {} (pid {pid}, {mins}м {secs}с)",
                info.url
            ))
        );
    } else {
        println!(
            "{}",
            paint.yellow(&format!("  дашборд не работает: {} свободен", info.url))
        );
    }
    0
}

