//! Текстовые отчёты CLI: шапка, меню, таблицы, топы, тренды и аномалии.
//!
//! Порт `rb_tui/render.py`. Функции не печатают сами, а собирают готовый
//! текст: так их можно проверить тестами и отдать одним кадром через
//! `console::write_frame`. Цвет включается переданным [`Paint`].

use std::collections::BTreeMap;

use chrono::{DateTime, Local, NaiveDateTime};
use serde_json::Value;

use crate::app::AppPaths;
use crate::catalog::CatalogMeta;
use crate::console;
use crate::metrics::{
    avg_tps, avg_ttft, avg_tts, find_anomalies, full_stats, health_breakdown, health_score,
    lifetime, model_status, success_rate, Metrics,
};
use crate::picker;
use crate::probe::Row as ProbeRow;
use crate::status;
use crate::textfit;
use crate::utils::Paint;

const SPARK: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

fn blue(paint: &Paint, text: &str) -> String {
    if paint.enabled {
        format!("\x1b[34m{text}\x1b[0m")
    } else {
        text.to_string()
    }
}

/// Возраст в секундах словами: «30 с назад», «2 мин назад».
pub fn age_text(seconds: Option<i64>) -> String {
    let Some(seconds) = seconds else {
        return String::new();
    };
    if seconds < 90 {
        format!("{seconds} с назад")
    } else if seconds < 5400 {
        format!("{} мин назад", seconds / 60)
    } else if seconds < 172_800 {
        format!("{} ч назад", seconds / 3600)
    } else {
        format!("{} дн назад", seconds / 86400)
    }
}

/// HH:MM из метки времени со смещением или из старого локального формата.
pub fn clock(ts: &str) -> String {
    if let Ok(parsed) = DateTime::parse_from_rfc3339(ts) {
        return parsed.format("%H:%M").to_string();
    }
    for format in ["%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M", "%Y-%m-%dT%H:%M:%S"] {
        if let Ok(parsed) = NaiveDateTime::parse_from_str(ts, format) {
            return parsed.format("%H:%M").to_string();
        }
    }
    let chars: Vec<char> = ts.chars().collect();
    if chars.len() <= 5 {
        ts.to_string()
    } else {
        chars[chars.len() - 5..].iter().collect()
    }
}

fn source_suffix(paint: &Paint, source_meta: Option<&CatalogMeta>) -> String {
    let Some(meta) = source_meta else {
        return String::new();
    };
    let mut source = format!(" · {}", meta.source.as_str());
    if let Some(age) = meta.age_seconds {
        source.push_str(&format!(" {}", paint.dim(&format!("({})", age_text(Some(age as i64))))));
    }
    source
}

/// Полный отчёт сверки каталога и конфига.
#[allow(clippy::too_many_arguments)]
pub fn render_report(
    paint: &Paint,
    paths: &AppPaths,
    cfg_models: &[String],
    live: &[String],
    new: &[String],
    gone: &[String],
    key_ok: bool,
    base: &str,
    prev_date: Option<&str>,
    appeared: &[String],
    disappeared: &[String],
    source_meta: Option<&CatalogMeta>,
) -> String {
    let mut out = String::new();
    out.push('\n');
    out.push_str(&format!(
        "{} {}             {}\n",
        paint.dim("│"),
        paint.bold("  REFORMBOSS · сверка каталога и конфига"),
        paint.dim("│")
    ));
    out.push_str(&format!(
        "  {} {:>3} моделей   {} {:>3} моделей\n",
        paint.dim("каталог:"),
        live.len(),
        paint.dim("конфиг:"),
        cfg_models.len()
    ));
    let key_text = if key_ok {
        "ok".to_string()
    } else if source_meta.map(|meta| meta.source.as_str()) == Some("ide") {
        "не нужен (IDE-кеш)".to_string()
    } else {
        paint.red("НЕ НАЙДЕН")
    };
    out.push_str(&format!(
        "  {} {}   {} {}\n",
        paint.dim("api:"),
        base,
        paint.dim("ключ:"),
        key_text
    ));
    if let Some(meta) = source_meta {
        let mut detail = format!("  {} {}", paint.dim("источник:"), meta.source.as_str());
        if let Some(path) = &meta.path {
            detail.push_str(&format!(" {}", paint.dim(&path.display().to_string())));
        }
        if let Some(age) = meta.age_seconds {
            detail.push_str(&format!(
                "  {}",
                paint.dim(&format!("({})", age_text(Some(age as i64))))
            ));
        }
        out.push_str(&detail);
        out.push('\n');
    }
    let report = status::load(&paths.status_cache());
    if status::enabled() {
        out.push_str(&format!(
            "  {}\n",
            paint.dim(&status::status_line(report.as_ref(), Local::now()))
        ));
    }
    let live_report = report.as_ref().filter(|item| item.ok);
    let (primary, small) = picker::choose_status(live, live_report);
    if let Some(primary) = primary {
        let mut line = format!("  {} reformboss/{primary}", paint.dim("model:"));
        if let Some(small) = small.filter(|small| *small != primary) {
            line.push_str(&format!(
                "   {} reformboss/{small}",
                paint.dim("small_model:")
            ));
        }
        out.push_str(&line);
        out.push('\n');
    }
    out.push('\n');
    match prev_date {
        None => {
            out.push_str(&paint.dim("  первая проверка: база для отслеживания изменений создана"));
            out.push('\n');
        }
        Some(prev_date) if !appeared.is_empty() || !disappeared.is_empty() => {
            out.push_str(&paint.bold(&format!(
                "  ИЗМЕНЕНИЯ КАТАЛОГА с прошлой проверки ({prev_date})"
            )));
            out.push('\n');
            for mid in appeared {
                out.push_str(&format!(
                    "    {} {mid}  {}\n",
                    paint.green("+"),
                    paint.dim("(появилась)")
                ));
            }
            for mid in disappeared {
                out.push_str(&format!(
                    "    {} {mid}  {}\n",
                    paint.red("-"),
                    paint.dim("(исчезла)")
                ));
            }
            out.push('\n');
        }
        Some(prev_date) => {
            out.push_str(&paint.dim(&format!(
                "  с прошлой проверки ({prev_date}) каталог не изменился"
            )));
            out.push('\n');
        }
    }
    if !new.is_empty() {
        out.push_str(&paint.green(&format!(
            "  НОВЫЕ в каталоге, нет в конфиге ({})",
            new.len()
        )));
        out.push('\n');
        for mid in new {
            out.push_str(&format!("    {} {mid}\n", paint.green("+")));
        }
    } else {
        out.push_str(&paint.dim("  новых нет"));
        out.push('\n');
    }
    out.push('\n');
    if !gone.is_empty() {
        out.push_str(&paint.red(&format!(
            "  ПРОПАВШИЕ из каталога, есть в конфиге ({})",
            gone.len()
        )));
        out.push('\n');
        for mid in gone {
            out.push_str(&format!("    {} {mid}\n", paint.red("-")));
        }
    } else {
        out.push_str(&paint.dim("  пропавших нет"));
        out.push('\n');
    }
    out.push('\n');
    out
}

/// Компактная шапка: несколько строк вместо полного отчёта.
pub fn render_header(
    paint: &Paint,
    cfg_models: &[String],
    live: &[String],
    metrics: &Metrics,
    version: &str,
    source_meta: Option<&CatalogMeta>,
) -> String {
    let models: Vec<&String> = metrics.keys().collect();
    let stable_n = models
        .iter()
        .filter(|mid| model_status(metrics, mid) == "stable")
        .count();
    let unstable_n = models
        .iter()
        .filter(|mid| model_status(metrics, mid) == "unstable")
        .count();
    let dead_n = models
        .iter()
        .filter(|mid| model_status(metrics, mid) == "dead")
        .count();
    let checks: usize = models
        .iter()
        .map(|mid| metrics.get(*mid).map(Vec::len).unwrap_or(0))
        .sum();
    let stale = cfg_models.iter().filter(|mid| !live.contains(mid)).count();
    let source = source_suffix(paint, source_meta);

    let line = "═".repeat(58);
    let mut out = String::new();
    out.push_str(&format!("  {}\n", paint.dim(&line)));
    let tail = if stale > 0 {
        format!(" {}", paint.yellow(&format!("({stale} лишних)")))
    } else {
        String::new()
    };
    out.push_str(&format!(
        "  {} · {} {} · {} {}{tail}{}\n",
        paint.bold("REFORMBOSS"),
        paint.dim("каталог"),
        live.len(),
        paint.dim("конфиг"),
        cfg_models.len(),
        paint.dim(&source)
    ));
    out.push_str(&format!(
        "  {} {}/100 {}   {} {stable_n}   {} {unstable_n}   {} {dead_n}   {} {checks}\n",
        paint.dim("health:"),
        health_score(metrics),
        paint.dim("по истории"),
        paint.green("stable:"),
        paint.yellow("unstable:"),
        paint.red("dead:"),
        paint.dim("проверок:")
    ));
    out.push_str(&format!("  {}\n", paint.dim(&line)));
    out.push_str(&format!("  {}\n", paint.dim(&format!("rb-tui v{version}"))));
    out
}

/// Полный отчёт интерактивного режима: по запросу `r`, не на старте.
#[allow(clippy::too_many_arguments)]
pub fn render_home(
    paint: &Paint,
    paths: &AppPaths,
    cfg_models: &[String],
    live: &[String],
    new: &[String],
    gone: &[String],
    metrics: &Metrics,
    prev_date: Option<&str>,
    appeared: &[String],
    disappeared: &[String],
    base: &str,
    version: &str,
    source_meta: Option<&CatalogMeta>,
) -> String {
    let mut out = render_header(paint, cfg_models, live, metrics, version, source_meta);
    out.push_str(&render_report(
        paint,
        paths,
        cfg_models,
        live,
        new,
        gone,
        true,
        base,
        prev_date,
        appeared,
        disappeared,
        source_meta,
    ));
    out.push('\n');
    out
}

/// Главный экран: три строки статуса вместо простыни отчёта.
#[allow(clippy::too_many_arguments)]
pub fn render_compact(
    paint: &Paint,
    cfg_models: &[String],
    live: &[String],
    new: &[String],
    gone: &[String],
    metrics: &Metrics,
    version: &str,
    source_meta: Option<&CatalogMeta>,
    prev_date: Option<&str>,
    appeared: &[String],
    disappeared: &[String],
) -> String {
    let models: Vec<&String> = metrics.keys().collect();
    let stable_n = models
        .iter()
        .filter(|mid| model_status(metrics, mid) == "stable")
        .count();
    let unstable_n = models
        .iter()
        .filter(|mid| model_status(metrics, mid) == "unstable")
        .count();
    let dead_n = models
        .iter()
        .filter(|mid| model_status(metrics, mid) == "dead")
        .count();
    let checks: usize = models
        .iter()
        .map(|mid| metrics.get(*mid).map(Vec::len).unwrap_or(0))
        .sum();
    let stale = cfg_models.iter().filter(|mid| !live.contains(mid)).count();
    let source = source_suffix(paint, source_meta);

    let mut out = String::new();
    out.push('\n');
    let tail = if stale > 0 {
        format!(" {}", paint.yellow(&format!("({stale} лишних)")))
    } else {
        String::new()
    };
    out.push_str(&format!(
        "  {} {}   {} {}   {} {}{tail}{}\n",
        paint.bold("rb-tui"),
        paint.dim(&format!("v{version}")),
        paint.dim("каталог"),
        paint.bold(&live.len().to_string()),
        paint.dim("конфиг"),
        cfg_models.len(),
        paint.dim(&source)
    ));
    let score = health_score(metrics);
    let score_text = if score >= 70 {
        paint.green(&score.to_string())
    } else if score >= 40 {
        paint.yellow(&score.to_string())
    } else {
        paint.red(&score.to_string())
    };
    out.push_str(&format!(
        "  {} {}{}   {} {stable_n}   {} {unstable_n}   {} {dead_n}   {} {checks}\n",
        paint.dim("health"),
        score_text,
        paint.dim("/100"),
        paint.green("stable"),
        paint.yellow("unstable"),
        paint.red("dead"),
        paint.dim("проверок")
    ));
    let mut delta: Vec<String> = Vec::new();
    if !new.is_empty() {
        delta.push(paint.green(&format!("+{} новых", new.len())));
    }
    if !gone.is_empty() {
        delta.push(paint.red(&format!("-{} лишних", gone.len())));
    }
    if !appeared.is_empty() {
        delta.push(paint.green(&format!("+{} в каталоге", appeared.len())));
    }
    if !disappeared.is_empty() {
        delta.push(paint.red(&format!("-{} из каталога", disappeared.len())));
    }
    if delta.is_empty() {
        delta.push(paint.dim("каталог и конфиг сходятся"));
    }
    let when = match prev_date {
        Some(date) if !appeared.is_empty() || !disappeared.is_empty() => {
            format!(" {}", paint.dim(&format!("с {date}")))
        }
        _ => String::new(),
    };
    out.push_str(&format!(
        "  {}{when}\n",
        delta.join(&paint.dim(" · "))
    ));
    out
}

/// Компактное меню: одна строка на группу, с переносом по ширине.
pub fn render_menu(
    paint: &Paint,
    items: &[(String, String, String)],
    width: Option<usize>,
) -> String {
    let width = width.unwrap_or_else(console::terminal_width);
    let mut out = String::new();
    let mut line = String::from("  ");
    let mut plain = 2usize;
    let mut prev_group: Option<&str> = None;
    for (group, key, label) in items {
        let chunk = format!("{key} {label}");
        let chunk_w = textfit::visible_width(&chunk);
        let mut sep = "";
        if plain > 2 {
            sep = if prev_group == Some(group.as_str()) {
                "   "
            } else {
                "  │  "
            };
        }
        let sep_w = textfit::visible_width(sep);
        if plain + sep_w + chunk_w > width && plain > 2 {
            out.push_str(&line);
            out.push('\n');
            line = String::from("  ");
            plain = 2;
            sep = "";
        }
        line.push_str(&paint.dim(sep));
        line.push_str(&paint.bold(key));
        line.push(' ');
        line.push_str(label);
        plain += textfit::visible_width(sep) + chunk_w;
        prev_group = Some(group.as_str());
    }
    out.push_str(&line);
    out.push('\n');
    out.push_str(&paint.dim("  клавиша + Enter · q - выход"));
    out.push('\n');
    out
}

fn status_badge(paint: &Paint, status: &str) -> String {
    match status {
        "stable" => paint.green("stable"),
        "unstable" => paint.yellow("unstable"),
        "dead" => paint.red("dead"),
        _ => paint.dim("?"),
    }
}

/// Таблица проверки доступности моделей.
pub fn render_test_table(
    paint: &Paint,
    results: &[ProbeRow],
    metrics: &Metrics,
) -> String {
    let width = console::terminal_width();
    let name_w = 18usize.max(32usize.min(width.saturating_sub(34)));
    let mut out = String::new();
    out.push_str(&format!(
        "{}\n",
        paint.bold(&format!("  ТЕСТ ДОСТУПНОСТИ · {}", results.len()))
    ));
    out.push_str(&format!(
        "  {} {:>6} {:>6}  {}  {}\n",
        paint.dim(&textfit::pad("модель", name_w)),
        "TTFT",
        "TPS",
        paint.dim("статус"),
        paint.dim("проба")
    ));
    for (mid, status, ttft, _tts, total, tokens, _fp, msg) in results {
        let st = model_status(metrics, mid);
        let s_badge = status_badge(paint, st);
        let ttft_s = match ttft {
            Some(value) => format!("{value:.2}"),
            None => "-".to_string(),
        };
        let mut tps_s = "-".to_string();
        if *tokens > 0 {
            if let Some(total) = total.filter(|value| *value != 0.0) {
                let window = total - ttft.unwrap_or(0.0);
                let tps = *tokens as f64 / if window > 0.0 { window } else { total };
                tps_s = format!("{tps:.1}");
            }
        }
        let badge = match status.as_str() {
            "OK" => paint.green("OK"),
            "ERR" => paint.red("ERR"),
            "SKIP" => paint.yellow("ЛИМИТ"),
            _ => paint.yellow("НЕТ"),
        };
        let mut err = String::new();
        if status != "OK" && !msg.is_empty() {
            let room = 8usize.max(width.saturating_sub(name_w).saturating_sub(30));
            err = format!("  {}", paint.dim(&console::fit(msg, room as i64)));
        }
        let shown_name = textfit::pad(&console::fit(mid, name_w as i64), name_w);
        out.push_str(&format!(
            "  {shown_name} {:>6} {:>6}  {:<8} {badge}{err}\n",
            ttft_s, tps_s, s_badge
        ));
    }
    let ok = results.iter().filter(|item| item.1 == "OK").count();
    let stable_n = results
        .iter()
        .filter(|item| model_status(metrics, &item.0) == "stable")
        .count();
    let unstable_n = results
        .iter()
        .filter(|item| model_status(metrics, &item.0) == "unstable")
        .count();
    let dead_n = results
        .iter()
        .filter(|item| model_status(metrics, &item.0) == "dead")
        .count();
    out.push_str(&format!(
        "\n  {} {}/{}   {} {stable_n}   {} {unstable_n}   {} {dead_n}\n\n",
        paint.dim("живых:"),
        paint.green(&ok.to_string()),
        results.len(),
        paint.green("stable"),
        paint.yellow("unstable"),
        paint.red("dead")
    ));
    out
}

fn vtext(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => "None".to_string(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    }
}

fn num_text(value: f64) -> String {
    match serde_json::Number::from_f64(value) {
        Some(number) => number.to_string(),
        None => value.to_string(),
    }
}

fn round_to(value: f64, digits: i32) -> f64 {
    let factor = 10f64.powi(digits);
    (value * factor).round() / factor
}

fn num_values(values: &[Option<f64>]) -> Vec<f64> {
    values.iter().filter_map(|value| *value).collect()
}

/// Топ N моделей по TTFT, TPS, success rate или combined-оценке.
pub fn render_top(paint: &Paint, metrics: &Metrics, n: usize, sort_by: &str) -> String {
    let mut scored: Vec<(f64, Option<f64>, Option<f64>, Option<i64>, &'static str, String)> =
        Vec::new();
    for mid in metrics.keys() {
        let st = model_status(metrics, mid);
        let avg_t = avg_ttft(metrics, mid);
        let avg_p = avg_tps(metrics, mid);
        let rate = success_rate(metrics, mid);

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
                (avg_t.unwrap_or(999.0) * (1.0 + (100.0 - rate.unwrap_or(0) as f64) / 100.0))
                    - avg_p.unwrap_or(0.0) * 0.1
            }
        };
        scored.push((score, avg_t, avg_p, rate, st, mid.clone()));
    }

    scored.sort_by(|left, right| {
        left.0
            .partial_cmp(&right.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.5.cmp(&right.5))
    });
    let top = &scored[..scored.len().min(n)];
    let title = match sort_by {
        "ttft" => "ТОП ПО TTFT",
        "tps" => "ТОП ПО TPS",
        "rate" => "ТОП ПО SUCCESS",
        "combined" => "ТОП ПО COMBINED",
        _ => "ТОП",
    };

    let mut out = String::new();
    out.push_str(&format!(
        "{}\n",
        paint.bold(&format!("  {title} ({})", top.len()))
    ));
    out.push_str("  #   Модель                             TTFT     TPS     Статус    Success \n");
    for (index, (_, avg_t, avg_p, rate, st, mid)) in top.iter().enumerate() {
        let ttft_s = match avg_t {
            Some(value) => format!("{value:.3}s"),
            None => "-".to_string(),
        };
        let tps_s = match avg_p {
            Some(value) => format!("{value:.1}"),
            None => "-".to_string(),
        };
        let st_badge = status_badge(paint, st);
        let rate_s = match rate {
            Some(value) => format!("{value}%"),
            None => "-".to_string(),
        };
        out.push_str(&format!(
            "  {:<3} {:<34} {:<8} {:<7} {:<9} {:<8}\n",
            index + 1,
            mid,
            ttft_s,
            tps_s,
            st_badge,
            rate_s
        ));
    }
    out
}

/// Общая статистика по всем моделям.
pub fn render_stats(paint: &Paint, metrics: &Metrics) -> String {
    let models: Vec<&String> = metrics.keys().collect();
    if models.is_empty() {
        return format!("{}\n", paint.dim("  нет данных метрик"));
    }

    let total = models.len();
    let stable_n = models
        .iter()
        .filter(|mid| model_status(metrics, mid) == "stable")
        .count();
    let unstable_n = models
        .iter()
        .filter(|mid| model_status(metrics, mid) == "unstable")
        .count();
    let dead_n = models
        .iter()
        .filter(|mid| model_status(metrics, mid) == "dead")
        .count();
    let unknown_n = models
        .iter()
        .filter(|mid| model_status(metrics, mid) == "unknown")
        .count();

    let ttfts = num_values(
        &models
            .iter()
            .map(|mid| avg_ttft(metrics, mid))
            .collect::<Vec<_>>(),
    );
    let avg_ttft_all = if ttfts.is_empty() {
        None
    } else {
        Some(round_to(ttfts.iter().sum::<f64>() / ttfts.len() as f64, 3))
    };
    let min_ttft_all = ttfts
        .iter()
        .copied()
        .reduce(f64::min)
        .map(|value| round_to(value, 3));

    let ttss = num_values(
        &models
            .iter()
            .map(|mid| avg_tts(metrics, mid))
            .collect::<Vec<_>>(),
    );
    let avg_tts_all = if ttss.is_empty() {
        None
    } else {
        Some(round_to(ttss.iter().sum::<f64>() / ttss.len() as f64, 3))
    };

    let tpss = num_values(
        &models
            .iter()
            .map(|mid| avg_tps(metrics, mid))
            .collect::<Vec<_>>(),
    );
    let avg_tps_all = if tpss.is_empty() {
        None
    } else {
        Some(round_to(tpss.iter().sum::<f64>() / tpss.len() as f64, 1))
    };

    let hs = health_score(metrics);
    let bd = health_breakdown(metrics);
    let score_text = if hs >= 70 {
        paint.green(&hs.to_string())
    } else if hs >= 40 {
        paint.yellow(&hs.to_string())
    } else {
        paint.red(&hs.to_string())
    };

    let mut out = String::new();
    out.push_str(&format!("{}\n", paint.bold("  СТАТИСТИКА")));
    out.push_str(&format!(
        "  {} {total}   {}\n",
        paint.dim("моделей в истории:"),
        paint.dim("(только проверенные, не весь каталог)")
    ));
    out.push_str(&format!(
        "  {}         {stable_n}   {} {unstable_n}   {} {dead_n}   {} {unknown_n}\n",
        paint.green("stable:"),
        paint.yellow("unstable:"),
        paint.red("dead:"),
        paint.dim("unknown:")
    ));
    match avg_ttft_all {
        Some(value) => out.push_str(&format!(
            "  {}    {}s\n",
            paint.dim("средний TTFT:"),
            num_text(value)
        )),
        None => out.push('\n'),
    }
    match min_ttft_all {
        Some(value) => out.push_str(&format!(
            "  {} {}s\n",
            paint.dim("минимальный TTFT:"),
            num_text(value)
        )),
        None => out.push('\n'),
    }
    match avg_tts_all {
        Some(value) => out.push_str(&format!(
            "  {}     {}s\n",
            paint.dim("средний TTS:"),
            num_text(value)
        )),
        None => out.push('\n'),
    }
    match avg_tps_all {
        Some(value) => out.push_str(&format!(
            "  {}     {} tok/s\n",
            paint.dim("средний TPS:"),
            num_text(value)
        )),
        None => out.push('\n'),
    }
    out.push_str(&format!(
        "  {}    {score_text}/100   {}\n",
        paint.dim("health score:"),
        paint.dim(&format!("среднее по {total} моделям истории"))
    ));
    out.push_str(&format!(
        "    {} {:.1}/40 · {} {:.1}/30 · {} {:.1}/20 · {} {:.1}/10\n",
        paint.dim("статус"),
        bd["status"].as_f64().unwrap_or(0.0),
        paint.dim("success"),
        bd["success"].as_f64().unwrap_or(0.0),
        paint.dim("TTFT"),
        bd["ttft"].as_f64().unwrap_or(0.0),
        paint.dim("TPS"),
        bd["tps"].as_f64().unwrap_or(0.0)
    ));
    let worst = bd.get("worst").filter(|value| value.is_array());
    let best = bd.get("best").filter(|value| value.is_array());
    if let (Some(worst), Some(best)) = (worst, best) {
        if bd["models"].as_u64().unwrap_or(0) > 1 {
            out.push_str(&format!(
                "    {} {} ({})   {} {} ({})\n",
                paint.dim("худшая:"),
                vtext(worst.get(0)),
                vtext(worst.get(1)),
                paint.dim("лучшая:"),
                vtext(best.get(0)),
                vtext(best.get(1))
            ));
        }
    }
    out.push('\n');
    out
}

/// Детальная информация о модели.
pub fn render_info(paint: &Paint, model_id: &str, metrics: &Metrics) -> String {
    let Some(st) = full_stats(metrics, model_id) else {
        return format!(
            "{}\n",
            paint.dim(&format!("  нет данных для {model_id}"))
        );
    };

    let status = st["status"].as_str().unwrap_or("dead");
    let status_text = match status {
        "stable" => paint.green("stable"),
        "unstable" => paint.yellow("unstable"),
        _ => paint.red("dead"),
    };
    let rate = st["success_rate"].as_i64().unwrap_or(0);
    let rate_text = format!("{rate}%");
    let rate_colored = if rate >= 80 {
        paint.green(&rate_text)
    } else {
        paint.yellow(&rate_text)
    };

    let mut out = String::new();
    out.push_str(&format!(
        "{}\n",
        paint.bold(&format!("  МОДЕЛЬ: {model_id}"))
    ));
    out.push_str(&format!(
        "  {}         {status_text}\n",
        paint.dim("статус:")
    ));
    out.push_str(&format!(
        "  {}       {} ({} OK / {} ERR / {} NO)\n",
        paint.dim("проверок:"),
        st["total"],
        paint.green(&st["ok"].to_string()),
        paint.red(&st["err"].to_string()),
        paint.yellow(&st["no"].to_string())
    ));
    out.push_str(&format!(
        "  {}   {rate_colored}\n",
        paint.dim("success rate:")
    ));
    for (label, field, indents) in [
        ("средний TTFT:", "avg_ttft", 3),
        ("мин TTFT:", "min_ttft", 7),
        ("макс TTFT:", "max_ttft", 6),
    ] {
        match st.get(field).filter(|value| !value.is_null()) {
            Some(value) => out.push_str(&format!(
                "  {}{}   {}s\n",
                paint.dim(label),
                " ".repeat(indents),
                value
            )),
            None => out.push('\n'),
        }
    }
    let mut optional = String::new();
    for (label, field, indents, suffix) in [
        ("средний TTS:", "avg_tts", 4, "s"),
        ("средний TPS:", "avg_tps", 4, " tok/s"),
    ] {
        if let Some(value) = st.get(field).filter(|value| !value.is_null()) {
            optional.push_str(&format!(
                "  {}{}   {value}{suffix}\n",
                paint.dim(label),
                " ".repeat(indents)
            ));
        } else {
            optional.push('\n');
        }
    }
    out.push_str(&optional);
    if let Some(min_tps) = st.get("min_tps").filter(|value| !value.is_null()) {
        out.push_str(&format!(
            "  {}   {min_tps} / {} tok/s\n",
            paint.dim("TPS min/max:"),
            vtext(st.get("max_tps"))
        ));
    }
    out.push_str(&format!(
        "  {}    {}\n",
        paint.dim("первый тест:"),
        vtext(st.get("first_seen"))
    ));
    out.push_str(&format!(
        "  {}      {}\n",
        paint.dim("последний:"),
        vtext(st.get("last_seen"))
    ));
    if let Some(fps) = st.get("fingerprints").and_then(Value::as_array) {
        if !fps.is_empty() {
            let names: Vec<String> = fps
                .iter()
                .map(|item| item.as_str().unwrap_or("").to_string())
                .collect();
            out.push_str(&format!(
                "  {}   {}\n",
                paint.dim("fingerprints:"),
                names.join(", ")
            ));
        }
    }
    if let Some(changed) = st.get("fp_changed").filter(|value| !value.is_null()) {
        out.push_str(&format!(
            "  {} {} → {}\n",
            paint.red("fingerprint сменился:"),
            vtext(changed.get("from")),
            vtext(changed.get("to"))
        ));
    }
    if let Some(error) = st
        .get("last_error")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
    {
        out.push_str(&format!(
            "  {} {}\n",
            paint.dim("последняя ошибка:"),
            paint.red(error)
        ));
    }
    out.push('\n');
    out
}

/// ASCII-график TTFT по последним замерам.
pub fn render_history_ascii(
    paint: &Paint,
    model_id: &str,
    metrics: &Metrics,
    width: usize,
) -> String {
    let Some(hist) = metrics.get(model_id) else {
        return format!(
            "{}\n",
            paint.dim(&format!("  нет истории для {model_id}"))
        );
    };
    if hist.is_empty() {
        return format!(
            "{}\n",
            paint.dim(&format!("  нет истории для {model_id}"))
        );
    }

    let ok_entries: Vec<(&str, f64)> = hist
        .iter()
        .filter(|item| item.get("status").and_then(Value::as_str) == Some("OK"))
        .filter_map(|item| {
            let ts = item.get("ts").and_then(Value::as_str).unwrap_or("");
            let ttft = item.get("ttft").and_then(Value::as_f64)?;
            Some((ts, ttft))
        })
        .collect();
    if ok_entries.is_empty() {
        return format!(
            "{}\n",
            paint.dim(&format!("  нет успешных замеров для {model_id}"))
        );
    }

    let max_ttft = ok_entries
        .iter()
        .map(|(_, ttft)| *ttft)
        .fold(f64::NEG_INFINITY, f64::max);
    let min_ttft = ok_entries
        .iter()
        .map(|(_, ttft)| *ttft)
        .fold(f64::INFINITY, f64::min);
    let span = if max_ttft - min_ttft == 0.0 {
        1.0
    } else {
        max_ttft - min_ttft
    };

    let mut out = String::new();
    out.push_str(&format!(
        "{}\n",
        paint.bold(&format!("  ИСТОРИЯ TTFT: {model_id}"))
    ));
    let start = ok_entries.len().saturating_sub(20);
    for (ts, ttft) in &ok_entries[start..] {
        let bar_len = (((ttft - min_ttft) / span) * width as f64) as usize;
        let bar_len = bar_len.min(width);
        let bar = format!("{}{}", "█".repeat(bar_len), "░".repeat(width - bar_len));
        let time_str = clock(ts);
        let colored = if *ttft < 2.0 {
            paint.green(&bar)
        } else if *ttft < 5.0 {
            paint.yellow(&bar)
        } else {
            paint.red(&bar)
        };
        out.push_str(&format!("  {time_str} {colored} {ttft:.3}s\n"));
    }
    out.push('\n');
    out
}

/// Спарклайн значений: пропуски выкидываются, шкала от min до max.
pub fn sparkline(values: &[Option<f64>]) -> String {
    let vals: Vec<f64> = values.iter().filter_map(|value| *value).collect();
    if vals.is_empty() {
        return String::new();
    }
    let lo = vals.iter().copied().fold(f64::INFINITY, f64::min);
    let hi = vals.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if hi == lo {
        return SPARK[3].to_string().repeat(vals.len());
    }
    let last = SPARK.len() - 1;
    vals.iter()
        .map(|value| {
            let index = (((value - lo) / (hi - lo)) * last as f64) as usize;
            SPARK[index.min(last)]
        })
        .collect()
}

/// Компактный тренд TTFT/TTS/TPS по полной истории.
pub fn render_trend(
    paint: &Paint,
    model_id: &str,
    entries: &[Value],
    limit: usize,
) -> String {
    let filtered: Vec<&Value> = entries
        .iter()
        .filter(|entry| {
            entry
                .get("model")
                .and_then(Value::as_str)
                .map(|name| name == model_id)
                .unwrap_or(true)
        })
        .collect();
    let start = filtered.len().saturating_sub(limit);
    let entries = &filtered[start..];
    if entries.is_empty() {
        return format!(
            "{}\n",
            paint.dim(&format!("  нет истории для {model_id}"))
        );
    }

    let ok: Vec<&Value> = entries
        .iter()
        .filter(|entry| entry.get("status").and_then(Value::as_str) == Some("OK"))
        .copied()
        .collect();
    if ok.is_empty() {
        return format!(
            "{}\n",
            paint.dim(&format!("  нет успешных замеров для {model_id}"))
        );
    }

    let mut out = String::new();
    out.push_str(&format!("{}\n", paint.bold(&format!("  ТРЕНД: {model_id}"))));
    out.push_str(&format!(
        "{}\n",
        paint.dim(&format!(
            "  {} → {}  ({} успешных)",
            vtext(ok[0].get("ts")).replace("None", "?"),
            vtext(ok[ok.len() - 1].get("ts")).replace("None", "?"),
            ok.len()
        ))
    ));
    for (label, field, unit) in [
        ("TTFT", "ttft", "s"),
        ("TTS", "tts", "s"),
        ("TPS", "tps", " tok/s"),
    ] {
        let values: Vec<Option<f64>> = ok
            .iter()
            .map(|entry| entry.get(field).and_then(Value::as_f64))
            .collect();
        let present: Vec<f64> = values.iter().filter_map(|value| *value).collect();
        if present.is_empty() {
            continue;
        }
        let last = *present.last().unwrap_or(&0.0);
        let min = present.iter().copied().fold(f64::INFINITY, f64::min);
        let max = present.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let label_s = format!("{label}:");
        out.push_str(&format!(
            "  {:<8} {:<42} {}{unit}  {} {}{unit}  {} {}{unit}\n",
            paint.dim(&label_s),
            sparkline(&values),
            num_text(last),
            paint.dim("min"),
            num_text(min),
            paint.dim("max"),
            num_text(max)
        ));
    }

    let fp_changes = entries
        .iter()
        .filter(|entry| {
            entry
                .get("fp_changed")
                .map(|value| !value.is_null() && value != &Value::Bool(false))
                .unwrap_or(false)
        })
        .count();
    if fp_changes > 0 {
        out.push_str(&format!(
            "  {}\n",
            paint.red(&format!("⚠ fingerprint менялся {fp_changes} раз"))
        ));
    }
    let errors: Vec<&&Value> = entries
        .iter()
        .filter(|entry| {
            entry.get("status").and_then(Value::as_str) != Some("OK")
                && entry
                    .get("msg")
                    .and_then(Value::as_str)
                    .map(|msg| !msg.is_empty())
                    .unwrap_or(false)
        })
        .collect();
    if let Some(last) = errors.last() {
        out.push_str(&format!(
            "  {} {}\n",
            paint.dim("последняя ошибка:"),
            paint.red(&vtext(last.get("msg")))
        ));
    }
    out.push('\n');
    out
}

/// Когда каждая модель появилась и сколько живёт.
pub fn render_lifetime(paint: &Paint, metrics: &Metrics) -> String {
    let lf = lifetime(metrics);
    let Some(map) = lf.as_object() else {
        return format!("{}\n", paint.dim("  нет данных"));
    };
    if map.is_empty() {
        return format!("{}\n", paint.dim("  нет данных"));
    }

    let mut rows: Vec<(&String, &Value)> = map.iter().collect();
    rows.sort_by(|left, right| {
        left.1["first_seen"]
            .as_str()
            .unwrap_or("")
            .cmp(right.1["first_seen"].as_str().unwrap_or(""))
    });

    let mut out = String::new();
    out.push_str(&format!(
        "{}\n",
        paint.bold("  ВРЕМЯ ЖИЗНИ МОДЕЛЕЙ")
    ));
    out.push_str("  Модель                             Появилась          Проверок  Успешно \n");
    for (mid, info) in rows {
        let first = vtext(info.get("first_seen"));
        let checks = info["checks"].as_u64().unwrap_or(0);
        let successful = info["successful"].as_u64().unwrap_or(0);
        let success_s = if successful == checks {
            paint.green(&successful.to_string())
        } else {
            format!("{}/{}", paint.yellow(&successful.to_string()), checks)
        };
        out.push_str(&format!(
            "  {:<34} {:<18} {:<9} {:<8}\n",
            mid, first, checks, success_s
        ));
    }
    out.push('\n');
    out
}

/// Найти и показать аномалии.
pub fn render_anomalies(paint: &Paint, metrics: &Metrics) -> String {
    let anomalies = find_anomalies(metrics);
    if anomalies.is_empty() {
        return format!("{}\n", paint.green("  аномалий не найдено"));
    }

    let mut out = String::new();
    out.push_str(&format!(
        "{}\n",
        paint.red(&paint.bold(&format!("  АНОМАЛИИ ({})", anomalies.len())))
    ));
    for anomaly in &anomalies {
        let model = vtext(anomaly.get("model"));
        let line = match anomaly["type"].as_str().unwrap_or("") {
            "ttft_spike" => format!(
                "{}: TTFT вырос {}x ({}s → {}s)",
                model,
                vtext(anomaly.get("ratio")),
                vtext(anomaly.get("avg_older")),
                vtext(anomaly.get("avg_recent"))
            ),
            "tts_spike" => format!(
                "{}: TTS вырос {}x ({}s → {}s)",
                model,
                vtext(anomaly.get("ratio")),
                vtext(anomaly.get("avg_older")),
                vtext(anomaly.get("avg_recent"))
            ),
            "tps_drop" => format!(
                "{}: TPS упал {}x ({} → {} tok/s)",
                model,
                vtext(anomaly.get("ratio")),
                vtext(anomaly.get("avg_older")),
                vtext(anomaly.get("avg_recent"))
            ),
            "success_drop" => {
                let older = anomaly["older_rate"].as_f64().unwrap_or(0.0) * 100.0;
                let recent = anomaly["recent_rate"].as_f64().unwrap_or(0.0) * 100.0;
                format!(
                    "{}: success rate упал ({}% → {}%)",
                    model,
                    num_text(older),
                    num_text(recent)
                )
            }
            "fingerprint_change" => format!(
                "{}: сменился fingerprint ({} → {})",
                model,
                vtext(anomaly.get("from")),
                vtext(anomaly.get("to"))
            ),
            _ => continue,
        };
        out.push_str(&format!("  {} {line}\n", paint.red("⚠")));
    }
    out.push('\n');
    out
}

/// Группировка моделей по `owned_by` из кэша каталога.
pub fn render_grouped_by_owner(
    paint: &Paint,
    metrics: &Metrics,
    owned: Option<&BTreeMap<String, String>>,
) -> String {
    let mut groups: BTreeMap<String, Vec<&String>> = BTreeMap::new();
    for mid in metrics.keys() {
        let explicit = owned
            .and_then(|map| map.get(mid))
            .filter(|owner| !owner.is_empty())
            .cloned();
        let owner = explicit.unwrap_or_else(|| {
            if let Some((prefix, _)) = mid.split_once('/') {
                prefix.to_string()
            } else if let Some((prefix, _)) = mid.split_once('-') {
                prefix.to_string()
            } else {
                "other".to_string()
            }
        });
        groups
            .entry(owner.to_lowercase())
            .or_default()
            .push(mid);
    }

    let mut out = String::new();
    out.push_str(&format!(
        "{}\n",
        paint.bold("  ГРУППИРОВКА ПО ПРОВАЙДЕРУ")
    ));
    for (owner, models) in &groups {
        let stable_n = models
            .iter()
            .filter(|mid| model_status(metrics, mid) == "stable")
            .count();
        let dead_n = models
            .iter()
            .filter(|mid| model_status(metrics, mid) == "dead")
            .count();
        let mut status_str = if stable_n > 0 {
            format!("{} stable", paint.green(&stable_n.to_string()))
        } else {
            String::new()
        };
        if dead_n > 0 {
            if !status_str.is_empty() {
                status_str.push(' ');
            }
            status_str.push_str(&format!("{} dead", paint.red(&dead_n.to_string())));
        }
        out.push_str(&format!(
            "  {:<30} {:>2} моделей  {status_str}\n",
            blue(paint, owner),
            models.len()
        ));
    }
    out.push('\n');
    out
}

/// Вывод результатов бенчмарка.
pub fn render_bench_results(paint: &Paint, results: &[Value], _model_id: &str) -> String {
    let mut out = String::new();
    for row in results {
        out.push_str(&format!(
            "  {} #{}\n",
            paint.dim("промпт"),
            vtext(row.get("prompt"))
        ));
        if row.get("status").and_then(Value::as_str) == Some("OK") {
            let tps_s = match row.get("tps").filter(|value| !value.is_null()) {
                Some(value) => format!("{value} tok/s"),
                None => "-".to_string(),
            };
            let tts_s = match row.get("tts").filter(|value| !value.is_null()) {
                Some(value) => format!("{value}s"),
                None => "-".to_string(),
            };
            out.push_str(&format!(
                "    {} {}s  {} {tts_s}  {} {tps_s}\n",
                paint.dim("TTFT:"),
                vtext(row.get("ttft")),
                paint.dim("TTS:"),
                paint.dim("TPS:")
            ));
            out.push_str(&format!(
                "    {} {}  {} {} симв.\n",
                paint.dim("токенов:"),
                vtext(row.get("tokens")),
                paint.dim("длина:"),
                vtext(row.get("len"))
            ));
            let text = row.get("content").and_then(Value::as_str).unwrap_or("");
            let chars: Vec<char> = text.chars().collect();
            let shown = if chars.len() > 120 {
                format!("{}...", chars[..120].iter().collect::<String>())
            } else {
                text.to_string()
            };
            out.push_str(&format!("    {}\n", paint.dim(&shown)));
        } else {
            let reason = row
                .get("msg")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    row.get("status")
                        .and_then(Value::as_str)
                        .filter(|value| !value.is_empty())
                        .unwrap_or("?")
                        .to_string()
                });
            out.push_str(&format!(
                "    {}\n",
                paint.red(&format!("ошибка: {reason}"))
            ));
        }
    }
    out.push('\n');
    out
}

/// A/B сравнение двух моделей.
pub fn render_compare_results(
    paint: &Paint,
    results: &[Value],
    model_a: &str,
    model_b: &str,
) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "{}\n",
        paint.bold(&format!("  СРАВНЕНИЕ: {model_a} vs {model_b}"))
    ));
    out.push_str(
        "  Промпт   TTFT A    TTFT B    TPS A    TPS B    Токены A  Токены B \n",
    );
    for row in results {
        let fmt = |key: &str, suffix: &str| match row.get(key).filter(|value| !value.is_null()) {
            Some(value) => format!("{value}{suffix}"),
            None => "-".to_string(),
        };
        let tokens_a = row
            .get("tokens_A")
            .filter(|value| !value.is_null())
            .cloned()
            .unwrap_or_else(|| Value::from(0));
        let tokens_b = row
            .get("tokens_B")
            .filter(|value| !value.is_null())
            .cloned()
            .unwrap_or_else(|| Value::from(0));
        out.push_str(&format!(
            "  #{:<7} {:<9} {:<9} {:<8} {:<8} {:<9} {:<9}\n",
            vtext(row.get("prompt")),
            fmt("ttft_A", ""),
            fmt("ttft_B", ""),
            fmt("tps_A", ""),
            fmt("tps_B", ""),
            tokens_a,
            tokens_b
        ));
    }
    out.push('\n');
    out
}

/// Строка результата замера скорости одной модели.
pub fn render_speed_result(paint: &Paint, model_id: &str, tps: Option<f64>, err: &str) -> String {
    let tail = match tps {
        Some(value) => paint.green(&format!("{} tok/s", num_text(value))),
        None => paint.red(&format!("ошибка: {err}")),
    };
    format!("  {model_id:<34} {tail}\n")
}

/// Отфильтрованный список моделей.
pub fn render_filtered(
    paint: &Paint,
    models: &[String],
    tag: Option<&str>,
    metrics: &Metrics,
    tags: &BTreeMap<String, String>,
) -> String {
    let mut sorted: Vec<&String> = models.iter().collect();
    sorted.sort();
    let mut out = String::new();
    for mid in sorted {
        let model_tag = tags.get(mid).map(String::as_str).unwrap_or("");
        if let Some(wanted) = tag.filter(|value| !value.is_empty()) {
            if model_tag != wanted {
                continue;
            }
        }
        let st = model_status(metrics, mid);
        let st_badge = status_badge(paint, st);
        let ttft_s = match avg_ttft(metrics, mid) {
            Some(value) => format!("{value:.3}s"),
            None => "-".to_string(),
        };
        let tag_s = if model_tag.is_empty() {
            String::new()
        } else {
            format!("[{}]", blue(paint, model_tag))
        };
        out.push_str(&format!(
            "  {:<34} {:<9} {:<8} {}\n",
            mid, st_badge, ttft_s, tag_s
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;

    fn sample() -> Metrics {
        let mut metrics = Metrics::new();
        for (hour, ttft) in [(0, 1.0), (1, 2.0), (2, 1.5)] {
            metrics
                .entry("model-x".to_string())
                .or_default()
                .push(json!({
                    "ts": format!("2026-01-01 {hour:02}:00"),
                    "status": "OK",
                    "ttft": ttft,
                    "tts": ttft * 0.5,
                    "total_time": ttft,
                    "tokens": 3,
                    "tps": 3.0 / ttft,
                }));
        }
        metrics
    }

    fn plain() -> Paint {
        Paint::new(false)
    }

    fn temp_paths() -> (tempfile::TempDir, AppPaths) {
        let tmp = tempfile::tempdir().unwrap();
        let config = tmp.path().join("opencode.json");
        let cache = tmp.path().join("cache");
        std::fs::create_dir_all(&cache).unwrap();
        (tmp, AppPaths::new(config, cache))
    }

    #[test]
    fn menu_groups_keys_and_hint() {
        let items = vec![
            (
                "Каталог".to_string(),
                "1".to_string(),
                "добавить".to_string(),
            ),
            (
                "Инструменты".to_string(),
                "c".to_string(),
                "проверка конфига".to_string(),
            ),
        ];
        let text = render_menu(&plain(), &items, Some(80));
        assert!(text.contains("1 добавить"));
        assert!(text.contains("c проверка конфига"));
        assert!(text.contains("q - выход"));
        assert!(!text.contains("Инструменты\n"));
    }

    #[test]
    fn home_status_line_from_metrics() {
        let (_tmp, paths) = temp_paths();
        let metrics = sample();
        let cfg = vec!["model-x".to_string()];
        let live = vec!["model-x".to_string()];
        let text = render_home(
            &plain(),
            &paths,
            &cfg,
            &live,
            &[],
            &[],
            &metrics,
            None,
            &[],
            &[],
            "https://x/v1",
            "1.2.3",
            None,
        );
        assert!(text.contains("health:"));
        assert!(text.contains("stable: 1"));
        assert!(text.contains("проверок: 3"));
        assert!(text.contains("rb-tui v1.2.3"));
    }

    #[test]
    fn clock_formats_iso_and_legacy() {
        assert_eq!(clock("2026-11-23T01:37:00+03:00"), "01:37");
        assert_eq!(clock("2026-11-23 01:37"), "01:37");
    }

    #[test]
    fn age_text_units() {
        assert_eq!(age_text(None), "");
        assert_eq!(age_text(Some(30)), "30 с назад");
        assert_eq!(age_text(Some(120)), "2 мин назад");
        assert_eq!(age_text(Some(7200)), "2 ч назад");
        assert_eq!(age_text(Some(172_800)), "2 дн назад");
    }

    #[test]
    fn report_shows_ide_source_and_key_not_needed() {
        let (_tmp, paths) = temp_paths();
        let meta = CatalogMeta::ide(
            Some(PathBuf::from("/cache/models-cache.json")),
            None,
            Some(90),
            None,
        );
        let text = render_report(
            &plain(),
            &paths,
            &[],
            &["m".to_string()],
            &[],
            &[],
            false,
            "https://x/v1",
            None,
            &[],
            &[],
            Some(&meta),
        );
        assert!(text.contains("источник:"));
        assert!(text.contains("ide"));
        assert!(text.contains("/cache/models-cache.json"));
        assert!(text.contains("1 мин назад"));
        assert!(text.contains("не нужен (IDE-кеш)"));
    }

    #[test]
    fn report_api_source_keeps_missing_key() {
        let (_tmp, paths) = temp_paths();
        let meta = CatalogMeta::api();
        let text = render_report(
            &plain(),
            &paths,
            &[],
            &["m".to_string()],
            &[],
            &[],
            false,
            "https://x/v1",
            None,
            &[],
            &[],
            Some(&meta),
        );
        assert!(text.contains("источник: api"));
        assert!(text.contains("НЕ НАЙДЕН"));
    }

    #[test]
    fn sparkline_handles_empty_flat_and_range() {
        assert_eq!(sparkline(&[]), "");
        assert_eq!(sparkline(&[None, None]), "");
        assert_eq!(
            sparkline(&[Some(2.0), Some(2.0), Some(2.0)]),
            "▄▄▄".to_string()
        );
        assert_eq!(
            sparkline(&[Some(0.0), Some(1.0)]),
            "▁█".to_string()
        );
    }

    #[test]
    fn top_orders_by_ttft() {
        let mut metrics = sample();
        for hour in 0..3 {
            metrics
                .entry("fast".to_string())
                .or_default()
                .push(json!({
                    "ts": format!("2026-01-01 {hour:02}:00"),
                    "status": "OK",
                    "ttft": 0.5,
                    "total_time": 0.5,
                    "tokens": 3,
                }));
        }
        let text = render_top(&plain(), &metrics, 10, "ttft");
        assert!(text.contains("ТОП ПО TTFT (2)"));
        let fast_pos = text.find("fast").unwrap();
        let model_pos = text.find("model-x").unwrap();
        assert!(fast_pos < model_pos);
    }

    #[test]
    fn stats_and_info_show_fields() {
        let metrics = sample();
        let stats = render_stats(&plain(), &metrics);
        assert!(stats.contains("СТАТИСТИКА"));
        assert!(stats.contains("stable:"));
        assert!(stats.contains("health score:"));
        assert!(stats.contains("/40"));
        assert_eq!(
            render_stats(&plain(), &Metrics::new()),
            "  нет данных метрик\n"
        );

        let info = render_info(&plain(), "model-x", &metrics);
        assert!(info.contains("МОДЕЛЬ: model-x"));
        assert!(info.contains("success rate:"));
        assert!(info.contains("100%"));
        assert!(info.contains("первый тест:"));
        assert!(render_info(&plain(), "missing", &metrics).contains("нет данных для missing"));
    }

    #[test]
    fn history_ascii_draws_bars() {
        let text = render_history_ascii(&plain(), "model-x", &sample(), 20);
        assert!(text.contains("ИСТОРИЯ TTFT: model-x"));
        assert!(text.contains('█'));
        assert!(text.contains('░'));
        assert!(text.contains("00:00"));
        assert!(render_history_ascii(&plain(), "none", &sample(), 20).contains("нет истории"));
    }

    #[test]
    fn trend_shows_series_and_errors() {
        let entries = vec![
            json!({"model": "model-x", "ts": "2026-01-01 00:00", "status": "OK",
                   "ttft": 1.0, "tts": 0.5, "tps": 3.0}),
            json!({"model": "model-x", "ts": "2026-01-01 01:00", "status": "ERR",
                   "msg": "boom"}),
            json!({"model": "model-x", "ts": "2026-01-01 02:00", "status": "OK",
                   "ttft": 2.0, "tts": 0.7, "tps": 2.0}),
        ];
        let text = render_trend(&plain(), "model-x", &entries, 40);
        assert!(text.contains("ТРЕНД: model-x"));
        assert!(text.contains("(2 успешных)"));
        assert!(text.contains("TTFT:"));
        assert!(text.contains("TTS:"));
        assert!(text.contains("TPS:"));
        assert!(text.contains("последняя ошибка: boom"));
    }

    #[test]
    fn lifetime_lists_models() {
        let text = render_lifetime(&plain(), &sample());
        assert!(text.contains("ВРЕМЯ ЖИЗНИ МОДЕЛЕЙ"));
        assert!(text.contains("model-x"));
        assert!(text.contains("Успешно"));
        assert!(render_lifetime(&plain(), &Metrics::new()).contains("нет данных"));
    }

    #[test]
    fn anomalies_reported_or_empty() {
        assert!(render_anomalies(&plain(), &Metrics::new()).contains("аномалий не найдено"));
        let mut metrics = Metrics::new();
        for (index, ttft) in [1.0, 1.0, 4.0, 4.0].iter().enumerate() {
            metrics
                .entry("slow".to_string())
                .or_default()
                .push(json!({
                    "ts": format!("2026-01-01 0{index}:00"),
                    "status": "OK",
                    "ttft": ttft,
                }));
        }
        let text = render_anomalies(&plain(), &metrics);
        assert!(text.contains("АНОМАЛИИ ("));
        assert!(text.contains("TTFT вырос"));
    }

    #[test]
    fn grouped_by_owner_uses_map_and_fallback() {
        let mut metrics = sample();
        for hour in 0..3 {
            metrics
                .entry("alpha-other".to_string())
                .or_default()
                .push(json!({
                    "ts": format!("2026-01-01 {hour:02}:00"),
                    "status": "OK",
                    "ttft": 1.0,
                    "total_time": 1.0,
                    "tokens": 3,
                }));
        }
        let text = render_grouped_by_owner(&plain(), &metrics, None);
        assert!(text.contains("ГРУППИРОВКА ПО ПРОВАЙДЕРУ"));
        assert!(text.contains("alpha"));
        assert!(text.contains("model"));

        let mut owned = BTreeMap::new();
        owned.insert("model-x".to_string(), "DeepSeek".to_string());
        let text = render_grouped_by_owner(&plain(), &sample(), Some(&owned));
        assert!(text.contains("deepseek"));
    }

    #[test]
    fn bench_compare_speed_and_filtered() {
        let bench = vec![
            json!({"prompt": 1, "status": "OK", "ttft": 1.0, "tts": 0.5,
                   "tps": 20.0, "tokens": 12, "len": 40, "content": "привет"}),
            json!({"prompt": 2, "status": "ERR", "msg": "timeout"}),
        ];
        let text = render_bench_results(&plain(), &bench, "model-x");
        assert!(text.contains("промпт #1"));
        assert!(text.contains("TTFT: 1.0s"));
        assert!(text.contains("ошибка: timeout"));

        let compare = vec![json!({
            "prompt": 1, "ttft_A": 1.0, "ttft_B": 2.0,
            "tps_A": 10.0, "tps_B": null, "tokens_A": 5,
        })];
        let text = render_compare_results(&plain(), &compare, "a", "b");
        assert!(text.contains("СРАВНЕНИЕ: a vs b"));
        assert!(text.contains("#1"));
        assert!(text.contains("-"));

        assert!(render_speed_result(&plain(), "m", Some(10.0), "").contains("10.0 tok/s"));
        assert!(render_speed_result(&plain(), "m", None, "boom").contains("ошибка: boom"));

        let mut tags = BTreeMap::new();
        tags.insert("model-x".to_string(), "coding".to_string());
        let models = vec!["model-x".to_string(), "beta".to_string()];
        let text = render_filtered(&plain(), &models, Some("coding"), &sample(), &tags);
        assert!(text.contains("model-x"));
        assert!(text.contains("[coding]"));
        assert!(!text.contains("beta"));
    }
}
