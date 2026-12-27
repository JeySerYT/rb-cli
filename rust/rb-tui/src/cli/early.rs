//! Простые команды, которые выполняются до чтения конфига OpenCode.

use std::path::Path;

use super::helpers::{self, print_block};
use super::parser::Args;
use crate::alerts;
use crate::app::AppPaths;
use crate::commands;
use crate::config;
use crate::crash;
use crate::debug;
use crate::guard;
use crate::metrics;
use crate::settings::Settings;
use crate::telemetry;
use crate::update;
use crate::utils::{self, Paint};
use crate::agent;

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Выполнить команды из ранней части `main()`.
///
/// Возвращает `Some(код)` для обработанной команды и `None`, если дальше
/// нужен разбор конфига и каталога.
pub fn dispatch(paint: &Paint, paths: &AppPaths, args: &Args) -> Option<i32> {
    if args.version {
        println!("rb-tui v{VERSION}");
        return Some(0);
    }

    if args.diag {
        print_block(&crash::diagnostics_text(paths));
        return Some(0);
    }

    if let Some(file) = &args.report_bug {
        let path = if file.is_empty() {
            None
        } else {
            Some(Path::new(file))
        };
        if let Err(error) = crash::send_report(&paths.cache, path) {
            return Some(helpers::fail(paint, &format!("  {error}")));
        }
        return Some(0);
    }

    if args.update_check {
        match update::check() {
            Ok((current, latest, newer)) => {
                if newer {
                    println!(
                        "{}",
                        paint.yellow(&format!("  есть новая версия: v{current} → v{latest}"))
                    );
                    println!("{}", paint.dim("  обновить: rb-tui update"));
                } else {
                    println!(
                        "{}",
                        paint.green(&format!("  уже последняя версия: v{current}"))
                    );
                }
            }
            Err(error) => return Some(helpers::fail(paint, &format!("  {error}"))),
        }
        return Some(0);
    }

    if args.update {
        if let Err(error) = update::update(false, |msg| println!("{msg}")) {
            return Some(helpers::fail(paint, &format!("  {error}")));
        }
        return Some(0);
    }

    if let Some(limit) = args.debug_log {
        let info = debug::paths_map();
        println!("  папка отладки: {}", info.dir.display());
        println!("  размер: {} байт", debug::size_bytes());
        let lines = debug::tail(limit.max(1) as usize);
        if lines.is_empty() {
            println!("{}", paint.dim("  журнал пока пуст"));
        } else {
            println!();
            for line in lines {
                println!("  {line}");
            }
        }
        return Some(0);
    }

    if let Some(limit) = args.agent_log.filter(|value| *value != 0) {
        let lines = agent::tail(paths, limit.max(1) as usize);
        println!("  {}", paths.agent_log().display());
        if lines.is_empty() {
            println!(
                "{}",
                paint.dim(
                    "  агент ещё ничего не писал: запусти `rb-tui agent install` или `rb-tui agent cycle`"
                )
            );
        } else {
            println!();
            for line in lines {
                println!("  {}", line.trim_end_matches('\n'));
            }
        }
        return Some(0);
    }

    if args.debug_clear {
        let removed = debug::clear();
        println!(
            "{}",
            paint.green(&format!("  журналы отладки очищены: файлов {removed}"))
        );
        return Some(0);
    }

    if let Some(tokens) = &args.settings {
        let path = paths.settings();
        let mut settings = Settings::load(&path);
        for token in tokens {
            let Some((key, raw)) = token.split_once('=') else {
                return Some(helpers::fail(
                    paint,
                    &format!("  формат ключ=значение, а не '{token}'"),
                ));
            };
            match settings.set_value(key.trim(), raw) {
                Ok(message) => {
                    println!("{}", paint.green(&format!("  {message}")));
                    let _ = settings.save(&path);
                }
                Err(message) => {
                    println!("{}", paint.red(&format!("  {message}")));
                    return Some(0);
                }
            }
        }
        println!("{}", paint.bold("  НАСТРОЙКИ rb-tui"));
        println!("{}", settings.summary_lines().join("\n"));
        return Some(0);
    }

    if args.telemetry_dump {
        print_block(&telemetry::dump_text(paths, 20));
        return Some(0);
    }

    if args.telemetry_send {
        let (sent, message) = telemetry::flush(paths, false, std::time::Duration::from_secs(10));
        let ok = sent > 0;
        println!(
            "{}",
            if ok {
                paint.green(&format!("  {message}"))
            } else {
                paint.dim(&format!("  {message}"))
            }
        );
        if !ok && !telemetry::endpoint(paths).is_empty() {
            return Some(1);
        }
        return Some(0);
    }

    if args.prune_unstable {
        let (_settings, cfg_models) = helpers::optional_config(paths);
        if cfg_models.is_empty() {
            return Some(helpers::fail(
                paint,
                "  в конфиге нет моделей: прятать нечего (rb-tui config check)",
            ));
        }
        let (ok, _hidden) = commands::hide_weak_models(
            paths,
            &cfg_models,
            None,
            !args.dead_only,
            args.yes,
            args.dry_run,
            None,
        );
        if !ok {
            return Some(1);
        }
        return Some(0);
    }

    if args.normalize_names {
        let settings = Settings::load(&paths.settings());
        match config::normalize_names(&paths.config, &settings) {
            Ok((true, message)) => println!("{}", paint.green(&format!("  {message}"))),
            Ok((false, message)) => {
                println!("{}", paint.red(&format!("  {message}")));
                return Some(1);
            }
            Err(message) => {
                println!("{}", paint.red(&format!("  {message}")));
                return Some(1);
            }
        }
        return Some(0);
    }

    if args.daemon {
        let every = args
            .every
            .filter(|value| *value != 0)
            .unwrap_or(agent::DEFAULT_EVERY as i64)
            .max(0) as u64;
        let probe = args.probe_budget.unwrap_or(agent::DEFAULT_PROBE);
        let code = agent::run(paths, every, probe, args.once, args.once);
        return Some(code);
    }

    commands::notify_update_available(paths, false);

    if args.probe_reset {
        guard::clear_cooldown(&paths.probe_state());
        println!("{}", paint.green("  пауза проб снята"));
        return Some(0);
    }

    if let Some(days) = args.prune_backups {
        let removed = utils::prune_backups(&paths.config, days.max(0) as u64, 0).unwrap_or(0);
        println!("  удалено {removed} бэкапов старше {days} дней");
        return Some(0);
    }

    if let Some(days) = args.prune_metrics {
        let (kept, removed) =
            metrics::prune_history(&paths.metrics_history(), &paths.metrics_log(), days);
        println!("  история: оставлено {kept}, удалено {removed} записей старше {days} дней");
        return Some(0);
    }

    if args.test_notify {
        let report = alerts::test_notify(None);
        if report.ok {
            println!(
                "{}",
                paint.green(&format!("  уведомление показано: {}", report.detail))
            );
        } else {
            println!(
                "{}",
                paint.red(&format!("  уведомление НЕ показано: {}", report.detail))
            );
            alerts::console_alert(
                "rb-tui: проверка уведомлений",
                "Если ты это видишь - desktop-уведомления не работают.",
            );
            println!("  что проверить: {}", alerts::notify_hint(None));
            return Some(1);
        }
        return Some(0);
    }

    super::early_setup::dispatch(paint, paths, args)
}
