//! Метрики проб: горячая история, полный JSONL, статистика и аномалии.
//!
//! Порт `rb_tui/metrics.py`. Записи хранятся как JSON-объекты, чтобы формат
//! файлов совпадал с Python-версией один в один. Пути к файлам передаются
//! явно: так тесты не пишут в домашний кеш пользователя.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;

use chrono::{DateTime, Local, NaiveDateTime, TimeZone, Utc};
use serde_json::{json, Map, Value};

use crate::debug;
use crate::utils::atomic_write;

/// Горячая история: последние `MAX_HISTORY` проверок на модель.
pub type Metrics = BTreeMap<String, Vec<Value>>;

/// Сколько проверок храним в горячем файле.
pub const MAX_HISTORY: usize = 200;

fn round(value: f64, digits: i32) -> f64 {
    let factor = 10f64.powi(digits);
    (value * factor).round() / factor
}

fn number(value: Option<&Value>) -> Option<f64> {
    match value {
        Some(Value::Number(number)) => number.as_f64(),
        _ => None,
    }
}

fn status_of(entry: &Value) -> &str {
    entry.get("status").and_then(Value::as_str).unwrap_or("")
}

fn entry_ts(entry: &Value) -> Option<&Value> {
    entry.get("ts")
}

/// Разобрать метку времени: со смещением или старую локальную без него.
pub fn parse_ts(value: &Value) -> Option<DateTime<Local>> {
    let text = value.as_str()?.trim();
    if text.is_empty() {
        return None;
    }
    if let Ok(parsed) = DateTime::parse_from_rfc3339(text) {
        return Some(parsed.with_timezone(&Local));
    }
    // Python fromisoformat принимает пробел перед смещением и метки без секунд.
    if let Some((date, time)) = text.split_once(' ') {
        if time.contains(['+', '-', 'Z']) {
            let candidate = format!("{date}T{time}");
            if let Ok(parsed) = DateTime::parse_from_rfc3339(&candidate) {
                return Some(parsed.with_timezone(&Local));
            }
        }
    }
    for format in [
        "%Y-%m-%dT%H:%M%:z",
        "%Y-%m-%dT%H:%M:%S%.f%:z",
        "%Y-%m-%d %H:%M:%S%.f%:z",
        "%Y-%m-%d %H:%M %:z",
    ] {
        if let Ok(parsed) = DateTime::parse_from_str(text, format) {
            return Some(parsed.with_timezone(&Local));
        }
    }
    for format in [
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M",
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M",
    ] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(text, format) {
            if let Some(local) = Local.from_local_datetime(&naive).single() {
                return Some(local);
            }
        }
    }
    None
}

fn quarantine(path: &Path) {
    if !path.exists() {
        return;
    }
    let stamp = Local::now().format("%Y%m%d-%H%M%S-%6f");
    let target = format!("{}.corrupt-{stamp}", path.display());
    if let Err(error) = fs::rename(path, &target) {
        debug::warn(
            "metrics",
            "не удалось отложить битый файл метрик",
            &[("error", &error.to_string())],
        );
    }
}

/// Прочитать горячую историю; битый файл откладывается в `.corrupt-*`.
pub fn load_metrics(path: &Path) -> Metrics {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(_) => {
            quarantine(path);
            return Metrics::new();
        }
    };
    match serde_json::from_str::<Metrics>(&text) {
        Ok(metrics) => metrics,
        Err(_) => {
            quarantine(path);
            Metrics::new()
        }
    }
}

/// Записать горячую историю атомарно.
pub fn save_metrics(path: &Path, metrics: &Metrics) -> io::Result<()> {
    let text = serde_json::to_string_pretty(metrics)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    atomic_write(path, &(text + "\n"))
}

/// Добавить проверку в горячую историю.
#[allow(clippy::too_many_arguments)]
pub fn add_metric(
    metrics: &mut Metrics,
    model_id: &str,
    status: &str,
    ttft: Option<f64>,
    total_time: Option<f64>,
    tokens: u64,
    fingerprint: &str,
    msg: &str,
    tts: Option<f64>,
) {
    let history = metrics.entry(model_id.to_string()).or_default();
    let mut entry = Map::new();
    entry.insert(
        "ts".to_string(),
        Value::String(Local::now().format("%Y-%m-%dT%H:%M%:z").to_string()),
    );
    entry.insert("status".to_string(), Value::String(status.to_string()));
    entry.insert(
        "ttft".to_string(),
        ttft.map(Value::from).unwrap_or(Value::Null),
    );
    entry.insert(
        "total_time".to_string(),
        total_time.map(Value::from).unwrap_or(Value::Null),
    );
    entry.insert("tokens".to_string(), Value::from(tokens));
    if let Some(tts) = tts {
        entry.insert("tts".to_string(), Value::from(tts));
    }
    if tokens > 0 {
        if let Some(total) = total_time.filter(|value| *value != 0.0) {
            let window = total - ttft.unwrap_or(0.0);
            let denominator = if window > 0.0 { window } else { total };
            let tps = round(tokens as f64 / denominator, 1);
            entry.insert("tps".to_string(), Value::from(tps));
        }
    }
    if !fingerprint.is_empty() {
        entry.insert(
            "fp".to_string(),
            Value::String(fingerprint.to_string()),
        );
        let previous = history.iter().rev().find_map(|item| {
            item.get("fp")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        });
        if let Some(previous) = previous {
            if previous != fingerprint {
                entry.insert(
                    "fp_changed".to_string(),
                    json!({"from": previous, "to": fingerprint}),
                );
            }
        }
    }
    if !msg.is_empty() {
        entry.insert("msg".to_string(), Value::String(msg.to_string()));
    }
    history.push(Value::Object(entry));
    if history.len() > MAX_HISTORY {
        let overflow = history.len() - MAX_HISTORY;
        history.drain(0..overflow);
    }
}

/// `add_metric` + полная история в JSONL.
#[allow(clippy::too_many_arguments)]
pub fn record_metric(
    history_path: &Path,
    log_path: &Path,
    metrics: &mut Metrics,
    model_id: &str,
    status: &str,
    ttft: Option<f64>,
    total_time: Option<f64>,
    tokens: u64,
    fingerprint: &str,
    msg: &str,
    tts: Option<f64>,
) {
    add_metric(
        metrics,
        model_id,
        status,
        ttft,
        total_time,
        tokens,
        fingerprint,
        msg,
        tts,
    );
    let Some(last) = metrics.get(model_id).and_then(|history| history.last()) else {
        return;
    };
    let mut entry = last.as_object().cloned().unwrap_or_default();
    entry.insert("model".to_string(), Value::String(model_id.to_string()));
    if let Err(error) = crate::utils::append_jsonl(log_path, &Value::Object(entry)) {
        debug::warn(
            "metrics",
            "не удалось дописать полную историю метрик",
            &[("error", &error.to_string())],
        );
    }
    let _ = history_path;
}

/// Прочитать полную историю из JSONL; при отсутствии — горячий хвост.
pub fn load_history(
    history_path: &Path,
    log_path: &Path,
    model_id: Option<&str>,
    limit: Option<usize>,
) -> Vec<Value> {
    let mut entries = Vec::new();
    match fs::read_to_string(log_path) {
        Ok(text) => {
            for line in text.lines() {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                let Ok(item) = serde_json::from_str::<Value>(line) else {
                    continue;
                };
                if let Some(model_id) = model_id {
                    if item.get("model").and_then(Value::as_str) != Some(model_id) {
                        continue;
                    }
                }
                entries.push(item);
            }
        }
        Err(error) => {
            debug::warn(
                "metrics",
                "не удалось прочитать полную историю метрик",
                &[("error", &error.to_string())],
            );
        }
    }

    if entries.is_empty() {
        let data = load_metrics(history_path);
        if let Some(model_id) = model_id {
            if let Some(history) = data.get(model_id) {
                for item in history {
                    let mut entry = item.as_object().cloned().unwrap_or_default();
                    entry.insert("model".to_string(), Value::String(model_id.to_string()));
                    entries.push(Value::Object(entry));
                }
            }
        } else {
            for (mid, history) in &data {
                for item in history {
                    let mut entry = item.as_object().cloned().unwrap_or_default();
                    entry.insert("model".to_string(), Value::String(mid.clone()));
                    entries.push(Value::Object(entry));
                }
            }
        }
    }

    if let Some(limit) = limit.filter(|limit| *limit > 0) {
        if entries.len() > limit {
            entries = entries.split_off(entries.len() - limit);
        }
    }
    entries
}

/// Удалить из JSONL и горячего хвоста записи старше `days` дней.
pub fn prune_history(history_path: &Path, log_path: &Path, days: i64) -> (usize, usize) {
    let cutoff = Local::now().timestamp() as f64 - days as f64 * 86400.0;
    let mut kept: Vec<String> = Vec::new();
    let mut removed = 0usize;
    let text = match fs::read_to_string(log_path) {
        Ok(text) => text,
        Err(_) => return (0, 0),
    };
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let parsed = serde_json::from_str::<Value>(line).ok().and_then(|item| {
            entry_ts(&item).and_then(parse_ts)
        });
        match parsed {
            Some(stamp) if stamp.timestamp() as f64 >= cutoff => kept.push(line.to_string()),
            _ => removed += 1,
        }
    }
    if removed > 0 {
        let mut content = kept.join("\n");
        if !kept.is_empty() {
            content.push('\n');
        }
        if let Err(error) = atomic_write(log_path, &content) {
            debug::warn(
                "metrics",
                "не удалось переписать журнал метрик",
                &[("error", &error.to_string())],
            );
        }
    }

    let mut data = load_metrics(history_path);
    let mut changed = false;
    for mid in data.keys().cloned().collect::<Vec<_>>() {
        let history = data.get(&mid).cloned().unwrap_or_default();
        let mut fresh = Vec::new();
        for item in &history {
            match entry_ts(item).and_then(parse_ts) {
                Some(stamp) if (stamp.timestamp() as f64) < cutoff => changed = true,
                Some(_) => fresh.push(item.clone()),
                None => fresh.push(item.clone()),
            }
        }
        if fresh.is_empty() {
            data.remove(&mid);
            changed = true;
        } else if fresh.len() != history.len() {
            data.insert(mid, fresh);
        }
    }
    if changed {
        let _ = save_metrics(history_path, &data);
    }
    (kept.len(), removed)
}

/// Статус модели по истории: stable / unstable / dead / unknown.
pub fn model_status(metrics: &Metrics, model_id: &str) -> &'static str {
    let Some(history) = metrics.get(model_id) else {
        return "unknown";
    };
    if history.is_empty() {
        return "unknown";
    }
    let ok = history
        .iter()
        .filter(|item| status_of(item) == "OK")
        .count();
    let recent = if history.len() >= 10 {
        &history[history.len() - 10..]
    } else {
        &history[..]
    };
    let recent_ok = recent
        .iter()
        .filter(|item| status_of(item) == "OK")
        .count();
    let recent_rate = if recent.is_empty() {
        0.0
    } else {
        recent_ok as f64 / recent.len() as f64
    };
    if recent_rate >= 0.8 && ok >= 3 {
        "stable"
    } else if recent_rate >= 0.3 {
        "unstable"
    } else {
        "dead"
    }
}

/// Кандидаты спрятать: dead, а с `include_unstable` ещё и unstable.
pub fn weak_models(
    metrics: &Metrics,
    models: Option<&[String]>,
    include_unstable: bool,
) -> Vec<(String, String)> {
    let wanted = |status: &str| -> bool {
        status == "dead" || (include_unstable && status == "unstable")
    };
    let mut found: Vec<(String, String)> = match models {
        Some(models) => models
            .iter()
            .map(|mid| (mid.clone(), model_status(metrics, mid).to_string()))
            .collect(),
        None => metrics
            .keys()
            .map(|mid| (mid.clone(), model_status(metrics, mid).to_string()))
            .collect(),
    };
    found.retain(|(_, status)| wanted(status));
    found.sort_by(|left, right| {
        let left_dead = left.1 == "dead";
        let right_dead = right.1 == "dead";
        right_dead
            .cmp(&left_dead)
            .then_with(|| left.0.cmp(&right.0))
    });
    found
}

/// Модель недавно падала и ещё не перепроверялась.
pub fn recently_dead(metrics: &Metrics, model_id: &str, days: i64) -> bool {
    if model_status(metrics, model_id) != "dead" {
        return false;
    }
    let Some(history) = metrics.get(model_id) else {
        return false;
    };
    let Some(last) = history.last() else {
        return false;
    };
    let Some(stamp) = entry_ts(last).and_then(parse_ts) else {
        return false;
    };
    let age_seconds = Utc::now()
        .signed_duration_since(stamp.with_timezone(&Utc))
        .num_seconds() as f64;
    let age_days = age_seconds / 86400.0;
    age_days <= days.max(0) as f64
}

/// Средний TTFT среди успешных запросов.
pub fn avg_ttft(metrics: &Metrics, model_id: &str) -> Option<f64> {
    let history = metrics.get(model_id)?;
    let values: Vec<f64> = history
        .iter()
        .filter(|item| status_of(item) == "OK")
        .filter_map(|item| number(item.get("ttft")))
        .collect();
    if values.is_empty() {
        return None;
    }
    Some(round(
        values.iter().sum::<f64>() / values.len() as f64,
        3,
    ))
}

/// Среднее время до второго токена (только стриминговые замеры).
pub fn avg_tts(metrics: &Metrics, model_id: &str) -> Option<f64> {
    let history = metrics.get(model_id)?;
    let values: Vec<f64> = history
        .iter()
        .filter(|item| status_of(item) == "OK")
        .filter_map(|item| number(item.get("tts")))
        .collect();
    if values.is_empty() {
        return None;
    }
    Some(round(
        values.iter().sum::<f64>() / values.len() as f64,
        3,
    ))
}

/// Средняя скорость генерации, токенов в секунду.
pub fn avg_tps(metrics: &Metrics, model_id: &str) -> Option<f64> {
    let history = metrics.get(model_id)?;
    let values: Vec<f64> = history
        .iter()
        .filter(|item| status_of(item) == "OK")
        .filter_map(|item| number(item.get("tps")))
        .collect();
    if values.is_empty() {
        return None;
    }
    Some(round(
        values.iter().sum::<f64>() / values.len() as f64,
        1,
    ))
}

/// Процент успешных запросов.
pub fn success_rate(metrics: &Metrics, model_id: &str) -> Option<i64> {
    let history = metrics.get(model_id)?;
    if history.is_empty() {
        return None;
    }
    let ok = history
        .iter()
        .filter(|item| status_of(item) == "OK")
        .count();
    Some((ok as f64 / history.len() as f64 * 100.0).round() as i64)
}

fn values_for(history: &[Value], field: &str) -> Vec<f64> {
    history
        .iter()
        .filter(|item| status_of(item) == "OK")
        .filter_map(|item| number(item.get(field)))
        .collect()
}

fn avg_round(values: &[f64], digits: i32) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    Some(round(
        values.iter().sum::<f64>() / values.len() as f64,
        digits,
    ))
}

fn minmax_round(values: &[f64], digits: i32) -> (Option<f64>, Option<f64>) {
    if values.is_empty() {
        return (None, None);
    }
    let min = values.iter().cloned().fold(f64::INFINITY, f64::min);
    let max = values.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    (Some(round(min, digits)), Some(round(max, digits)))
}

/// Полная статистика по модели.
pub fn full_stats(metrics: &Metrics, model_id: &str) -> Option<Value> {
    let history = metrics.get(model_id)?;
    if history.is_empty() {
        return None;
    }
    let total = history.len();
    let ok = history
        .iter()
        .filter(|item| status_of(item) == "OK")
        .count();
    let err = history
        .iter()
        .filter(|item| status_of(item) == "ERR")
        .count();
    let no = history
        .iter()
        .filter(|item| status_of(item) == "NO")
        .count();

    let ttfts = values_for(history, "ttft");
    let ttss = values_for(history, "tts");
    let tpss = values_for(history, "tps");
    let (min_t, max_t) = minmax_round(&ttfts, 3);
    let (min_s, max_s) = minmax_round(&ttss, 3);
    let (min_p, max_p) = minmax_round(&tpss, 1);

    let mut fingerprints: Vec<String> = Vec::new();
    for item in history {
        if let Some(fp) = item
            .get("fp")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
        {
            if !fingerprints.iter().any(|known| known == fp) {
                fingerprints.push(fp.to_string());
            }
        }
    }

    let mut last_error = String::new();
    for item in history.iter().rev() {
        if status_of(item) != "OK" {
            if let Some(msg) = item
                .get("msg")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
            {
                last_error = msg.to_string();
                break;
            }
        }
    }

    let last_fp_change = history.iter().rev().find_map(|item| {
        item.get("fp_changed")
            .filter(|value| !value.is_null())
            .cloned()
    });

    let first_seen = history
        .first()
        .and_then(|item| item.get("ts"))
        .cloned()
        .unwrap_or(Value::Null);
    let last_seen = history
        .last()
        .and_then(|item| item.get("ts"))
        .cloned()
        .unwrap_or(Value::Null);
    let last_status = history
        .last()
        .and_then(|item| item.get("status"))
        .cloned()
        .unwrap_or(Value::Null);

    Some(json!({
        "total": total,
        "ok": ok,
        "err": err,
        "no": no,
        "success_rate": if total > 0 { (ok as f64 / total as f64 * 100.0).round() as i64 } else { 0 },
        "avg_ttft": avg_round(&ttfts, 3),
        "min_ttft": min_t,
        "max_ttft": max_t,
        "avg_tts": avg_round(&ttss, 3),
        "min_tts": min_s,
        "max_tts": max_s,
        "avg_tps": avg_round(&tpss, 1),
        "min_tps": min_p,
        "max_tps": max_p,
        "fingerprints": fingerprints,
        "fp_changed": last_fp_change.unwrap_or(Value::Null),
        "last_status": last_status,
        "last_error": last_error,
        "status": model_status(metrics, model_id),
        "first_seen": first_seen,
        "last_seen": last_seen,
    }))
}

/// Когда каждая модель появилась и когда последний раз видна.
pub fn lifetime(metrics: &Metrics) -> Value {
    let mut result = Map::new();
    for (mid, history) in metrics {
        if history.is_empty() {
            continue;
        }
        let first = history
            .first()
            .and_then(|item| item.get("ts"))
            .cloned()
            .unwrap_or(Value::Null);
        let last = history
            .last()
            .and_then(|item| item.get("ts"))
            .cloned()
            .unwrap_or(Value::Null);
        let ok = history
            .iter()
            .filter(|item| status_of(item) == "OK")
            .count();
        result.insert(
            mid.clone(),
            json!({
                "first_seen": first,
                "last_seen": last,
                "checks": history.len(),
                "successful": ok,
            }),
        );
    }
    Value::Object(result)
}

fn ok_numbers(history: &[Value], field: &str) -> Vec<f64> {
    history
        .iter()
        .filter(|item| status_of(item) == "OK")
        .filter_map(|item| number(item.get(field)))
        .collect()
}

/// Найти аномалии с порогами по умолчанию.
pub fn find_anomalies(metrics: &Metrics) -> Vec<Value> {
    find_anomalies_with(metrics, 1.5, 0.3)
}

/// Найти аномалии: скачок TTFT/TTS, падение TPS или success rate и смену fp.
pub fn find_anomalies_with(metrics: &Metrics, threshold: f64, min_delta: f64) -> Vec<Value> {
    let mut anomalies = Vec::new();
    for (mid, history) in metrics {
        if history.len() < 4 {
            continue;
        }

        let ttfts = ok_numbers(history, "ttft");
        if ttfts.len() >= 4 {
            let recent = &ttfts[ttfts.len() - 2..];
            let older = &ttfts[..ttfts.len() - 2];
            let avg_older = older.iter().sum::<f64>() / older.len() as f64;
            let avg_recent = recent.iter().sum::<f64>() / recent.len() as f64;
            if avg_older > 0.0
                && avg_recent > avg_older * threshold
                && avg_recent - avg_older >= min_delta
            {
                anomalies.push(json!({
                    "model": mid,
                    "type": "ttft_spike",
                    "avg_older": round(avg_older, 3),
                    "avg_recent": round(avg_recent, 3),
                    "ratio": round(avg_recent / avg_older, 2),
                }));
            }
        }

        let ttss = ok_numbers(history, "tts");
        if ttss.len() >= 4 {
            let recent = &ttss[ttss.len() - 2..];
            let older = &ttss[..ttss.len() - 2];
            let avg_older = older.iter().sum::<f64>() / older.len() as f64;
            let avg_recent = recent.iter().sum::<f64>() / recent.len() as f64;
            if avg_older > 0.0
                && avg_recent > avg_older * threshold
                && avg_recent - avg_older >= min_delta / 2.0
            {
                anomalies.push(json!({
                    "model": mid,
                    "type": "tts_spike",
                    "avg_older": round(avg_older, 3),
                    "avg_recent": round(avg_recent, 3),
                    "ratio": round(avg_recent / avg_older, 2),
                }));
            }
        }

        let tpss = ok_numbers(history, "tps");
        if tpss.len() >= 4 {
            let recent = &tpss[tpss.len() - 2..];
            let older = &tpss[..tpss.len() - 2];
            let avg_older = older.iter().sum::<f64>() / older.len() as f64;
            let avg_recent = recent.iter().sum::<f64>() / recent.len() as f64;
            if avg_older > 0.0
                && avg_recent < avg_older * 0.6
                && avg_older - avg_recent >= 1.0
            {
                anomalies.push(json!({
                    "model": mid,
                    "type": "tps_drop",
                    "avg_older": round(avg_older, 1),
                    "avg_recent": round(avg_recent, 1),
                    "ratio": round(avg_recent / avg_older, 2),
                }));
            }
        }

        let recent_hist = if history.len() > 5 {
            &history[history.len() - 5..]
        } else {
            &history[..]
        };
        let older_hist = if history.len() > 5 {
            &history[..history.len() - 5]
        } else {
            &history[..0]
        };
        if !older_hist.is_empty() && !recent_hist.is_empty() {
            let recent_rate = recent_hist
                .iter()
                .filter(|item| status_of(item) == "OK")
                .count() as f64
                / recent_hist.len() as f64;
            let older_rate = older_hist
                .iter()
                .filter(|item| status_of(item) == "OK")
                .count() as f64
                / older_hist.len() as f64;
            if older_rate > 0.7 && recent_rate < older_rate * 0.5 {
                anomalies.push(json!({
                    "model": mid,
                    "type": "success_drop",
                    "older_rate": round(older_rate, 2),
                    "recent_rate": round(recent_rate, 2),
                }));
            }
        }

        let tail = if history.len() > 5 {
            &history[history.len() - 5..]
        } else {
            &history[..]
        };
        let fp_change = tail.iter().rev().find_map(|item| {
            item.get("fp_changed")
                .filter(|value| value.is_object())
                .cloned()
        });
        if let Some(change) = fp_change {
            let from = change
                .get("from")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let to = change
                .get("to")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            anomalies.push(json!({
                "model": mid,
                "type": "fingerprint_change",
                "from": from,
                "to": to,
            }));
        } else {
            let mut distinct: Vec<String> = Vec::new();
            for fp in history
                .iter()
                .filter_map(|item| item.get("fp").and_then(Value::as_str))
                .filter(|value| !value.is_empty())
            {
                if !distinct.iter().any(|known| known == fp) {
                    distinct.push(fp.to_string());
                }
            }
            if distinct.len() >= 2 {
                anomalies.push(json!({
                    "model": mid,
                    "type": "fingerprint_change",
                    "from": distinct[0],
                    "to": distinct[distinct.len() - 1],
                }));
            }
        }
    }
    anomalies
}

fn model_health(metrics: &Metrics, model_id: &str) -> f64 {
    let mut score = 0.0;
    let status = model_status(metrics, model_id);
    if status == "stable" {
        score += 40.0;
    } else if status == "unstable" {
        score += 15.0;
    }
    score += success_rate(metrics, model_id).unwrap_or(0) as f64 * 0.3;
    if let Some(avg_t) = avg_ttft(metrics, model_id) {
        if avg_t < 1.0 {
            score += 20.0;
        } else if avg_t < 3.0 {
            score += 15.0;
        } else if avg_t < 5.0 {
            score += 8.0;
        }
    }
    if let Some(avg_p) = avg_tps(metrics, model_id) {
        if avg_p >= 20.0 {
            score += 10.0;
        } else if avg_p >= 10.0 {
            score += 5.0;
        }
    }
    score.min(100.0)
}

/// Общий health score провайдера: 0-100 (50 без данных).
pub fn health_score(metrics: &Metrics) -> i64 {
    if metrics.is_empty() {
        return 50;
    }
    let total: f64 = metrics
        .keys()
        .map(|mid| model_health(metrics, mid))
        .sum();
    (total / metrics.len() as f64).round() as i64
}

/// Разложить health score на слагаемые.
pub fn health_breakdown(metrics: &Metrics) -> Value {
    if metrics.is_empty() {
        return json!({
            "score": 50, "models": 0, "stable": 0, "unstable": 0,
            "dead": 0, "unknown": 0, "status": 0.0, "success": 0.0,
            "ttft": 0.0, "tps": 0.0, "worst": Value::Null, "best": Value::Null,
        });
    }
    let mut counts = [0usize; 4]; // stable, unstable, dead, unknown
    let mut sum_status = 0.0;
    let mut sum_success = 0.0;
    let mut sum_ttft = 0.0;
    let mut sum_tps = 0.0;
    let mut worst: Option<(String, f64)> = None;
    let mut best: Option<(String, f64)> = None;

    for mid in metrics.keys() {
        let status = model_status(metrics, mid);
        match status {
            "stable" => counts[0] += 1,
            "unstable" => counts[1] += 1,
            "dead" => counts[2] += 1,
            _ => counts[3] += 1,
        }
        let s_status = match status {
            "stable" => 40.0,
            "unstable" => 15.0,
            _ => 0.0,
        };
        let s_success = success_rate(metrics, mid).unwrap_or(0) as f64 * 0.3;
        let s_ttft = match avg_ttft(metrics, mid) {
            Some(avg) if avg < 1.0 => 20.0,
            Some(avg) if avg < 3.0 => 15.0,
            Some(avg) if avg < 5.0 => 8.0,
            _ => 0.0,
        };
        let s_tps = match avg_tps(metrics, mid) {
            Some(avg) if avg >= 20.0 => 10.0,
            Some(avg) if avg >= 10.0 => 5.0,
            _ => 0.0,
        };
        sum_status += s_status;
        sum_success += s_success;
        sum_ttft += s_ttft;
        sum_tps += s_tps;

        let total = round(s_status + s_success + s_ttft + s_tps, 1);
        if worst
            .as_ref()
            .map(|(_, value)| total < *value)
            .unwrap_or(true)
        {
            worst = Some((mid.clone(), total));
        }
        if best
            .as_ref()
            .map(|(_, value)| total > *value)
            .unwrap_or(true)
        {
            best = Some((mid.clone(), total));
        }
    }

    let n = metrics.len() as f64;
    let score = ((sum_status + sum_success + sum_ttft + sum_tps) / n).round() as i64;
    let worst = worst.map(|(mid, value)| json!([mid, value]));
    let best = best.map(|(mid, value)| json!([mid, value]));
    json!({
        "score": score,
        "models": metrics.len(),
        "stable": counts[0],
        "unstable": counts[1],
        "dead": counts[2],
        "unknown": counts[3],
        "status": round(sum_status / n, 1),
        "success": round(sum_success / n, 1),
        "ttft": round(sum_ttft / n, 1),
        "tps": round(sum_tps / n, 1),
        "worst": worst.unwrap_or(Value::Null),
        "best": best.unwrap_or(Value::Null),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok_entry() -> Value {
        json!({
            "ts": "2026-01-01 00:00",
            "status": "OK",
            "ttft": 1.0,
            "total_time": 1.0,
            "tokens": 3,
        })
    }

    fn entry_with(pairs: &[(&str, Value)]) -> Value {
        let mut object = ok_entry().as_object().cloned().unwrap_or_default();
        for (key, value) in pairs {
            object.insert((*key).to_string(), value.clone());
        }
        Value::Object(object)
    }

    fn add(
        data: &mut Metrics,
        mid: &str,
        status: &str,
        ttft: Option<f64>,
        total: Option<f64>,
        tokens: u64,
    ) {
        add_metric(data, mid, status, ttft, total, tokens, "", "", None);
    }

    #[test]
    fn stores_error_message_and_skips_empty() {
        let mut data = Metrics::new();
        add_metric(
            &mut data,
            "m",
            "ERR",
            None,
            Some(0.2),
            0,
            "",
            "no_channel_for_model",
            None,
        );
        assert_eq!(data["m"][0]["status"], "ERR");
        assert_eq!(data["m"][0]["msg"], "no_channel_for_model");
        let mut data = Metrics::new();
        add(&mut data, "m", "OK", Some(1.0), Some(1.0), 3);
        assert!(data["m"][0].get("msg").is_none());
    }

    #[test]
    fn stores_tts_and_computes_tps() {
        let mut data = Metrics::new();
        add_metric(
            &mut data,
            "m",
            "OK",
            Some(1.0),
            Some(2.0),
            11,
            "",
            "",
            Some(1.5),
        );
        assert_eq!(data["m"][0]["tts"], 1.5);
        assert_eq!(data["m"][0]["tps"], 11.0);
        let mut data = Metrics::new();
        add(&mut data, "m", "OK", Some(1.0), Some(2.0), 11);
        assert!(data["m"][0].get("tts").is_none());
        assert_eq!(data["m"][0]["tps"], 11.0);
    }

    #[test]
    fn trims_history_to_latest() {
        let mut data = Metrics::new();
        for index in 0..(MAX_HISTORY + 5) {
            add(
                &mut data,
                "m",
                "OK",
                Some(index as f64),
                Some(1.0),
                3,
            );
        }
        assert_eq!(data["m"].len(), MAX_HISTORY);
        assert_eq!(data["m"][0]["ttft"], 5.0);
    }

    #[test]
    fn timestamp_has_offset() {
        let mut data = Metrics::new();
        add(&mut data, "m", "OK", Some(1.0), Some(1.0), 1);
        let stamp = data["m"][0]["ts"].as_str().unwrap();
        assert!(parse_ts(&json!(stamp)).is_some());
        assert!(stamp.contains('+') || stamp.contains('Z') || stamp.contains("-0"));
    }

    #[test]
    fn status_classifies_history() {
        assert_eq!(model_status(&Metrics::new(), "m"), "unknown");
        let mut data = Metrics::new();
        for _ in 0..3 {
            add(&mut data, "m", "OK", Some(1.0), Some(1.0), 3);
        }
        assert_eq!(model_status(&data, "m"), "stable");
        let dead = [
            ("m".to_string(), vec![entry_with(&[("status", json!("ERR"))]); 3]),
        ]
        .into_iter()
        .collect();
        assert_eq!(model_status(&dead, "m"), "dead");
        let mut mixed = Metrics::new();
        mixed.insert("m".to_string(), vec![ok_entry(), entry_with(&[("status", json!("ERR"))])]);
        assert_eq!(model_status(&mixed, "m"), "unstable");
    }

    #[test]
    fn aggregates_match_python() {
        let mut mixed = Metrics::new();
        mixed.insert(
            "m".to_string(),
            vec![
                entry_with(&[("ttft", json!(1.0))]),
                entry_with(&[("ttft", Value::Null), ("status", json!("ERR"))]),
                entry_with(&[("ttft", json!(3.0))]),
            ],
        );
        assert_eq!(success_rate(&mixed, "m"), Some(67));
        assert_eq!(avg_ttft(&mixed, "m"), Some(2.0));
        let empty = Metrics::new();
        assert_eq!(avg_ttft(&empty, "m"), None);
        assert_eq!(avg_tts(&empty, "m"), None);
        assert_eq!(avg_tps(&empty, "m"), None);
        assert_eq!(success_rate(&empty, "m"), None);
        assert!(full_stats(&empty, "m").is_none());

        let mut data = Metrics::new();
        data.insert(
            "m".to_string(),
            vec![
                entry_with(&[("tts", json!(1.2)), ("tps", json!(12.0))]),
                entry_with(&[("tts", json!(1.6)), ("tps", json!(8.0))]),
                entry_with(&[("tts", Value::Null)]),
            ],
        );
        assert_eq!(avg_tts(&data, "m"), Some(1.4));
        assert_eq!(avg_tps(&data, "m"), Some(10.0));
        let stats = full_stats(&data, "m").unwrap();
        assert_eq!(stats["avg_tts"], 1.4);
        assert_eq!(stats["min_tts"], 1.2);
        assert_eq!(stats["max_tts"], 1.6);
        assert_eq!(health_score(&Metrics::new()), 50);
    }

    #[test]
    fn full_stats_counts_and_last_error() {
        let mut data = Metrics::new();
        add(&mut data, "m", "OK", Some(1.0), Some(1.0), 3);
        add_metric(
            &mut data,
            "m",
            "ERR",
            None,
            Some(0.5),
            0,
            "",
            "no_channel_for_model",
            None,
        );
        let stats = full_stats(&data, "m").unwrap();
        assert_eq!(stats["total"], 2);
        assert_eq!(stats["ok"], 1);
        assert_eq!(stats["err"], 1);
        assert_eq!(stats["success_rate"], 50);
        assert_eq!(stats["last_error"], "no_channel_for_model");
    }

    #[test]
    fn fingerprint_change_is_marked() {
        let mut data = Metrics::new();
        add_metric(
            &mut data,
            "m",
            "OK",
            Some(1.0),
            Some(1.0),
            3,
            "a",
            "",
            None,
        );
        add_metric(
            &mut data,
            "m",
            "OK",
            Some(1.0),
            Some(1.0),
            3,
            "b",
            "",
            None,
        );
        assert_eq!(data["m"][1]["fp_changed"]["from"], "a");
        assert_eq!(data["m"][1]["fp_changed"]["to"], "b");
    }

    #[test]
    fn record_and_history_work_together() {
        let tmp = tempfile::tempdir().unwrap();
        let hot = tmp.path().join("metrics-history.json");
        let log = tmp.path().join("metrics-history.jsonl");
        let mut data = Metrics::new();
        record_metric(
            &hot,
            &log,
            &mut data,
            "m",
            "OK",
            Some(1.0),
            Some(2.0),
            10,
            "fp1",
            "",
            Some(1.2),
        );
        record_metric(
            &hot,
            &log,
            &mut data,
            "m",
            "OK",
            Some(1.0),
            Some(2.0),
            10,
            "fp2",
            "",
            Some(1.2),
        );
        let history = load_history(&hot, &log, Some("m"), None);
        assert_eq!(history.len(), 2);
        assert_eq!(history[0]["model"], "m");
        assert_eq!(history[1]["fp"], "fp2");
    }

    #[test]
    fn corrupt_metrics_file_is_quarantined() {
        let tmp = tempfile::tempdir().unwrap();
        let hot = tmp.path().join("metrics-history.json");
        fs::write(&hot, "{broken").unwrap();
        let data = load_metrics(&hot);
        assert!(data.is_empty());
        assert!(!hot.exists());
        let names: Vec<String> = fs::read_dir(tmp.path())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .collect();
        assert!(names.iter().any(|name| name.contains(".corrupt-")));
    }

    #[test]
    fn prune_history_removes_old_and_null_timestamps() {
        let tmp = tempfile::tempdir().unwrap();
        let hot = tmp.path().join("metrics-history.json");
        let log = tmp.path().join("metrics-history.jsonl");
        let lines = [
            json!({"ts": "2000-01-01T00:00:00+00:00", "model": "m", "status": "OK"}),
            json!({"ts": null, "model": "m", "status": "OK"}),
            json!({"ts": "2999-01-01 00:00", "model": "m", "status": "OK"}),
        ];
        let text = lines
            .iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(&log, text + "\n").unwrap();
        let data: Metrics = [(
            "m".to_string(),
            vec![lines[0].clone(), lines[2].clone()],
        )]
        .into_iter()
        .collect();
        save_metrics(&hot, &data).unwrap();
        let (kept, removed) = prune_history(&hot, &log, 1);
        assert_eq!((kept, removed), (1, 2));
        assert_eq!(load_history(&hot, &log, None, None).len(), 1);
        assert_eq!(load_metrics(&hot)["m"].len(), 1);
    }

    #[test]
    fn anomalies_detect_spikes_and_fp_change() {
        let mut data = Metrics::new();
        data.insert(
            "m".to_string(),
            vec![
                entry_with(&[("ttft", json!(0.1))]),
                entry_with(&[("ttft", json!(0.1))]),
                entry_with(&[("ttft", json!(0.2))]),
                entry_with(&[("ttft", json!(0.2))]),
            ],
        );
        let types: Vec<String> = find_anomalies(&data)
            .iter()
            .filter_map(|item| item["type"].as_str().map(str::to_string))
            .collect();
        assert!(!types.contains(&"ttft_spike".to_string()));

        let mut data = Metrics::new();
        data.insert(
            "m".to_string(),
            vec![
                entry_with(&[("tts", json!(1.0))]),
                entry_with(&[("tts", json!(1.0))]),
                entry_with(&[("tts", json!(1.0))]),
                entry_with(&[("tts", json!(3.0))]),
            ],
        );
        let types: Vec<String> = find_anomalies(&data)
            .iter()
            .filter_map(|item| item["type"].as_str().map(str::to_string))
            .collect();
        assert!(types.contains(&"tts_spike".to_string()));

        let mut data = Metrics::new();
        data.insert(
            "m".to_string(),
            vec![
                entry_with(&[("tps", json!(20.0))]),
                entry_with(&[("tps", json!(20.0))]),
                entry_with(&[("tps", json!(20.0))]),
                entry_with(&[("tps", json!(2.0))]),
            ],
        );
        let types: Vec<String> = find_anomalies(&data)
            .iter()
            .filter_map(|item| item["type"].as_str().map(str::to_string))
            .collect();
        assert!(types.contains(&"tps_drop".to_string()));

        let mut data = Metrics::new();
        data.insert(
            "m".to_string(),
            vec![
                entry_with(&[("fp", json!("a"))]),
                entry_with(&[("fp", json!("a"))]),
                entry_with(&[
                    ("fp", json!("b")),
                    ("fp_changed", json!({"from": "a", "to": "b"})),
                ]),
                entry_with(&[("fp", json!("b"))]),
            ],
        );
        let found: Vec<Value> = find_anomalies(&data)
            .into_iter()
            .filter(|item| item["type"] == "fingerprint_change")
            .collect();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0]["from"], "a");
        assert_eq!(found[0]["to"], "b");
    }

    #[test]
    fn weak_models_and_recently_dead() {
        let now = Local::now().to_rfc3339();
        let mut data = Metrics::new();
        data.insert(
            "b-dead".to_string(),
            vec![
                entry_with(&[("status", json!("ERR")), ("ts", json!(now))]);
                3
            ],
        );
        data.insert(
            "a-unstable".to_string(),
            vec![ok_entry(), entry_with(&[("status", json!("ERR"))])],
        );
        data.insert("c-stable".to_string(), vec![ok_entry(); 3]);
        let dead = weak_models(&data, None, false);
        assert_eq!(dead, vec![("b-dead".to_string(), "dead".to_string())]);
        let both = weak_models(&data, None, true);
        assert_eq!(both[0].0, "b-dead");
        assert_eq!(both[1].0, "a-unstable");
        assert!(recently_dead(&data, "b-dead", 7));
        assert!(!recently_dead(&data, "c-stable", 7));
        assert!(health_breakdown(&data)["score"].is_i64());
    }
}
