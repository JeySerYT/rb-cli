//! Команды CLI, которые работают с пробами, метриками и скрытием моделей.
//!
//! Порт `rb_tui/commands.py`. Пути передаются явно через [`AppPaths`], а
//! вывод идёт в stdout: тесты проверяют возвращаемые значения, не перехватывая
//! консоль. Сетевые функции (`probe_all`, `bench_model`, ...) остаются в
//! `probe.rs`; здесь только цикл, учёт бюджета и печать результатов.

use std::io::{self, IsTerminal, Write};
use std::thread;
use std::time::Duration;

use chrono::Local;
use serde_json::Value;

use crate::api;
use crate::app::AppPaths;
use crate::debug;
use crate::guard;
use crate::metrics::{self, Metrics};
use crate::probe::{self, ProbeThrottled, Row};
use crate::settings::Settings;
use crate::sync::{self, Edits};
use crate::update;
use crate::utils::Paint;

fn paint() -> Paint {
    Paint::new(io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none())
}

/// Проверить cooldown и бюджет до запросов; списание - через `guard::commit`.
pub fn reserve_probes(paths: &AppPaths, count: i64) -> bool {
    let (ok, message) = guard::can_reserve(&paths.probe_state(), count);
    if !ok {
        let prefix = if message.contains("на паузе") {
            "  ⏸ "
        } else {
            "  "
        };
        println!("{}", paint().yellow(&format!("{prefix}{message}")));
        return false;
    }
    true
}

/// Цикл проб: cooldown -> ротация -> порция -> стоп на детекте.
///
/// Возвращает `(results, throttled)`; `results` равен `None`, если пробы на
/// паузе. Метрики пишутся только для реально проверенных моделей.
pub fn run_probe_cycle(
    paths: &AppPaths,
    base: &str,
    key: &str,
    live: &[String],
    budget: Option<i64>,
    progress: bool,
    verbose: bool,
) -> (Option<Vec<Row>>, bool) {
    let mut emit = |line: &str| println!("{line}");
    run_probe_cycle_inner(
        paths,
        base,
        key,
        live,
        budget,
        progress,
        verbose,
        |base, key, models, progress| {
            probe::probe_all(paths, base, key, models, None, None, progress)
        },
        &mut emit,
    )
}

/// То же, что [`run_probe_cycle`], но строки вывода возвращаются вызывающему.
/// Нужно фоновому агенту, чтобы переписать их в `agent.log`.
pub fn run_probe_cycle_capture(
    paths: &AppPaths,
    base: &str,
    key: &str,
    live: &[String],
    budget: Option<i64>,
    progress: bool,
    verbose: bool,
) -> (Option<Vec<Row>>, bool, Vec<String>) {
    let mut lines = Vec::new();
    let (results, throttled) = {
        let mut emit = |line: &str| lines.push(line.to_string());
        run_probe_cycle_inner(
            paths,
            base,
            key,
            live,
            budget,
            progress,
            verbose,
            |base, key, models, progress| {
                probe::probe_all(paths, base, key, models, None, None, progress)
            },
            &mut emit,
        )
    };
    (results, throttled, lines)
}

#[allow(clippy::too_many_arguments)]
fn run_probe_cycle_inner<F>(
    paths: &AppPaths,
    base: &str,
    key: &str,
    live: &[String],
    budget: Option<i64>,
    progress: bool,
    verbose: bool,
    probe_fn: F,
    emit: &mut dyn FnMut(&str),
) -> (Option<Vec<Row>>, bool)
where
    F: FnOnce(&str, &str, &[String], bool) -> Result<Vec<Row>, ProbeThrottled>,
{
    let state_path = paths.probe_state();
    if let Some(line) = guard::cooldown_status_line(&state_path) {
        if verbose {
            emit(&paint().yellow(&format!("  ⏸ {line}")));
        }
        return (None, false);
    }

    let mut budget = budget.unwrap_or(guard::DEFAULT_BUDGET as i64);
    let remaining = guard::daily_remaining(&state_path, None);
    if remaining <= 0 {
        if verbose {
            let limit = guard::daily_budget();
            emit(&paint().yellow(&format!(
                "  суточный лимит проб исчерпан ({limit}), продолжу завтра"
            )));
        }
        let limit = guard::daily_budget().to_string();
        debug::warn(
            "probe",
            "суточный лимит исчерпан",
            &[("limit", &limit)],
        );
        return (Some(Vec::new()), false);
    }
    budget = guard::clamp_budget(&state_path, budget);
    let targets = guard::pick_targets(&state_path, live, Some(budget.max(0) as usize));
    if targets.is_empty() {
        if verbose {
            emit(&paint().dim("  в каталоге нет моделей для проверки"));
        }
        return (Some(Vec::new()), false);
    }

    if verbose {
        let delay = guard::DEFAULT_DELAY;
        emit(&paint().dim(&format!(
            "  проверяю {} из {} моделей каталога (пауза {delay}с, ротация)",
            targets.len(),
            live.len()
        )));
    }
    let targets_s = targets.len().to_string();
    let catalog_s = live.len().to_string();
    let budget_s = budget.to_string();
    debug::event(
        "probe",
        "прогон",
        &[
            ("targets", &targets_s),
            ("catalog", &catalog_s),
            ("budget", &budget_s),
        ],
    );

    let mut throttled = false;
    let results = match probe_fn(base, key, &targets, progress) {
        Ok(rows) => rows,
        Err(error) => {
            throttled = true;
            let message = error.msg;
            let rows = error.results;
            let reason: String = message.chars().take(80).collect();
            let left = guard::set_cooldown(&state_path, None, &reason);
            let p = paint();
            emit(&p.red(&format!("  ⛔ API включил защиту: {message}")));
            emit(&p.yellow(&format!(
                "  прогон остановлен, пробы на паузе {}.",
                guard::human_left(left)
            )));
            emit(&p.dim(&format!(
                "  проверено до срабатывания: {} – пишу только их.",
                rows.len()
            )));
            let cooldown_s = left.to_string();
            let done_s = rows.len().to_string();
            debug::error(
                "probe",
                &format!("API включил защиту: {message}"),
                &[("cooldown", &cooldown_s), ("done", &done_s)],
            );
            rows
        }
    };

    if !results.is_empty() {
        let mut data = metrics::load_metrics(&paths.metrics_history());
        for (mid, status, ttft, tts, total, tokens, fp, msg) in &results {
            if status == "SKIP" {
                // Rate limit ничего не говорит о модели: в историю не пишем,
                // иначе она быстро станет «dead» из-за лимитов ключа.
                let text = format!("{mid}: пропущена по лимиту {msg}");
                debug::warn("probe", &text, &[("model", mid.as_str())]);
                continue;
            }
            metrics::record_metric(
                &paths.metrics_history(),
                &paths.metrics_log(),
                &mut data,
                mid,
                status,
                *ttft,
                *total,
                *tokens,
                fp,
                msg,
                *tts,
            );
            if status != "OK" {
                let text = format!("{mid}: {status} {msg}");
                let ttft_s = format_opt(*ttft);
                let tts_s = format_opt(*tts);
                let total_s = format_opt(*total);
                let tokens_s = tokens.to_string();
                debug::error(
                    "probe",
                    &text,
                    &[
                        ("model", mid.as_str()),
                        ("status", status.as_str()),
                        ("ttft", &ttft_s),
                        ("tts", &tts_s),
                        ("total", &total_s),
                        ("tokens", &tokens_s),
                    ],
                );
            }
        }
        if let Err(error) = metrics::save_metrics(&paths.metrics_history(), &data) {
            debug::warn(
                "probe",
                "метрики не сохранены",
                &[("error", &error.to_string())],
            );
        }
        let ids: Vec<String> = results.iter().map(|row| row.0.clone()).collect();
        guard::commit(&state_path, results.len() as i64, &ids);
        let ok = results.iter().filter(|row| row.1 == "OK").count();
        let skipped = results.iter().filter(|row| row.1 == "SKIP").count();
        if verbose && skipped > 0 {
            emit(&paint().yellow(&format!(
                "  пропущено по лимиту: {skipped} из {}",
                results.len()
            )));
        }
        let ok_s = ok.to_string();
        let total_s = results.len().to_string();
        let skipped_s = skipped.to_string();
        debug::event(
            "probe",
            "прогон завершён",
            &[
                ("ok", &ok_s),
                ("total", &total_s),
                ("skipped", &skipped_s),
                ("throttled", if throttled { "true" } else { "false" }),
            ],
        );
    }

    (Some(results), throttled)
}

fn format_opt(value: Option<f64>) -> String {
    value
        .map(|value| value.to_string())
        .unwrap_or_else(|| String::new())
}

/// Согласие на правку конфига: `--yes`, ответ в меню или tty-вопрос.
fn hide_confirm(
    question: &str,
    yes: bool,
    ask: Option<&dyn Fn(&str) -> Option<String>>,
    stdin_tty: bool,
) -> bool {
    if yes {
        return true;
    }
    if let Some(ask) = ask {
        let answer = ask(&format!("  {question} [y/N]: "));
        return confirmed_answer(answer);
    }
    if !stdin_tty {
        println!(
            "{}",
            paint().dim("  без --yes в неинтерактивном режиме конфиг не трогаю")
        );
        return false;
    }
    print!("  {} [y/N] ", paint().yellow(question));
    let _ = io::stdout().flush();
    let mut answer = String::new();
    match io::stdin().read_line(&mut answer) {
        Ok(_) => confirmed_answer(Some(answer)),
        Err(_) => false,
    }
}

fn confirmed_answer(answer: Option<String>) -> bool {
    let text = answer.unwrap_or_default().trim().to_lowercase();
    matches!(text.as_str(), "y" | "yes" | "д" | "да")
}

/// Спрятать слабые модели конфига: `(успех, сколько закомментировано)`.
///
/// Модели без замеров не трогаем. Правка одна на всех: `apply_edits` делает
/// один бэкап и откатывается, если JSON перестал разбираться.
pub fn hide_weak_models(
    paths: &AppPaths,
    cfg_models: &[String],
    metrics_data: Option<&Metrics>,
    include_unstable: bool,
    yes: bool,
    dry_run: bool,
    ask: Option<&dyn Fn(&str) -> Option<String>>,
) -> (bool, usize) {
    hide_weak_models_inner(
        paths,
        cfg_models,
        metrics_data,
        include_unstable,
        yes,
        dry_run,
        ask,
        io::stdin().is_terminal(),
    )
}

#[allow(clippy::too_many_arguments)]
fn hide_weak_models_inner(
    paths: &AppPaths,
    cfg_models: &[String],
    metrics_data: Option<&Metrics>,
    include_unstable: bool,
    yes: bool,
    dry_run: bool,
    ask: Option<&dyn Fn(&str) -> Option<String>>,
    stdin_tty: bool,
) -> (bool, usize) {
    let loaded;
    let data = match metrics_data {
        Some(data) => data,
        None => {
            loaded = metrics::load_metrics(&paths.metrics_history());
            &loaded
        }
    };
    let weak = metrics::weak_models(data, Some(cfg_models), include_unstable);
    let scope = if include_unstable {
        "dead и unstable"
    } else {
        "только dead"
    };
    let p = paint();
    if weak.is_empty() {
        println!(
            "{}",
            p.dim(&format!(
                "  прятать нечего ({scope}): модели конфига живы или ещё без замеров"
            ))
        );
        return (true, 0);
    }

    println!(
        "{}",
        p.bold(&format!(
            "  СПРЯТАТЬ ИЗ КОНФИГА ({scope}): {}",
            weak.len()
        ))
    );
    for (mid, status) in &weak {
        let badge = format!("{status:<9}");
        let badge = if status == "dead" {
            p.red(&badge)
        } else {
            p.yellow(&badge)
        };
        let rate = metrics::success_rate(data, mid);
        let rate_s = rate
            .map(|rate| format!("{rate}%"))
            .unwrap_or_else(|| "-".to_string());
        println!("  {mid:<34} {badge} success {rate_s}");
    }

    if dry_run {
        println!("{}", p.dim("  --dry-run: конфиг не тронут"));
        return (true, 0);
    }
    if !hide_confirm(
        &format!("закомментировать {} моделей?", weak.len()),
        yes,
        ask,
        stdin_tty,
    ) {
        // Отказ в неинтерактивном режиме - ошибка запуска, отказ человека - нет.
        let refused = ask.is_none() && !yes && !stdin_tty;
        println!("{}", p.dim("  отменено, конфиг не тронут"));
        return (!refused, 0);
    }

    let settings = Settings::load(&paths.settings());
    let edits = Edits {
        comment_out: weak.iter().map(|(mid, _)| mid.clone()).collect(),
        note_date: Local::now().format("%d.%m.%Y").to_string(),
        note: "спрятана по замерам с".to_string(),
        ..Edits::default()
    };
    let (ok, message) = sync::apply_edits(paths, &settings, &edits);
    let count_s = weak.len().to_string();
    let unstable_s = if include_unstable { "true" } else { "false" };
    let ok_s = if ok { "true" } else { "false" };
    debug::event(
        "config",
        "спрятать слабые модели",
        &[
            ("count", &count_s),
            ("unstable", unstable_s),
            ("ok", ok_s),
            ("detail", message.as_str()),
        ],
    );
    if ok {
        println!(
            "{}",
            p.green(&format!(
                "  закомментировано {}, бэкап: {message}",
                weak.len()
            ))
        );
        println!(
            "{}",
            p.dim("  вернуть: раскомментируй строки в конфиге или восстанови бэкап")
        );
        (true, weak.len())
    } else {
        println!("{}", p.red(&format!("  {message}")));
        (false, 0)
    }
}

/// Остановиться, уйти в cooldown и объяснить это пользователю.
pub fn handle_throttle(paths: &AppPaths, error: &ProbeThrottled) {
    let reason: String = error.msg.chars().take(80).collect();
    let left = guard::set_cooldown(&paths.probe_state(), None, &reason);
    let p = paint();
    println!(
        "{}",
        p.red(&format!("  ⛔ API включил защиту: {}", error.msg))
    );
    println!(
        "{}",
        p.yellow(&format!(
            "  пробы на паузе {}.",
            guard::human_left(left)
        ))
    );
}

/// Показать доступное обновление при запуске standalone-бинарника.
///
/// `frozen` соответствует `sys.frozen` из Python-версии: при запуске из
/// исходников проверка обновлений не делается.
pub fn notify_update_available(paths: &AppPaths, frozen: bool) {
    if !frozen {
        return;
    }
    let latest = update::check_cached(
        paths,
        None,
        Duration::from_secs(update::CHECK_TIMEOUT_SECS),
    );
    if let Some(latest) = latest {
        let p = paint();
        println!(
            "{}",
            p.yellow(&format!(
                "  ↑ доступна новая версия v{latest} (у тебя v{})",
                env!("CARGO_PKG_VERSION")
            ))
        );
        println!("{}", p.dim("    обновить: rb-tui update"));
    }
}

/// Поиск модели по имени и рекомендация.
pub fn cmd_fuzzy(query: &str, data: &Metrics) {
    let query = query.to_lowercase();
    let mut results: Vec<(String, &'static str, Option<f64>, Option<i64>)> = Vec::new();
    for mid in data.keys() {
        if mid.to_lowercase().contains(&query)
            || mid.replace('-', " ").to_lowercase().contains(&query)
        {
            results.push((
                mid.clone(),
                metrics::model_status(data, mid),
                metrics::avg_ttft(data, mid),
                metrics::success_rate(data, mid),
            ));
        }
    }

    let p = paint();
    if results.is_empty() {
        println!(
            "{}",
            p.dim(&format!(
                "  по запросу '{query}' ничего не найдено. Показываю топ:"
            ))
        );
        print_top(data, 5, "ttft");
        return;
    }

    println!("{}", p.bold(&format!("  РЕЗУЛЬТАТЫ ПО ЗАПРОСУ: {query}")));
    println!("  {:<34} {:<9} {:<8} {:<8}", "Модель", "Статус", "TTFT", "Success");
    results.sort_by(|left, right| {
        left.2
            .unwrap_or(999.0)
            .partial_cmp(&right.2.unwrap_or(999.0))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.0.cmp(&right.0))
    });
    for (mid, status, avg_t, rate) in &results {
        let badge = match *status {
            "stable" => p.green("stable"),
            "unstable" => p.yellow("unstable"),
            "dead" => p.red("dead"),
            _ => p.dim("?"),
        };
        let ttft_s = avg_t
            .map(|value| format!("{value:.3}s"))
            .unwrap_or_else(|| "-".to_string());
        let rate_s = rate
            .map(|value| format!("{value}%"))
            .unwrap_or_else(|| "-".to_string());
        println!("  {mid:<34} {badge:<9} {ttft_s:<8} {rate_s:<8}");
    }

    let mut recommended: Vec<&String> = results
        .iter()
        .filter(|(_, status, _, rate)| {
            *status == "stable" && rate.map(|value| value >= 80).unwrap_or(false)
        })
        .map(|(mid, _, _, _)| mid)
        .collect();
    if recommended.is_empty() {
        recommended = results.iter().map(|(mid, _, _, _)| mid).collect();
    }
    if let Some(best) = recommended.into_iter().min_by(|left, right| {
        metrics::avg_ttft(data, left)
            .unwrap_or(999.0)
            .partial_cmp(&metrics::avg_ttft(data, right).unwrap_or(999.0))
            .unwrap_or(std::cmp::Ordering::Equal)
    }) {
        let ttft = metrics::avg_ttft(data, best)
            .map(|value| value.to_string())
            .unwrap_or_else(|| "None".to_string());
        println!(
            "\n  {} {} (TTFT {ttft}s)",
            p.green("→ рекомендуем:"),
            p.bold(best)
        );
    }
}

/// Бенчмарк модели на нескольких задачах.
pub fn cmd_bench(base: &str, key: &str, model_id: &str) {
    let p = paint();
    println!("{}", p.bold(&format!("  БЕНЧМАРК: {model_id}")));
    match probe::bench_model(base, key, model_id, None, None) {
        Ok(rows) => {
            println!(
                "{}",
                p.dim(&format!("  проверено промптов: {}", rows.len()))
            );
            print_bench_results(&rows, model_id);
        }
        Err(error) => println!("{}", p.red(&format!("  ошибка: {error}"))),
    }
}

/// A/B сравнение двух моделей.
pub fn cmd_compare(base: &str, key: &str, model_a: &str, model_b: &str) {
    match probe::compare_models(base, key, model_a, model_b, None) {
        Ok(results) => print_compare_results(&results, model_a, model_b),
        Err(error) => println!("{}", paint().red(&format!("  ошибка: {error}"))),
    }
}

/// Замер tokens/s.
pub fn cmd_speed(base: &str, key: &str, model_id: &str) {
    match probe::speed_test(base, key, model_id, 200) {
        Ok((tps, error)) => print_speed_result(model_id, tps, &error),
        Err(error) => print_speed_result(model_id, None, &error.to_string()),
    }
}

/// Обновлять статус порцией моделей каждые N секунд.
pub fn cmd_watch(
    paths: &AppPaths,
    base: &str,
    key: &str,
    interval: u64,
    runs: u32,
    budget: Option<i64>,
    catalog_fetch: Option<&dyn Fn() -> Result<Vec<String>, String>>,
) {
    let p = paint();
    println!("{}", p.bold("  WATCH MODE"));
    let limit = if runs > 0 {
        format!(", {runs} циклов")
    } else {
        String::new()
    };
    println!(
        "{}",
        p.dim(&format!(
            "  обновление каждые {interval} сек{limit}, Ctrl+C для выхода"
        ))
    );
    println!();

    let mut done = 0u32;
    loop {
        if runs > 0 && done >= runs {
            break;
        }
        done += 1;
        let live_result = match catalog_fetch {
            Some(fetch) => fetch(),
            None => api::fetch_catalog(base, key).map(|catalog| catalog.models),
        };
        let live = match live_result {
            Ok(live) => live,
            Err(error) => {
                println!("{}", p.red(&format!("  каталог недоступен: {error}")));
                if runs > 0 && done >= runs {
                    break;
                }
                thread::sleep(Duration::from_secs(interval));
                continue;
            }
        };

        let (results, _throttled, lines) =
            run_probe_cycle_capture(paths, base, key, &live, budget, false, false);
        for line in lines {
            println!("{line}");
        }

        let ts = Local::now().format("%H:%M:%S");
        match &results {
            None => {
                let line = guard::cooldown_status_line(&paths.probe_state())
                    .unwrap_or_else(|| "пробы на паузе".to_string());
                println!("  [{ts}] {}", p.yellow(&line));
            }
            Some(rows) if rows.is_empty() => {
                println!("  [{ts}] {}", p.dim("нет моделей для проверки"));
            }
            Some(rows) => {
                let data = metrics::load_metrics(&paths.metrics_history());
                let ok = rows.iter().filter(|row| row.1 == "OK").count();
                let stable = rows
                    .iter()
                    .filter(|row| metrics::model_status(&data, &row.0) == "stable")
                    .count();
                println!(
                    "  [{ts}] {}/{} живых, {} stable",
                    p.green(&ok.to_string()),
                    rows.len(),
                    p.green(&stable.to_string())
                );
            }
        }

        if runs > 0 && done >= runs {
            break;
        }
        thread::sleep(Duration::from_secs(interval));
    }
}

fn print_top(data: &Metrics, n: usize, sort_by: &str) {
    let p = paint();
    let mut scored = Vec::new();
    for mid in data.keys() {
        let status = metrics::model_status(data, mid);
        let avg_t = metrics::avg_ttft(data, mid);
        let avg_p = metrics::avg_tps(data, mid);
        let rate = metrics::success_rate(data, mid);
        if sort_by == "ttft" && avg_t.is_none() {
            continue;
        }
        if sort_by == "tps" && avg_p.is_none() {
            continue;
        }
        if sort_by == "rate" && rate.is_none() {
            continue;
        }
        let score = match sort_by {
            "ttft" => avg_t.unwrap_or(999.0),
            "tps" => -avg_p.unwrap_or(0.0),
            "rate" => -(rate.unwrap_or(0) as f64),
            _ => {
                avg_t.unwrap_or(999.0) * (1.0 + (100.0 - rate.unwrap_or(0) as f64) / 100.0)
                    - avg_p.unwrap_or(0.0) * 0.1
            }
        };
        scored.push((score, avg_t, avg_p, rate, status, mid.clone()));
    }
    scored.sort_by(|left, right| {
        left.0
            .partial_cmp(&right.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.5.cmp(&right.5))
    });
    let top: Vec<_> = scored.into_iter().take(n).collect();
    let title = match sort_by {
        "ttft" => "ТОП ПО TTFT",
        "tps" => "ТОП ПО TPS",
        "rate" => "ТОП ПО SUCCESS",
        "combined" => "ТОП ПО COMBINED",
        _ => "ТОП",
    };
    println!("{}", p.bold(&format!("  {title} ({})", top.len())));
    println!(
        "  {:<3} {:<34} {:<8} {:<7} {:<9} {:<8}",
        "#", "Модель", "TTFT", "TPS", "Статус", "Success"
    );
    for (index, (_, avg_t, avg_p, rate, status, mid)) in top.iter().enumerate() {
        let status_s = match *status {
            "stable" => p.green("stable"),
            "unstable" => p.yellow("unstable"),
            _ => p.red("dead"),
        };
        let ttft_s = avg_t
            .map(|value| format!("{value:.3}s"))
            .unwrap_or_else(|| "-".to_string());
        let tps_s = avg_p
            .map(|value| format!("{value:.1}"))
            .unwrap_or_else(|| "-".to_string());
        let rate_s = rate
            .map(|value| format!("{value}%"))
            .unwrap_or_else(|| "-".to_string());
        println!(
            "  {:<3} {mid:<34} {ttft_s:<8} {tps_s:<7} {status_s:<9} {rate_s:<8}",
            index + 1
        );
    }
}

fn json_text(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        other => Some(other.to_string()),
    }
}

fn print_bench_results(results: &[Value], _model_id: &str) {
    let p = paint();
    for row in results {
        let prompt = json_text(row.get("prompt")).unwrap_or_else(|| "?".to_string());
        println!("  {} #{prompt}", p.dim("промпт"));
        if row.get("status").and_then(Value::as_str) == Some("OK") {
            let tps = json_text(row.get("tps"));
            let tps_s = tps
                .map(|value| format!("{value} tok/s"))
                .unwrap_or_else(|| "-".to_string());
            let tts = json_text(row.get("tts"));
            let tts_s = tts
                .map(|value| format!("{value}s"))
                .unwrap_or_else(|| "-".to_string());
            let ttft = json_text(row.get("ttft")).unwrap_or_else(|| "-".to_string());
            println!(
                "    {} {ttft}s  {} {tts_s}  {} {tps_s}",
                p.dim("TTFT:"),
                p.dim("TTS:"),
                p.dim("TPS:")
            );
            let tokens = json_text(row.get("tokens")).unwrap_or_else(|| "0".to_string());
            let length = json_text(row.get("len")).unwrap_or_else(|| "0".to_string());
            println!(
                "    {} {tokens}  {} {length} симв.",
                p.dim("токенов:"),
                p.dim("длина:")
            );
            let text = row.get("content").and_then(Value::as_str).unwrap_or("");
            let clipped: String = if text.chars().count() > 120 {
                format!("{}...", text.chars().take(120).collect::<String>())
            } else {
                text.to_string()
            };
            println!("    {}", p.dim(&clipped));
        } else {
            let message = json_text(row.get("msg"))
                .or_else(|| json_text(row.get("status")))
                .unwrap_or_else(|| "?".to_string());
            println!("    {}", p.red(&format!("ошибка: {message}")));
        }
    }
    println!();
}

fn compare_value(row: &Value, key: &str) -> String {
    json_text(row.get(key)).unwrap_or_else(|| "-".to_string())
}

fn print_compare_results(results: &[Value], model_a: &str, model_b: &str) {
    let p = paint();
    println!(
        "{}",
        p.bold(&format!("  СРАВНЕНИЕ: {model_a} vs {model_b}"))
    );
    println!(
        "  {:<8} {:<9} {:<9} {:<8} {:<8} {:<9} {:<9}",
        "Промпт", "TTFT A", "TTFT B", "TPS A", "TPS B", "Токены A", "Токены B"
    );
    for row in results {
        let prompt = json_text(row.get("prompt")).unwrap_or_else(|| "?".to_string());
        let tokens_a = json_text(row.get("tokens_A")).unwrap_or_else(|| "0".to_string());
        let tokens_b = json_text(row.get("tokens_B")).unwrap_or_else(|| "0".to_string());
        println!(
            "  #{:<7} {:<9} {:<9} {:<8} {:<8} {tokens_a:<9} {tokens_b:<9}",
            prompt,
            compare_value(row, "ttft_A"),
            compare_value(row, "ttft_B"),
            compare_value(row, "tps_A"),
            compare_value(row, "tps_B")
        );
    }
    println!();
}

fn print_speed_result(model_id: &str, tps: Option<f64>, error: &str) {
    let p = paint();
    match tps {
        Some(value) => println!("  {model_id:<34} {}", p.green(&format!("{value} tok/s"))),
        None => println!("  {model_id:<34} {}", p.red(&format!("ошибка: {error}"))),
    }
}

/// Загрузить каталог для тестов и внешних обёрток без сети.
pub fn fetch_catalog_models(base: &str, key: &str) -> Result<Vec<String>, String> {
    api::fetch_catalog(base, key).map(|catalog| catalog.models)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::json;

    use super::*;
    use crate::{config, guard, metrics};

    const CONFIG: &str = r#"{
  "providers": {
    "other": {
      "models": {
        "wrong-model": { "name": "Wrong" }
      }
    },
    "reformboss": {
      "settings": { "baseURL": "https://api.reformboss.com/v1" },
      "models": {
        "alpha": { "name": "Alpha" }, // живой
        "beta": { "name": "Beta" },
        "gamma": { "name": "Gamma" },
        "delta": { "name": "Delta" }
      }
    }
  }
}
"#;

    const CFG_MODELS: [&str; 4] = ["alpha", "beta", "gamma", "delta"];

    fn hist(statuses: &[&str]) -> Vec<Value> {
        statuses
            .iter()
            .map(|status| {
                json!({
                    "status": status,
                    "ttft": 0.4,
                    "total": 1.0,
                    "tokens": 3
                })
            })
            .collect()
    }

    fn sample_metrics() -> Metrics {
        let mut data = Metrics::new();
        data.insert("alpha".to_string(), hist(&["OK"; 10]));
        data.insert("beta".to_string(), hist(&["ERR"; 10]));
        data.insert(
            "gamma".to_string(),
            hist(&["OK", "ERR", "OK", "ERR", "OK", "ERR", "ERR", "OK"]),
        );
        data.insert("delta".to_string(), Vec::new());
        data.insert("не-в-конфиге".to_string(), hist(&["ERR"; 10]));
        data
    }

    fn model_list() -> Vec<String> {
        CFG_MODELS.iter().map(|mid| (*mid).to_string()).collect()
    }

    fn setup_with(config_text: &str) -> (tempfile::TempDir, AppPaths) {
        let tmp = tempfile::tempdir().unwrap();
        let config = tmp.path().join("opencode.json");
        fs::write(&config, config_text).unwrap();
        let paths = AppPaths::new(config, tmp.path().join("cache"));
        (tmp, paths)
    }

    fn backups(paths: &AppPaths) -> Vec<String> {
        let directory = paths.config.parent().unwrap();
        let prefix = crate::utils::backup_prefix(&paths.config);
        fs::read_dir(directory)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
            .filter(|name| name.starts_with(&prefix))
            .collect()
    }

    fn read_config(paths: &AppPaths) -> String {
        fs::read_to_string(&paths.config).unwrap()
    }

    #[test]
    fn hide_comments_out_weak_models_with_one_backup() {
        let (_tmp, paths) = setup_with(CONFIG);
        let data = sample_metrics();
        let (ok, hidden) = hide_weak_models(
            &paths,
            &model_list(),
            Some(&data),
            true,
            true,
            false,
            None,
        );
        assert!(ok);
        assert_eq!(hidden, 2);
        assert_eq!(backups(&paths).len(), 1);
        let raw = read_config(&paths);
        assert!(raw.contains("// \"beta\""));
        assert!(raw.contains("// \"gamma\""));
        assert!(raw.contains("спрятана по замерам с"));
        assert!(raw.contains("\"wrong-model\""));
        assert!(raw.contains("// живой"));
        let models = config::load_config(&paths.config).unwrap().models;
        assert_eq!(
            models,
            vec!["alpha".to_string(), "delta".to_string()]
        );
    }

    #[test]
    fn hide_dead_only_keeps_unstable() {
        let (_tmp, paths) = setup_with(CONFIG);
        let data = sample_metrics();
        let (ok, hidden) = hide_weak_models(
            &paths,
            &model_list(),
            Some(&data),
            false,
            true,
            false,
            None,
        );
        assert!(ok);
        assert_eq!(hidden, 1);
        let models = config::load_config(&paths.config).unwrap().models;
        assert_eq!(
            models,
            vec![
                "alpha".to_string(),
                "gamma".to_string(),
                "delta".to_string()
            ]
        );
        assert!(read_config(&paths).contains("// \"beta\""));
    }

    #[test]
    fn hide_dry_run_changes_nothing() {
        let (_tmp, paths) = setup_with(CONFIG);
        let before = read_config(&paths);
        let data = sample_metrics();
        let (ok, hidden) = hide_weak_models(
            &paths,
            &model_list(),
            Some(&data),
            true,
            false,
            true,
            None,
        );
        assert!(ok);
        assert_eq!(hidden, 0);
        assert_eq!(read_config(&paths), before);
        assert!(backups(&paths).is_empty());
    }

    #[test]
    fn hide_menu_answers_are_respected() {
        let data = sample_metrics();
        let (_tmp, paths) = setup_with(CONFIG);
        let before = read_config(&paths);
        let asked = std::cell::RefCell::new(Vec::new());
        let ask = |prompt: &str| -> Option<String> {
            asked.borrow_mut().push(prompt.to_string());
            Some("n".to_string())
        };
        let (ok, hidden) =
            hide_weak_models(&paths, &model_list(), Some(&data), true, false, false, Some(&ask));
        assert!(ok);
        assert_eq!(hidden, 0);
        assert_eq!(read_config(&paths), before);
        let asked = asked.into_inner();
        assert_eq!(asked.len(), 1);
        assert!(asked[0].contains("[y/N]"));

        let (_tmp_yes, paths_yes) = setup_with(CONFIG);
        let (ok, hidden) = hide_weak_models(
            &paths_yes,
            &model_list(),
            Some(&data),
            true,
            false,
            false,
            Some(&|_| Some("д".to_string())),
        );
        assert!(ok);
        assert_eq!(hidden, 2);

        let (_tmp_none, paths_none) = setup_with(CONFIG);
        let (ok, hidden) = hide_weak_models(
            &paths_none,
            &model_list(),
            Some(&data),
            true,
            false,
            false,
            Some(&|_| None),
        );
        assert!(ok);
        assert_eq!(hidden, 0);
        assert_eq!(
            config::load_config(&paths_none.config).unwrap().models.len(),
            4
        );
    }

    #[test]
    fn hide_noninteractive_without_yes_is_a_failure() {
        let (_tmp, paths) = setup_with(CONFIG);
        let before = read_config(&paths);
        let data = sample_metrics();
        let (ok, hidden) = hide_weak_models_inner(
            &paths,
            &model_list(),
            Some(&data),
            true,
            false,
            false,
            None,
            false,
        );
        assert!(!ok);
        assert_eq!(hidden, 0);
        assert_eq!(read_config(&paths), before);
        assert!(backups(&paths).is_empty());
    }

    #[test]
    fn hide_nothing_weak_is_a_success() {
        let (_tmp, paths) = setup_with(CONFIG);
        let mut weak_free = Metrics::new();
        weak_free.insert("alpha".to_string(), hist(&["OK"; 5]));
        weak_free.insert("delta".to_string(), Vec::new());
        let (ok, hidden) = hide_weak_models(
            &paths,
            &model_list(),
            Some(&weak_free),
            true,
            true,
            false,
            None,
        );
        assert!(ok);
        assert_eq!(hidden, 0);
        assert!(backups(&paths).is_empty());
    }

    #[test]
    fn hide_second_run_has_nothing_to_do() {
        let (_tmp, paths) = setup_with(CONFIG);
        let data = sample_metrics();
        let (ok, hidden) =
            hide_weak_models(&paths, &model_list(), Some(&data), true, true, false, None);
        assert!(ok);
        assert_eq!(hidden, 2);
        let current = config::load_config(&paths.config).unwrap().models;
        let (ok, hidden) = hide_weak_models(
            &paths,
            &current,
            Some(&data),
            true,
            true,
            false,
            None,
        );
        assert!(ok);
        assert_eq!(hidden, 0);
        assert_eq!(backups(&paths).len(), 1);
    }

    #[test]
    fn hide_broken_edit_keeps_file() {
        let (_tmp, paths) = setup_with(r#"{"providers": {}}"#);
        let before = read_config(&paths);
        let data = sample_metrics();
        let cfg_models = vec!["beta".to_string()];
        let (ok, hidden) = hide_weak_models(
            &paths,
            &cfg_models,
            Some(&data),
            true,
            true,
            false,
            None,
        );
        assert!(!ok);
        assert_eq!(hidden, 0);
        assert_eq!(read_config(&paths), before);
    }

    #[test]
    fn probe_cycle_skip_is_committed_but_not_recorded_in_metrics() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = AppPaths::new(tmp.path().join("opencode.json"), tmp.path().to_path_buf());
        let live = vec!["m".to_string()];
        let rows = vec![(
            "m".to_string(),
            "SKIP".to_string(),
            None,
            None,
            Some(0.1),
            0u64,
            String::new(),
            "rate_limited".to_string(),
        )];
        let expected = rows.clone();
        let mut lines = Vec::new();
        let mut emit = |line: &str| lines.push(line.to_string());
        let (got, throttled) = run_probe_cycle_inner(
            &paths,
            "https://gw/v1",
            "key",
            &live,
            Some(1),
            false,
            false,
            |_base, _key, models, _progress| {
                assert_eq!(models, ["m".to_string()]);
                Ok(rows)
            },
            &mut emit,
        );
        assert_eq!(got, Some(expected));
        assert!(!throttled);
        let data = metrics::load_metrics(&paths.metrics_history());
        assert!(data.is_empty());
        let state = guard::load_state(&paths.probe_state());
        assert_eq!(state.day_probes, 1);
        assert!(state.last_probe.contains_key("m"));
    }

    #[test]
    fn probe_cycle_throttle_sets_cooldown_and_keeps_done_rows() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = AppPaths::new(tmp.path().join("opencode.json"), tmp.path().to_path_buf());
        let live = vec!["m".to_string()];
        let done = vec![(
            "m".to_string(),
            "OK".to_string(),
            Some(0.5),
            Some(0.6),
            Some(0.9),
            10u64,
            String::new(),
            String::new(),
        )];
        let expected = done.clone();
        let mut emit = |_line: &str| {};
        let (got, throttled) = run_probe_cycle_inner(
            &paths,
            "https://gw/v1",
            "key",
            &live,
            Some(1),
            false,
            false,
            |_base, _key, _models, _progress| {
                Err(ProbeThrottled {
                    msg: "catalog_probe_detected".to_string(),
                    results: done,
                })
            },
            &mut emit,
        );
        assert_eq!(got, Some(expected));
        assert!(throttled);
        let state = guard::load_state(&paths.probe_state());
        assert_eq!(state.detections, 1);
        assert_eq!(state.reason, "catalog_probe_detected");
        let data = metrics::load_metrics(&paths.metrics_history());
        assert_eq!(data.get("m").map(Vec::len), Some(1));
    }

    #[test]
    fn reserve_probes_refuses_during_cooldown() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = AppPaths::new(tmp.path().join("opencode.json"), tmp.path().to_path_buf());
        guard::set_cooldown(&paths.probe_state(), Some(60), "test");
        assert!(!reserve_probes(&paths, 1));
        guard::clear_cooldown(&paths.probe_state());
        assert!(reserve_probes(&paths, 1));
    }
}
