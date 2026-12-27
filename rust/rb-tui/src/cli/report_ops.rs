//! Операции основной ветки: проба модели, sync и отчёт с тестом.

use std::time::Duration;

use chrono::Local;

use crate::alerts;
use crate::app::AppPaths;
use crate::catalog;
use crate::commands;
use crate::guard;
use crate::metrics;
use crate::probe;
use crate::render;
use crate::status;
use crate::sync;
use crate::utils::Paint;
use super::helpers;
use super::parser::Args;

pub(super) fn run_probe_model(
    paint: &Paint,
    paths: &AppPaths,
    live: &[String],
    base: &str,
    key: Option<&str>,
    mid: &str,
) -> i32 {
    let key = match helpers::require_key(paint, key) {
        Ok(value) => value,
        Err(code) => return code,
    };
    if let Some(line) = guard::cooldown_status_line(&paths.probe_state()) {
        println!("{}", paint.yellow(&format!("  ⏸ {line}")));
        return 0;
    }
    if guard::daily_remaining(&paths.probe_state(), None) <= 0 {
        println!(
            "{}",
            paint.yellow(&format!(
                "  суточный лимит проб исчерпан ({}), продолжу завтра",
                guard::daily_budget()
            ))
        );
        return 0;
    }
    if !live.iter().any(|model| model == mid) {
        println!(
            "{}",
            paint.red(&format!("  {mid} нет в каталоге API – проверять бессмысленно"))
        );
        return 0;
    }
    let (status, ttft, tts, total, tokens, fp, msg) =
        probe::probe_with_metrics(paths, base, &key, mid, 1);
    if status == "THROTTLE" {
        let reason: String = msg.chars().take(80).collect();
        let left = guard::set_cooldown(&paths.probe_state(), None, &reason);
        println!(
            "{}",
            paint.red(&format!("  ⛔ API включил защиту: {msg}"))
        );
        println!(
            "{}",
            paint.yellow(&format!(
                "  пробы на паузе {}, метрика не записана",
                guard::human_left(left)
            ))
        );
        return 0;
    }
    if status == "SKIP" {
        println!(
            "{}",
            paint.yellow(&format!(
                "  {mid}: rate limit, модель пропущена; метрика не записана"
            ))
        );
        return 0;
    }
    let mut data = metrics::load_metrics(&paths.metrics_history());
    metrics::record_metric(
        &paths.metrics_history(),
        &paths.metrics_log(),
        &mut data,
        mid,
        &status,
        ttft,
        total,
        tokens,
        &fp,
        &msg,
        tts,
    );
    let _ = metrics::save_metrics(&paths.metrics_history(), &data);
    guard::commit(&paths.probe_state(), 1, &[mid.to_string()]);
    let tts_s = match tts {
        Some(value) => format!("  tts={}", helpers::py_number(value)),
        None => String::new(),
    };
    println!(
        "  {mid}: {status}  ttft={}{tts_s}  total={}  tokens={tokens}",
        helpers::py_opt(ttft),
        helpers::py_opt(total)
    );
    0
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_sync(
    paint: &Paint,
    paths: &AppPaths,
    args: &Args,
    live: &[String],
    new: &[String],
    gone: &[String],
    meta: &catalog::CatalogMeta,
    base: &str,
    key: Option<&str>,
) -> i32 {
    let key = match helpers::require_key(paint, key) {
        Ok(value) => value,
        Err(code) => return code,
    };
    if !sync::auto_sync(paths, new, gone, live, Some(meta)) {
        return helpers::fail(paint, "  синхронизация не удалась, конфиг не изменён");
    }
    if args.probe_budget == Some(0) {
        alerts::notify_changes(paths, new, None);
        sync::log_auto(
            &paths.auto_log(),
            &format!("sync: каталог={}, пробы пропущены", live.len()),
        );
        return 0;
    }
    let (results, _throttled) = commands::run_probe_cycle(
        paths,
        base,
        &key,
        live,
        args.probe_budget,
        true,
        true,
    );
    let Some(results) = results else {
        return 0;
    };
    let ok_count = results.iter().filter(|row| row.1 == "OK").count();
    if !results.is_empty() {
        println!(
            "  {}, метрики сохранены",
            paint.green(&format!("✅ {ok_count}/{} доступны", results.len()))
        );
    } else {
        println!("{}", paint.yellow("  метрики не обновлялись"));
    }
    let (hidden, _hmsg) = sync::hide_failed(paths, &results, new, None);
    if hidden > 0 {
        println!(
            "{}",
            paint.yellow(&format!("  скрыто сбойных новых моделей: {hidden}"))
        );
    }
    let data = metrics::load_metrics(&paths.metrics_history());
    alerts::notify_changes(paths, new, Some(&data));
    sync::auto_cleanup(paths, None, None);
    sync::log_auto(
        &paths.auto_log(),
        &format!("sync: тест {ok_count}/{} живых", results.len()),
    );
    0
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_report(
    paint: &Paint,
    paths: &AppPaths,
    args: &Args,
    cfg_models: &[String],
    live: &[String],
    new: &[String],
    gone: &[String],
    appeared: &[String],
    disappeared: &[String],
    prev_date: Option<&str>,
    meta: &catalog::CatalogMeta,
    base: &str,
    key: Option<&str>,
) -> i32 {
    let mut known: Vec<String> = Vec::new();
    for model in live.iter().chain(cfg_models.iter()) {
        if !known.contains(model) {
            known.push(model.clone());
        }
    }
    let _ = status::refresh_if_due(
        paths,
        false,
        &known,
        Local::now(),
        Duration::from_secs(status::TIMEOUT_SECONDS),
    );
    let key_ok = key.is_some_and(|value| !value.is_empty());
    let text = render::render_report(
        paint, paths, cfg_models, live, new, gone, key_ok, base, prev_date, appeared,
        disappeared, Some(meta),
    );
    helpers::print_block(&text);
    if args.test {
        let key = match helpers::require_key(paint, key) {
            Ok(value) => value,
            Err(code) => return code,
        };
        let (results, _throttled) = commands::run_probe_cycle(
            paths,
            base,
            &key,
            live,
            args.probe_budget,
            false,
            true,
        );
        if let Some(rows) = results {
            if rows.is_empty() {
                println!("{}", paint.yellow("  нет результатов для таблицы"));
            } else {
                let data = metrics::load_metrics(&paths.metrics_history());
                helpers::print_block(&render::render_test_table(paint, &rows, &data));
            }
        }
    }
    0
}
