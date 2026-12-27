//! Команды, которым нужен разобранный конфиг OpenCode.

use std::path::Path;

use super::helpers;
use super::parser::Args;
use crate::alerts;
use crate::app::AppPaths;
use crate::catalog;
use crate::commands;
use crate::config::{self, ConfigData};
use crate::dashboard;
use crate::export;
use crate::metrics;
use crate::render;
use crate::sync;
use crate::utils::{self, Paint};

/// Прочитать конфиг или показать понятную ошибку с откатом к бэкапу.
pub fn load(paint: &Paint, paths: &AppPaths) -> Option<ConfigData> {
    if !paths.config.is_file() {
        println!(
            "{}",
            paint.red(&format!("конфиг не найден: {}", paths.config.display()))
        );
        println!("{}", paint.dim("  проверены пути:"));
        for path in helpers::searched_paths() {
            println!("{}", paint.dim(&format!("    {}", path.display())));
        }
        println!(
            "{}",
            paint.dim(
                "  укажи путь вручную: rb-tui --config <файл> или переменной RB_TUI_CONFIG"
            )
        );
        helpers::fail(paint, "  без конфига OpenCode работать не с чем");
        return None;
    }
    match config::load_config(&paths.config) {
        Ok(data) => Some(data),
        Err(error) => {
            let (ok, message) = sync::auto_rollback(paths);
            if ok {
                println!(
                    "{}",
                    paint.yellow(&format!("конфиг был сломан, откатился к {message}"))
                );
                match config::load_config(&paths.config) {
                    Ok(data) => Some(data),
                    Err(second) => {
                        helpers::fail(
                            paint,
                            &format!("после отката всё ещё не читается: {second}"),
                        );
                        None
                    }
                }
            } else {
                helpers::fail(
                    paint,
                    &format!("не смог разобрать конфиг: {error} ({message})"),
                );
                None
            }
        }
    }
}

/// Выполнить команды, зависящие от конфига и метрик.
pub fn dispatch(
    paint: &Paint,
    paths: &AppPaths,
    args: &Args,
    base: &str,
    key: Option<&str>,
) -> Option<i32> {
    if args.diff {
        println!("{}", config::diff_with_last_backup(paths));
        return Some(0);
    }

    if args.config_check {
        for issue in config::config_check(&paths.config, &paths.state()) {
            println!("  {issue}");
        }
        return Some(0);
    }

    if let Some(model) = &args.info {
        let data = metrics::load_metrics(&paths.metrics_history());
        helpers::print_block(&render::render_info(paint, model, &data));
        return Some(0);
    }

    if let Some(model) = &args.history {
        let data = metrics::load_metrics(&paths.metrics_history());
        helpers::print_block(&render::render_history_ascii(paint, model, &data, 30));
        return Some(0);
    }

    if let Some(model) = &args.trend {
        let entries = metrics::load_history(
            &paths.metrics_history(),
            &paths.metrics_log(),
            Some(model),
            Some(40),
        );
        helpers::print_block(&render::render_trend(paint, model, &entries, 40));
        return Some(0);
    }

    if args.lifetime {
        let data = metrics::load_metrics(&paths.metrics_history());
        helpers::print_block(&render::render_lifetime(paint, &data));
        return Some(0);
    }

    if args.anomalies {
        let data = metrics::load_metrics(&paths.metrics_history());
        helpers::print_block(&render::render_anomalies(paint, &data));
        return Some(0);
    }

    if args.stats {
        let data = metrics::load_metrics(&paths.metrics_history());
        helpers::print_block(&render::render_stats(paint, &data));
        return Some(0);
    }

    if let Some(top) = args.top {
        let data = metrics::load_metrics(&paths.metrics_history());
        let sort_by = args.sort.as_deref().unwrap_or("ttft");
        let n = top.max(0) as usize;
        helpers::print_block(&render::render_top(paint, &data, n, sort_by));
        return Some(0);
    }

    if args.json.is_some() {
        return Some(run_export(paint, paths, args.json.as_deref(), "json"));
    }

    if args.export_html.is_some() {
        return Some(run_export(paint, paths, args.export_html.as_deref(), "html"));
    }

    if args.export_csv.is_some() {
        return Some(run_export(paint, paths, args.export_csv.as_deref(), "csv"));
    }

    if args.group_by_owner {
        let data = metrics::load_metrics(&paths.metrics_history());
        let owned = sync::load_catalog_owned(&paths.state());
        helpers::print_block(&render::render_grouped_by_owner(paint, &data, Some(&owned)));
        return Some(0);
    }

    if let Some(tag) = &args.tag {
        if let (Some(model), Some(value)) = (tag.first(), tag.get(1)) {
            helpers::set_tag(paths, model, value);
            println!("  тег '{value}' установлен для {model}");
        }
        return Some(0);
    }

    if args.serve {
        let host = args
            .serve_host
            .as_deref()
            .filter(|value| !value.is_empty())
            .unwrap_or(dashboard::DEFAULT_HOST);
        let port = helpers::port_option(args.serve_port).unwrap_or(dashboard::DEFAULT_PORT);
        dashboard::serve(paths, host, port);
        return Some(0);
    }

    if let Some(query) = &args.fuzzy {
        let data = metrics::load_metrics(&paths.metrics_history());
        commands::cmd_fuzzy(query, &data);
        return Some(0);
    }

    if let Some(tag) = &args.filter {
        let data = metrics::load_metrics(&paths.metrics_history());
        match catalog::fetch(
            &args.source,
            Some(base),
            key,
            helpers::ide_cache(args),
        ) {
            Ok(found) => {
                let tags = utils::load_tags(&paths.cache);
                helpers::print_block(&render::render_filtered(
                    paint,
                    &found.models,
                    Some(tag),
                    &data,
                    &tags,
                ));
            }
            Err(err) => {
                println!("{}", paint.red(&format!("каталог недоступен: {err}")));
            }
        }
        return Some(0);
    }

    if let Some(model) = &args.bench {
        let key = match helpers::require_key(paint, key) {
            Ok(value) => value,
            Err(code) => return Some(code),
        };
        let models = vec![model.clone()];
        helpers::run_probe_command(paths, 3, &models, || {
            commands::cmd_bench(base, &key, model);
        });
        return Some(0);
    }

    if let Some(pair) = &args.compare {
        let key = match helpers::require_key(paint, key) {
            Ok(value) => value,
            Err(code) => return Some(code),
        };
        let models = pair.clone();
        let first = pair.first().cloned().unwrap_or_default();
        let second = pair.get(1).cloned().unwrap_or_default();
        helpers::run_probe_command(paths, 6, &models, || {
            commands::cmd_compare(base, &key, &first, &second);
        });
        return Some(0);
    }

    if let Some(model) = &args.speed {
        let key = match helpers::require_key(paint, key) {
            Ok(value) => value,
            Err(code) => return Some(code),
        };
        let models = vec![model.clone()];
        helpers::run_probe_command(paths, 1, &models, || {
            commands::cmd_speed(base, &key, model);
        });
        return Some(0);
    }

    if let Some(url) = &args.webhook {
        let data = metrics::load_metrics(&paths.metrics_history());
        let format = alerts::webhook_format(url);
        let payload = alerts::build_webhook_payload(&data, format);
        let ok = alerts::send_webhook(url, &payload, 2);
        println!(
            "{}",
            if ok {
                paint.green("вебхук отправлен")
            } else {
                paint.red("ошибка вебхука")
            }
        );
        return Some(0);
    }

    if args.watch {
        let key = match helpers::require_key(paint, key) {
            Ok(value) => value,
            Err(code) => return Some(code),
        };
        let interval = args.watch_interval.unwrap_or(300).max(0) as u64;
        let runs = args.watch_runs.unwrap_or(0).max(0) as u32;
        let source = args.source.clone();
        let ide = args.ide_cache.clone();
        let fetch = || {
            catalog::fetch(
                &source,
                Some(base),
                Some(&key),
                ide.as_deref().map(Path::new),
            )
            .map(|found| found.models)
        };
        commands::cmd_watch(
            paths,
            base,
            &key,
            interval,
            runs,
            args.probe_budget,
            Some(&fetch),
        );
        return Some(0);
    }

    None
}

fn run_export(paint: &Paint, paths: &AppPaths, raw: Option<&str>, kind: &str) -> i32 {
    let raw = raw.unwrap_or("");
    let file = if raw.is_empty() { None } else { Some(raw) };
    let data = metrics::load_metrics(&paths.metrics_history());
    let result = match kind {
        "html" => export::export_html(&data, file.map(Path::new)),
        "csv" => export::export_csv(&data, file.map(Path::new)),
        _ => export::export_json(&data, file.map(Path::new)),
    };
    match result {
        Ok(out) => {
            if file.is_some() {
                println!("  экспорт: {out}");
            } else {
                helpers::print_block(&out);
            }
            0
        }
        Err(error) => helpers::fail(paint, &format!("  {error}")),
    }
}
