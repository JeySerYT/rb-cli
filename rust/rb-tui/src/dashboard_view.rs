//! Представление метрик для HTTP API дашборда и детальная карточка модели.
//!
//! Порт `rb_tui/dashboard_view.py`. Формат JSON повторяет Python-версию,
//! чтобы `/api/view` и `/api/model/<id>` отдавали одинаковые поля.

use std::collections::BTreeMap;

use chrono::Local;
use serde_json::{json, Map, Value};

use crate::metrics::{full_stats, health_score, Metrics};

pub const DEFAULT_HISTORY_LIMIT: usize = 40;

/// Порядок статусов в списке: стабильные выше нестабильных и мёртвых.
pub fn status_order(status: &str) -> usize {
    match status {
        "stable" => 0,
        "unstable" => 1,
        "dead" => 2,
        "unknown" => 3,
        _ => 9,
    }
}

/// Среднее по присутствующим значениям с округлением до трёх знаков.
pub fn average(values: &[Option<f64>]) -> Option<f64> {
    let present: Vec<f64> = values.iter().filter_map(|value| *value).collect();
    if present.is_empty() {
        return None;
    }
    let mean = present.iter().sum::<f64>() / present.len() as f64;
    Some((mean * 1000.0).round() / 1000.0)
}

fn value_f64(value: Option<&Value>) -> Option<f64> {
    match value {
        Some(Value::Number(number)) => number.as_f64(),
        _ => None,
    }
}

fn value_string(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().map(|item| item != 0.0).unwrap_or(true),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(items)) => !items.is_empty(),
    }
}

fn model_entry(
    mid: &str,
    stats: &Value,
    owned: &BTreeMap<String, String>,
    tags: &BTreeMap<String, String>,
) -> Value {
    let owner = owned.get(mid).cloned().unwrap_or_default();
    let tag = tags.get(mid).cloned().unwrap_or_default();
    json!({
        "id": mid,
        "status": stats["status"],
        "success_rate": stats["success_rate"],
        "avg_ttft": stats["avg_ttft"],
        "min_ttft": stats["min_ttft"],
        "max_ttft": stats["max_ttft"],
        "avg_tts": stats.get("avg_tts").cloned().unwrap_or(Value::Null),
        "avg_tps": stats.get("avg_tps").cloned().unwrap_or(Value::Null),
        "min_tps": stats.get("min_tps").cloned().unwrap_or(Value::Null),
        "max_tps": stats.get("max_tps").cloned().unwrap_or(Value::Null),
        "total": stats["total"],
        "ok": stats["ok"],
        "err": stats["err"],
        "no": stats["no"],
        "owner": owner,
        "tag": tag,
        "last_status": value_string(stats.get("last_status")),
        "last_error": value_string(stats.get("last_error")),
        "fp_changed": truthy(stats.get("fp_changed")),
        "first_seen": stats["first_seen"],
        "last_seen": stats["last_seen"],
    })
}

/// Представление метрик для `/api/view` и стартовой страницы.
pub fn build_view(
    metrics: &Metrics,
    owned: Option<&BTreeMap<String, String>>,
    tags: Option<&BTreeMap<String, String>>,
) -> Value {
    let empty = BTreeMap::new();
    let owned = owned.unwrap_or(&empty);
    let tags = tags.unwrap_or(&empty);
    let mut models: Vec<Value> = Vec::new();
    let mut counts: Map<String, Value> = Map::new();
    for status in ["stable", "unstable", "dead", "unknown"] {
        counts.insert(status.to_string(), Value::from(0u64));
    }
    let mut checks: u64 = 0;

    for mid in metrics.keys() {
        let Some(stats) = full_stats(metrics, mid) else {
            continue;
        };
        let status = stats["status"].as_str().unwrap_or("unknown");
        let current = counts
            .get(status)
            .and_then(Value::as_u64)
            .unwrap_or(0);
        counts.insert(status.to_string(), Value::from(current + 1));
        checks += stats["total"].as_u64().unwrap_or(0);
        models.push(model_entry(mid, &stats, owned, tags));
    }

    models.sort_by(|left, right| {
        let left_order = status_order(left["status"].as_str().unwrap_or("unknown"));
        let right_order = status_order(right["status"].as_str().unwrap_or("unknown"));
        let left_avg = value_f64(left.get("avg_ttft"));
        let right_avg = value_f64(right.get("avg_ttft"));
        left_order
            .cmp(&right_order)
            .then_with(|| left_avg.is_none().cmp(&right_avg.is_none()))
            .then_with(|| {
                left_avg
                    .unwrap_or(0.0)
                    .partial_cmp(&right_avg.unwrap_or(0.0))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| {
                left["id"]
                    .as_str()
                    .unwrap_or("")
                    .cmp(right["id"].as_str().unwrap_or(""))
            })
    });

    let avg_ttft = models
        .iter()
        .map(|model| value_f64(model.get("avg_ttft")))
        .collect::<Vec<_>>();
    let avg_tts = models
        .iter()
        .map(|model| value_f64(model.get("avg_tts")))
        .collect::<Vec<_>>();
    let avg_tps = models
        .iter()
        .map(|model| value_f64(model.get("avg_tps")))
        .collect::<Vec<_>>();
    let avg_success = models
        .iter()
        .map(|model| value_f64(model.get("success_rate")))
        .collect::<Vec<_>>();
    let changed = models
        .iter()
        .filter(|model| model["fp_changed"].as_bool().unwrap_or(false))
        .count();

    json!({
        "generated_at": Local::now().format("%d.%m.%Y %H:%M:%S").to_string(),
        "health": health_score(metrics),
        "counts": Value::Object(counts),
        "checks": checks,
        "averages": {
            "ttft": average(&avg_ttft),
            "tts": average(&avg_tts),
            "tps": average(&avg_tps),
            "success": average(&avg_success),
        },
        "fp_changed": changed,
        "models": models,
    })
}

/// Карточка модели для `/api/model/<id>`: статистика и последние пробы.
pub fn build_model_detail(
    metrics: &Metrics,
    model_id: &str,
    history: Option<&[Value]>,
    limit: usize,
) -> Option<Value> {
    let stats = full_stats(metrics, model_id)?;
    let limit = if limit == 0 {
        DEFAULT_HISTORY_LIMIT
    } else {
        limit
    };
    let mut entries: Vec<Value> = history
        .unwrap_or(&[])
        .iter()
        .filter(|entry| entry.get("model").and_then(Value::as_str) == Some(model_id))
        .cloned()
        .collect();
    if entries.is_empty() {
        if let Some(items) = metrics.get(model_id) {
            for item in items {
                let mut object = item.as_object().cloned().unwrap_or_default();
                object.insert("model".to_string(), Value::String(model_id.to_string()));
                entries.push(Value::Object(object));
            }
        }
    }
    if entries.len() > limit {
        entries = entries.split_off(entries.len() - limit);
    }
    Some(json!({
        "model": model_id,
        "stats": stats,
        "history": entries,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::add_metric;

    fn sample_metrics() -> Metrics {
        let mut data = Metrics::new();
        for _ in 0..3 {
            add_metric(
                &mut data,
                "alpha/model",
                "OK",
                Some(1.0),
                Some(2.0),
                11,
                "",
                "",
                Some(1.5),
            );
        }
        for _ in 0..3 {
            add_metric(
                &mut data,
                "beta/model",
                "ERR",
                None,
                Some(0.2),
                0,
                "",
                "no_channel_for_model",
                None,
            );
        }
        data
    }

    #[test]
    fn counts_and_averages() {
        let view = build_view(&sample_metrics(), None, None);
        assert_eq!(view["counts"]["stable"], 1);
        assert_eq!(view["counts"]["dead"], 1);
        assert_eq!(view["checks"], 6);
        assert_eq!(view["averages"]["ttft"], 1.0);
        assert_eq!(view["averages"]["tts"], 1.5);
        assert_eq!(view["averages"]["tps"], 11.0);
        assert_eq!(view["averages"]["success"], 50.0);
        assert!(view["health"].is_i64());
        assert_eq!(view["fp_changed"], 0);
        assert!(view["generated_at"].as_str().unwrap().len() >= 19);
    }

    #[test]
    fn stable_models_come_first() {
        let view = build_view(&sample_metrics(), None, None);
        assert_eq!(view["models"][0]["id"], "alpha/model");
        assert_eq!(view["models"][0]["status"], "stable");
        assert_eq!(view["models"][1]["id"], "beta/model");
    }

    #[test]
    fn empty_metrics() {
        let view = build_view(&Metrics::new(), None, None);
        assert_eq!(view["models"].as_array().unwrap().len(), 0);
        assert_eq!(view["checks"], 0);
        assert_eq!(view["counts"]["stable"], 0);
        assert_eq!(view["counts"]["unstable"], 0);
        assert_eq!(view["counts"]["dead"], 0);
        assert_eq!(view["counts"]["unknown"], 0);
        assert!(view["averages"]["tts"].is_null());
        assert_eq!(view["health"], 50);
    }

    #[test]
    fn owner_tag_and_last_error() {
        let data = sample_metrics();
        let mut owned = BTreeMap::new();
        owned.insert("alpha/model".to_string(), "deepseek".to_string());
        let mut tags = BTreeMap::new();
        tags.insert("beta/model".to_string(), "coding".to_string());
        let view = build_view(&data, Some(&owned), Some(&tags));
        let models = view["models"].as_array().unwrap();
        let alpha = models
            .iter()
            .find(|item| item["id"] == "alpha/model")
            .unwrap();
        let beta = models
            .iter()
            .find(|item| item["id"] == "beta/model")
            .unwrap();
        assert_eq!(alpha["owner"], "deepseek");
        assert_eq!(alpha["tag"], "");
        assert_eq!(beta["tag"], "coding");
        assert_eq!(beta["last_error"], "no_channel_for_model");
        assert_eq!(beta["last_status"], "ERR");
    }

    #[test]
    fn average_ignores_missing_and_rounds() {
        assert_eq!(average(&[None, None]), None);
        assert_eq!(average(&[Some(1.0), None, Some(2.0)]), Some(1.5));
        assert_eq!(average(&[Some(1.0), Some(2.0), Some(2.0)]), Some(1.667));
    }

    #[test]
    fn model_detail_uses_history() {
        let data = sample_metrics();
        let detail =
            build_model_detail(&data, "alpha/model", None, DEFAULT_HISTORY_LIMIT).unwrap();
        assert_eq!(detail["model"], "alpha/model");
        assert_eq!(detail["history"].as_array().unwrap().len(), 3);
        assert_eq!(detail["history"][0]["model"], "alpha/model");
        assert_eq!(detail["stats"]["status"], "stable");
        assert!(build_model_detail(&data, "missing", None, DEFAULT_HISTORY_LIMIT).is_none());
    }

    #[test]
    fn model_detail_filters_and_limits_history() {
        let data = sample_metrics();
        let history = vec![
            json!({"model": "alpha/model", "ts": "a", "status": "OK"}),
            json!({"model": "other", "ts": "b", "status": "OK"}),
            json!({"model": "alpha/model", "ts": "c", "status": "OK"}),
            json!({"model": "alpha/model", "ts": "d", "status": "OK"}),
        ];
        let detail = build_model_detail(&data, "alpha/model", Some(&history), 2).unwrap();
        let items = detail["history"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["ts"], "c");
        assert_eq!(items[1]["ts"], "d");
    }
}
