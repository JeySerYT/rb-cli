//! Статус шлюза ReformBoss: uptime и состояние моделей.
//!
//! Порт `rb_tui/status_page.py`. Страница `https://reformboss.com/status`
//! может отдавать JSON, HTML или JSON внутри `<script>`, поэтому разбор
//! терпимый: сначала пробуем JSON целиком, затем встроенный JSON, затем
//! видимый текст с процентами рядом с известными моделями.
//!
//! Данные кешируются в `status.json` и обновляются не чаще раза в 10 минут.
//! Сеть недоступна - остаётся последний удачный снимок; `ok=false` означает
//! «статуса нет, работаем как раньше», а не приговор моделям.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, Local, TimeZone, Timelike};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::app::AppPaths;
use crate::debug;
use crate::http;
use crate::refs;
use crate::utils;

pub const STATUS_URL: &str = "https://reformboss.com/status";
pub const STATUS_JSON_PATH: &str = "/api/status.json";
pub const USAGE_JSON_PATH: &str = "/api/usage.json";
pub const ENV_URL: &str = "RB_TUI_STATUS_URL";
pub const ENV_FLAG: &str = "RB_TUI_STATUS";
pub const INTERVAL: u64 = 600;
pub const TIMEOUT_SECONDS: u64 = 10;
pub const MAX_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_EXCERPT: usize = 1200;
pub const HIDE_AFTER_HOURS: f64 = 6.0;

const OFF_WORDS: [&str; 6] = ["0", "false", "off", "no", "нет", "выкл"];
const UP_WORDS: [&str; 13] = [
    "operational", "up", "ok", "online", "working", "healthy", "available", "none", "normal",
    "работает", "доступна", "доступен", "штатно",
];
const DEGRADED_WORDS: [&str; 13] = [
    "degraded",
    "degraded_performance",
    "partial",
    "partial_outage",
    "slow",
    "warning",
    "unstable",
    "maintenance",
    "minor",
    "деградация",
    "сбои",
    "нестабильно",
    "обслуживание",
];
const DOWN_WORDS: [&str; 14] = [
    "down",
    "outage",
    "major",
    "major_outage",
    "critical",
    "offline",
    "unavailable",
    "error",
    "failed",
    "недоступен",
    "недоступна",
    "не работает",
    "нет связи",
    "сбой",
];
const UP_PHRASES: [&str; 5] = [
    "all systems operational",
    "all systems are operational",
    "все системы работают",
    "все сервисы работают",
    "всё работает",
];
const DOWN_PHRASES: [&str; 5] = [
    "major outage",
    "service outage",
    "система недоступна",
    "сервис недоступен",
    "нет связи",
];
const DEGRADED_PHRASES: [&str; 4] = [
    "partial outage",
    "degraded performance",
    "частичный сбой",
    "деградация",
];
const MODEL_KEYS: [&str; 7] = ["model", "model_id", "modelId", "id", "slug", "name", "title"];
const UPTIME_KEYS: [&str; 9] = [
    "uptime",
    "uptime_percent",
    "uptime_percentage",
    "uptimePercentage",
    "uptime_pct",
    "availability",
    "availability_percent",
    "availabilityPercentage",
    "sla",
];
const STATE_KEYS: [&str; 4] = ["status", "state", "health", "condition"];
const MODEL_CONTAINERS: [&str; 8] = [
    "models",
    "model_status",
    "modelStatus",
    "items",
    "data",
    "results",
    "checks",
    "monitors",
];
const BLOCKLIST: [&str; 26] = [
    "status",
    "uptime",
    "api",
    "gateway",
    "model",
    "models",
    "service",
    "services",
    "component",
    "components",
    "overall",
    "summary",
    "page",
    "data",
    "attributes",
    "checks",
    "monitors",
    "incidents",
    "operational",
    "degraded",
    "outage",
    "down",
    "up",
    "ok",
    "health",
    "availability",
];

fn is_false(value: &bool) -> bool {
    !*value
}

/// Состояние одной модели. Строкой, как в Python-версии: неизвестные
/// состояния со страницы не должны ломать десериализацию кеша.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ModelStatus {
    #[serde(default, skip_serializing)]
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uptime: Option<f64>,
    #[serde(default = "unknown_state")]
    pub state: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub raw: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uptime_1h: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uptime_24h: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tps: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requests_7d: Option<i64>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub probe_forbidden: bool,
}

fn unknown_state() -> String {
    "unknown".to_string()
}

impl Default for ModelStatus {
    fn default() -> Self {
        Self {
            model: String::new(),
            uptime: None,
            state: unknown_state(),
            raw: String::new(),
            uptime_1h: None,
            uptime_24h: None,
            latency_ms: None,
            tps: None,
            requests_7d: None,
            probe_forbidden: false,
        }
    }
}

impl ModelStatus {
    fn new(model: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            ..Self::default()
        }
    }

    pub fn to_value(&self) -> Value {
        let mut data = Map::new();
        let state = if self.state.is_empty() {
            unknown_state()
        } else {
            self.state.clone()
        };
        data.insert("state".to_string(), Value::String(state));
        for (key, value) in [
            ("uptime", self.uptime),
            ("uptime_1h", self.uptime_1h),
            ("uptime_24h", self.uptime_24h),
        ] {
            if let Some(value) = value.filter(|value| value.is_finite()) {
                data.insert(key.to_string(), Value::from(value));
            }
        }
        if let Some(value) = self.latency_ms {
            data.insert("latency_ms".to_string(), Value::from(value));
        }
        if let Some(value) = self.tps.filter(|value| value.is_finite()) {
            data.insert("tps".to_string(), Value::from(value));
        }
        if let Some(value) = self.requests_7d {
            data.insert("requests_7d".to_string(), Value::from(value));
        }
        if !self.raw.is_empty() {
            data.insert("raw".to_string(), Value::String(self.raw.clone()));
        }
        if self.probe_forbidden {
            data.insert("probe_forbidden".to_string(), Value::Bool(true));
        }
        Value::Object(data)
    }

    pub fn from_value(model: &str, value: &Value) -> Self {
        let empty = Map::new();
        let data = value.as_object().unwrap_or(&empty);
        let raw = value_text_or_empty(data.get("raw"));
        Self {
            model: model.to_string(),
            uptime: parse_uptime_percent(data.get("uptime"), true),
            state: parse_state(data.get("state")).unwrap_or_else(unknown_state),
            raw: raw.chars().take(300).collect(),
            uptime_1h: parse_uptime_percent(data.get("uptime_1h"), true),
            uptime_24h: parse_uptime_percent(data.get("uptime_24h"), true),
            latency_ms: parse_int(data.get("latency_ms")),
            tps: parse_float(data.get("tps")),
            requests_7d: parse_int(data.get("requests_7d")),
            probe_forbidden: data
                .get("probe_forbidden")
                .map(value_truthy)
                .unwrap_or(false),
        }
    }

    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(&self.to_value())
    }

    pub fn from_json(model: &str, text: &str) -> Result<Self, serde_json::Error> {
        let value: Value = serde_json::from_str(text)?;
        Ok(Self::from_value(model, &value))
    }
}

/// Отчёт по странице статуса.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StatusReport {
    #[serde(default)]
    pub fetched_at: String,
    #[serde(default)]
    pub ok: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
    #[serde(default = "unknown_state")]
    pub gateway: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uptime: Option<f64>,
    #[serde(default)]
    pub models: BTreeMap<String, ModelStatus>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub raw_excerpt: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tps: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub success_1h: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated: Option<i64>,
}

impl Default for StatusReport {
    fn default() -> Self {
        Self {
            fetched_at: String::new(),
            ok: false,
            error: String::new(),
            gateway: unknown_state(),
            uptime: None,
            models: BTreeMap::new(),
            raw_excerpt: String::new(),
            source: String::new(),
            tps: None,
            success_1h: None,
            updated: None,
        }
    }
}

impl StatusReport {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn to_value(&self) -> Value {
        let mut data = Map::new();
        data.insert(
            "fetched_at".to_string(),
            Value::String(self.fetched_at.clone()),
        );
        data.insert("ok".to_string(), Value::Bool(self.ok));
        let gateway = if self.gateway.is_empty() {
            unknown_state()
        } else {
            self.gateway.clone()
        };
        data.insert("gateway".to_string(), Value::String(gateway));
        let mut models = Map::new();
        for (mid, item) in &self.models {
            models.insert(mid.clone(), item.to_value());
        }
        data.insert("models".to_string(), Value::Object(models));
        if !self.error.is_empty() {
            data.insert("error".to_string(), Value::String(self.error.clone()));
        }
        if let Some(uptime) = self.uptime.filter(|value| value.is_finite()) {
            data.insert("uptime".to_string(), Value::from(uptime));
        }
        if !self.raw_excerpt.is_empty() {
            data.insert(
                "raw_excerpt".to_string(),
                Value::String(self.raw_excerpt.clone()),
            );
        }
        if !self.source.is_empty() {
            data.insert("source".to_string(), Value::String(self.source.clone()));
        }
        if let Some(tps) = self.tps.filter(|value| value.is_finite()) {
            data.insert("tps".to_string(), Value::from(tps));
        }
        if let Some(success) = self.success_1h.filter(|value| value.is_finite()) {
            data.insert("success_1h".to_string(), Value::from(success));
        }
        if let Some(updated) = self.updated {
            data.insert("updated".to_string(), Value::from(updated));
        }
        Value::Object(data)
    }

    pub fn from_value(value: &Value) -> Self {
        let Some(data) = value.as_object() else {
            return Self::default();
        };
        let mut models = BTreeMap::new();
        if let Some(Value::Object(raw_models)) = data.get("models") {
            for (mid, item) in raw_models {
                if !mid.is_empty() {
                    models.insert(mid.clone(), ModelStatus::from_value(mid, item));
                }
            }
        }
        let raw_excerpt = value_text_or_empty(data.get("raw_excerpt"));
        Self {
            fetched_at: value_text_or_empty(data.get("fetched_at")),
            ok: data.get("ok").map(value_truthy).unwrap_or(false),
            error: value_text_or_empty(data.get("error")),
            gateway: parse_state(data.get("gateway")).unwrap_or_else(unknown_state),
            uptime: parse_uptime_percent(data.get("uptime"), true),
            models,
            raw_excerpt: raw_excerpt.chars().take(MAX_EXCERPT).collect(),
            source: value_text_or_empty(data.get("source")),
            tps: parse_float(data.get("tps")),
            success_1h: parse_uptime_percent(data.get("success_1h"), true),
            updated: parse_int(data.get("updated")),
        }
    }

    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(&self.to_value())
    }

    pub fn from_json(text: &str) -> Result<Self, serde_json::Error> {
        let value: Value = serde_json::from_str(text)?;
        Ok(Self::from_value(&value))
    }
}

#[derive(Clone, Debug, Default)]
struct GlobalInfo {
    gateway: Option<String>,
    uptime: Option<f64>,
}

/// Включён ли опрос. `RB_TUI_STATUS=0` выключает, пустой URL тоже.
pub fn enabled() -> bool {
    let flag = std::env::var(ENV_FLAG)
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    if OFF_WORDS.contains(&flag.as_str()) {
        return false;
    }
    !url().is_empty()
}

pub fn url() -> String {
    std::env::var(ENV_URL)
        .unwrap_or_else(|_| STATUS_URL.to_string())
        .trim()
        .to_string()
}

/// Ближайшая граница интервала по местным часам: 19:10, 19:20, ...
pub fn next_tick(now: DateTime<Local>, interval: u64) -> DateTime<Local> {
    let interval = interval.max(1) as i64;
    let seconds = now.hour() as i64 * 3600 + now.minute() as i64 * 60 + now.second() as i64;
    let target = (seconds / interval + 1) * interval;
    let midnight = now
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .and_then(|naive| Local.from_local_datetime(&naive).single())
        .unwrap_or(now);
    midnight + chrono::Duration::seconds(target)
}

fn bucket_start(now: DateTime<Local>, interval: u64) -> DateTime<Local> {
    let interval = interval.max(1) as i64;
    let seconds = now.hour() as i64 * 3600 + now.minute() as i64 * 60 + now.second() as i64;
    let start = (seconds / interval) * interval;
    let midnight = now
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .and_then(|naive| Local.from_local_datetime(&naive).single())
        .unwrap_or(now);
    midnight + chrono::Duration::seconds(start)
}

fn parsed_time(value: &str) -> Option<DateTime<Local>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|moment| moment.with_timezone(&Local))
}

/// Пора ли обновлять кеш. Опрос привязан к границам интервала, а не к
/// возрасту файла: 19:10, 19:20, ... Внутри интервала в сеть не ходим.
pub fn due(report: Option<&StatusReport>, now: DateTime<Local>, interval: u64) -> bool {
    let Some(report) = report else {
        return true;
    };
    let Some(fetched) = parsed_time(&report.fetched_at) else {
        return true;
    };
    let age = now.signed_duration_since(fetched).num_seconds();
    if age < -60 {
        return true;
    }
    bucket_start(now, interval) > fetched
}

fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

fn value_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().map(|value| value != 0.0).unwrap_or(false),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

fn value_text_or_empty(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::Bool(false)) => String::new(),
        Some(Value::Number(number)) if number.as_f64() == Some(0.0) => String::new(),
        Some(Value::Bool(true)) => "true".to_string(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(items)) if items.is_empty() => String::new(),
        Some(Value::Object(map)) if map.is_empty() => String::new(),
        Some(other) => other.to_string(),
    }
}

/// Разобрать число из JSON или строки; `bool`, `NaN` и `inf` не числа.
pub fn parse_float(value: Option<&Value>) -> Option<f64> {
    let value = value?;
    if value.is_null() || value.is_boolean() {
        return None;
    }
    let number = if let Some(number) = value.as_f64() {
        number
    } else {
        let text = value.as_str()?.replace(',', ".");
        text.trim().parse::<f64>().ok()?
    };
    if !number.is_finite() {
        return None;
    }
    Some(number)
}

/// Целое из [`parse_float`]: дробная часть отбрасывается, как в Python.
pub fn parse_int(value: Option<&Value>) -> Option<i64> {
    parse_float(value).map(|number| number.trunc() as i64)
}

/// Разобрать процент: `99.5`, `"99,5%"`, `0.995` (доля от единицы).
pub fn parse_uptime(value: Option<&Value>) -> Option<f64> {
    parse_uptime_percent(value, false)
}

/// То же, но с явным признаком процента: `1` без `%` меньше единицы - доля,
/// ровно `1` и любое значение со знаком `%` уже проценты.
pub fn parse_uptime_percent(value: Option<&Value>, percent: bool) -> Option<f64> {
    let value = value?;
    if value.is_null() || value.is_boolean() {
        return None;
    }
    let mut is_percent = percent;
    let number = if let Some(number) = value.as_f64() {
        number
    } else {
        let text = value.as_str()?.replace(',', ".");
        if text.contains('%') {
            is_percent = true;
        }
        let Ok(re) = Regex::new(r"\d+(?:\.\d+)?") else {
            return None;
        };
        let found = re.find(&text)?;
        found.as_str().parse::<f64>().ok()?
    };
    if !number.is_finite() {
        return None;
    }
    let number = if !is_percent && number > 0.0 && number < 1.0 {
        number * 100.0
    } else {
        number
    };
    if number < 0.0 || number > 100.0 {
        return None;
    }
    Some(round2(number))
}

/// Состояние по слову или фразе: `up`, `degraded`, `down`.
pub fn parse_state(value: Option<&Value>) -> Option<String> {
    let value = value?;
    if let Some(flag) = value.as_bool() {
        return Some(if flag { "up" } else { "down" }.to_string());
    }
    let text = value.as_str()?;
    let text = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    if text.is_empty() {
        return None;
    }
    if DOWN_WORDS.contains(&text.as_str()) {
        return Some("down".to_string());
    }
    if DEGRADED_WORDS.contains(&text.as_str()) {
        return Some("degraded".to_string());
    }
    if UP_WORDS.contains(&text.as_str()) {
        return Some("up".to_string());
    }
    if text == "none" {
        return Some("up".to_string());
    }
    if text == "minor" {
        return Some("degraded".to_string());
    }
    if text == "major" || text == "critical" {
        return Some("down".to_string());
    }
    let down_hints = ["outage", "down", "unavailable", "недоступ"];
    if down_hints.iter().any(|word| text.contains(word)) {
        return Some("down".to_string());
    }
    let degraded_hints = ["degraded", "partial", "slow", "сбой"];
    if degraded_hints.iter().any(|word| text.contains(word)) {
        return Some("degraded".to_string());
    }
    let up_hints = ["operational", "healthy", "available", "работает"];
    if up_hints.iter().any(|word| text.contains(word)) {
        return Some("up".to_string());
    }
    None
}

/// Строка `/api/usage.json` по модели: скорость и объёмы за неделю.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageEntry {
    #[serde(default)]
    pub tps: Option<f64>,
    #[serde(default)]
    pub requests_7d: Option<i64>,
    #[serde(default)]
    pub tokens_7d: Option<i64>,
}

pub type UsageMap = BTreeMap<String, UsageEntry>;

/// Разобрать `/api/status.json` шлюза в [`StatusReport`].
///
/// Формат страницы: `overall`, `uptime: {h1, d24}` и список `models`, где у
/// каждой модели есть `state`, `uptime_1h`, `uptime_24h`, `latency_ms` и
/// `probe_forbidden`. Записи с `probe_forbidden` не считаем мёртвыми: это
/// отказ в пробе, а не сбой модели.
pub fn parse_status_json(payload: &Value, fetched_at: &str, raw_excerpt: &str) -> StatusReport {
    let mut report = StatusReport {
        fetched_at: fetched_at.to_string(),
        source: "api".to_string(),
        ..StatusReport::default()
    };
    let Some(object) = payload.as_object() else {
        report.error = "статус API: не объект".to_string();
        return report;
    };
    let mut overall = parse_state(object.get("overall"));
    if overall.is_none()
        && value_text_or_empty(object.get("overall"))
            .trim()
            .to_lowercase()
            == "busy"
    {
        overall = Some("degraded".to_string());
    }
    report.gateway = overall.unwrap_or_else(unknown_state);
    let uptime = object.get("uptime");
    if let Some(Value::Object(inner)) = uptime {
        report.uptime = parse_uptime_percent(inner.get("d24"), true)
            .or_else(|| parse_uptime_percent(inner.get("h1"), true));
    } else {
        report.uptime = parse_uptime_percent(uptime, true);
    }
    report.updated = parse_int(object.get("updated"));

    if let Some(Value::Array(items)) = object.get("models") {
        for item in items {
            let Some(item) = item.as_object() else {
                continue;
            };
            let mid = value_text_or_empty(item.get("id")).trim().to_string();
            if mid.is_empty() {
                continue;
            }
            let forbidden = item
                .get("probe_forbidden")
                .map(value_truthy)
                .unwrap_or(false);
            let mut state = parse_state(item.get("state")).unwrap_or_else(unknown_state);
            let uptime_1h = parse_uptime_percent(item.get("uptime_1h"), true);
            let uptime_24h = parse_uptime_percent(item.get("uptime_24h"), true);
            let latency = parse_int(item.get("latency_ms"));
            let mut headline = uptime_24h.or(uptime_1h);
            if forbidden {
                state = unknown_state();
                headline = None;
            }
            report.models.insert(
                mid.clone(),
                ModelStatus {
                    model: mid,
                    uptime: headline,
                    state,
                    raw: String::new(),
                    uptime_1h,
                    uptime_24h,
                    latency_ms: latency,
                    tps: None,
                    requests_7d: None,
                    probe_forbidden: forbidden,
                },
            );
        }
    }

    let states: Vec<&str> = report
        .models
        .values()
        .map(|item| item.state.as_str())
        .filter(|state| *state != "unknown")
        .collect();
    if report.gateway == "unknown" && !states.is_empty() {
        if states.iter().all(|state| *state == "down") {
            report.gateway = "down".to_string();
        } else if states
            .iter()
            .any(|state| matches!(*state, "down" | "degraded"))
        {
            report.gateway = "degraded".to_string();
        } else {
            report.gateway = "up".to_string();
        }
    }
    report.ok = true;
    report.raw_excerpt = raw_excerpt.chars().take(MAX_EXCERPT).collect();
    report
}

/// Разобрать `/api/usage.json`: `{models: {mid: {tps_1h, requests_7d, tokens_7d}}}`.
pub fn parse_usage_json(payload: &Value) -> UsageMap {
    let mut out = UsageMap::new();
    let Some(object) = payload.as_object() else {
        return out;
    };
    let Some(Value::Object(models)) = object.get("models") else {
        return out;
    };
    for (mid, item) in models {
        if mid.is_empty() {
            continue;
        }
        let Some(item) = item.as_object() else {
            continue;
        };
        let entry = UsageEntry {
            tps: parse_float(item.get("tps_1h")),
            requests_7d: parse_int(item.get("requests_7d")),
            tokens_7d: parse_int(item.get("tokens_7d")),
        };
        if entry.tps.is_some() || entry.requests_7d.is_some() || entry.tokens_7d.is_some() {
            out.insert(mid.clone(), entry);
        }
    }
    out
}

/// Добавить скорость и объёмы из `/api/usage.json` в отчёт.
pub fn merge_usage(report: &mut StatusReport, usage: &UsageMap, totals: Option<&Value>) {
    if usage.is_empty() {
        // Как в Python: без usage ничего не трогаем, даже итоги.
        let _ = totals;
        return;
    }
    for (mid, item) in report.models.iter_mut() {
        let Some(entry) = usage.get(mid) else {
            continue;
        };
        if let Some(tps) = entry.tps {
            item.tps = Some(tps);
        }
        if let Some(requests) = entry.requests_7d {
            item.requests_7d = Some(requests);
        }
    }
    if let Some(Value::Object(totals)) = totals {
        report.tps = parse_float(totals.get("tps_1h"));
        report.success_1h = parse_uptime_percent(totals.get("success_1h"), true);
    }
}

fn severity(state: &str) -> u8 {
    match state {
        "up" => 1,
        "maintenance" | "degraded" => 2,
        "down" => 3,
        _ => 0,
    }
}

fn normalize(text: &str) -> String {
    let cleaned: String = text
        .to_lowercase()
        .chars()
        .map(|ch| if ch.is_alphanumeric() { ch } else { ' ' })
        .collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn variants(mid: &str) -> Vec<String> {
    let pretty = utils::pretty_name(mid);
    let mut out = vec![
        mid.to_string(),
        pretty.clone(),
        mid.replace('-', " "),
        mid.replace('_', " "),
        pretty.replace('.', " "),
    ];
    if let Some((_, rest)) = mid.split_once('/') {
        out.push(rest.to_string());
    }
    if let Some(rest) = mid.strip_prefix("atr-") {
        out.push(rest.to_string());
        out.push(utils::pretty_name(rest));
    }
    out
}

fn lookup_map(known: &[String]) -> HashMap<String, String> {
    let mut lookup = HashMap::new();
    for mid in known {
        for variant in variants(mid) {
            let key = normalize(&variant);
            if !key.is_empty() {
                lookup.entry(key).or_insert_with(|| mid.clone());
            }
        }
    }
    lookup
}

fn match_model(candidate: &str, lookup: &HashMap<String, String>, allow_unknown: bool) -> Option<String> {
    let mut text = candidate.trim().to_string();
    if text.is_empty() {
        return None;
    }
    if let Some((provider, rest)) = text.split_once('/') {
        if (provider == "reformboss" || provider == "rb") && !rest.is_empty() {
            text = rest.to_string();
        }
    }
    let key = normalize(&text);
    if let Some(found) = lookup.get(&key) {
        return Some(found.clone());
    }
    if !allow_unknown || !plausible_model(&text) {
        return None;
    }
    Some(text)
}

fn plausible_model(text: &str) -> bool {
    let text = text.trim();
    if text.is_empty() || text.chars().count() > 80 || text.contains(char::is_whitespace) {
        return false;
    }
    let low = text.to_lowercase();
    if BLOCKLIST.contains(&low.as_str()) {
        return false;
    }
    let Ok(pattern) = Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._:/+-]*$") else {
        return false;
    };
    if !pattern.is_match(text) {
        return false;
    }
    if !text.chars().any(|ch| ch.is_ascii_digit())
        && !text.chars().any(|ch| "-_/:.".contains(ch))
    {
        return false;
    }
    !low.ends_with("-api") && !low.ends_with("-gateway") && !low.ends_with("-status")
}

fn first_value<'a>(node: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    for key in keys {
        if let Some(value) = node.get(*key) {
            if !value.is_null() {
                return Some(value);
            }
        }
    }
    None
}

fn merge_model(
    found: &mut BTreeMap<String, ModelStatus>,
    mid: &str,
    uptime: Option<f64>,
    state: Option<&str>,
    raw: &str,
) {
    let item = found
        .entry(mid.to_string())
        .or_insert_with(|| ModelStatus::new(mid));
    if let Some(value) = uptime {
        item.uptime = Some(match item.uptime {
            Some(current) => current.min(value),
            None => value,
        });
    }
    if let Some(state) = state {
        if severity(state) >= severity(&item.state) {
            item.state = state.to_string();
        }
    }
    if !raw.is_empty() && item.raw.is_empty() {
        item.raw = raw
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(240)
            .collect();
    }
}

fn walk_json(
    node: &Value,
    lookup: &HashMap<String, String>,
    found: &mut BTreeMap<String, ModelStatus>,
    info: &mut GlobalInfo,
    depth: usize,
    allow_unknown: bool,
    inside_model: bool,
) {
    if depth > 12 {
        return;
    }
    match node {
        Value::Array(items) => {
            for item in items {
                walk_json(
                    item,
                    lookup,
                    found,
                    info,
                    depth + 1,
                    allow_unknown,
                    inside_model,
                );
            }
        }
        Value::Object(object) => {
            let attrs = object.get("attributes").and_then(Value::as_object);
            let candidate = first_value(object, &MODEL_KEYS)
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| {
                    attrs
                        .and_then(|map| first_value(map, &MODEL_KEYS))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                });
            let uptime = first_value(object, &UPTIME_KEYS)
                .and_then(|value| parse_uptime(Some(value)))
                .or_else(|| {
                    attrs
                        .and_then(|map| first_value(map, &UPTIME_KEYS))
                        .and_then(|value| parse_uptime(Some(value)))
                });
            let state = first_value(object, &STATE_KEYS)
                .and_then(|value| parse_state(Some(value)))
                .or_else(|| {
                    attrs
                        .and_then(|map| first_value(map, &STATE_KEYS))
                        .and_then(|value| parse_state(Some(value)))
                });
            let is_model_record = candidate.is_some() && (uptime.is_some() || state.is_some());

            if depth <= 1 && !inside_model && !is_model_record {
                for key in ["uptime", "availability"] {
                    if info.uptime.is_none() {
                        info.uptime = parse_uptime(object.get(key));
                    }
                }
                for key in ["status", "indicator", "state", "health"] {
                    let Some(value) = object.get(key) else {
                        continue;
                    };
                    if let Value::String(_) = value {
                        if let Some(state) = parse_state(Some(value)) {
                            info.gateway = Some(state);
                        }
                    } else if let Value::Object(inner) = value {
                        if depth == 0 {
                            for inner_key in ["indicator", "status", "description"] {
                                if let Some(state) = parse_state(inner.get(inner_key)) {
                                    info.gateway = Some(state);
                                    break;
                                }
                            }
                        }
                    }
                }
            }

            if let Some(candidate) = candidate.as_deref() {
                if uptime.is_some() || state.is_some() {
                    if let Some(mid) = match_model(candidate, lookup, allow_unknown) {
                        merge_model(found, &mid, uptime, state.as_deref(), candidate);
                    }
                }
            }

            for (key, value) in object {
                match value {
                    Value::Object(inner) => {
                        let is_container = MODEL_CONTAINERS.contains(&key.as_str());
                        let mut mid = None;
                        if is_container || plausible_model(key) {
                            mid = match_model(key, lookup, allow_unknown || is_container);
                        }
                        let inner_attrs = inner.get("attributes").and_then(Value::as_object);
                        let mut inner_uptime = first_value(inner, &UPTIME_KEYS)
                            .and_then(|value| parse_uptime(Some(value)));
                        let mut inner_state = first_value(inner, &STATE_KEYS)
                            .and_then(|value| parse_state(Some(value)));
                        if let Some(attrs) = inner_attrs {
                            if inner_uptime.is_none() {
                                inner_uptime = first_value(attrs, &UPTIME_KEYS)
                                    .and_then(|value| parse_uptime(Some(value)));
                            }
                            if inner_state.is_none() {
                                inner_state = first_value(attrs, &STATE_KEYS)
                                    .and_then(|value| parse_state(Some(value)));
                            }
                        }
                        if let Some(mid) = mid.as_deref() {
                            if inner_uptime.is_some() || inner_state.is_some() {
                                merge_model(
                                    found,
                                    mid,
                                    inner_uptime,
                                    inner_state.as_deref(),
                                    key,
                                );
                            }
                        }
                        let child_is_model = inside_model
                            || mid.is_some()
                            || (!is_container && plausible_model(key));
                        walk_json(
                            value,
                            lookup,
                            found,
                            info,
                            depth + 1,
                            allow_unknown || is_container,
                            child_is_model,
                        );
                    }
                    Value::Array(_) => {
                        let is_container = MODEL_CONTAINERS.contains(&key.as_str());
                        walk_json(
                            value,
                            lookup,
                            found,
                            info,
                            depth + 1,
                            allow_unknown || is_container,
                            inside_model,
                        );
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

fn html_unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(index) = rest.find('&') {
        out.push_str(&rest[..index]);
        let after = &rest[index..];
        let Some(end) = after.find(';') else {
            out.push_str(after);
            return out;
        };
        let entity = &after[1..end];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" | "#39" => Some('\''),
            "nbsp" => Some(' '),
            _ => {
                let code = entity
                    .strip_prefix("#x")
                    .or_else(|| entity.strip_prefix("#X"))
                    .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                    .or_else(|| entity.strip_prefix('#').and_then(|num| num.parse().ok()));
                code.and_then(char::from_u32)
            }
        };
        match decoded {
            Some(ch) => out.push(ch),
            None => out.push_str(&after[..end + 1]),
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

fn visible_text(text: &str) -> String {
    let mut out = text.to_string();
    for pattern in [r"(?is)<script\b.*?</script[^>]*>", r"(?is)<style\b.*?</style[^>]*>"] {
        if let Ok(re) = Regex::new(pattern) {
            out = re.replace_all(&out, " ").to_string();
        }
    }
    if let Ok(re) = Regex::new(r"(?s)<[^>]+>") {
        out = re.replace_all(&out, " ").to_string();
    }
    out = html_unescape(&out);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn embedded_json(text: &str) -> Vec<Value> {
    let Ok(re) = Regex::new(
        r#"(?is)<script[^>]*(?:type="application/(?:ld\+)?json"|id="__NEXT_DATA__")[^>]*>(.*?)</script>"#,
    ) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for capture in re.captures_iter(text) {
        if let Some(raw) = capture.get(1) {
            if let Ok(value) = serde_json::from_str::<Value>(raw.as_str().trim()) {
                out.push(value);
            }
        }
    }
    out
}

fn floor_boundary(text: &str, index: usize) -> usize {
    let mut index = index.min(text.len());
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn chars_before(text: &str, index: usize, count: usize) -> usize {
    let index = floor_boundary(text, index);
    text[..index]
        .char_indices()
        .rev()
        .take(count)
        .last()
        .map(|(start, _)| start)
        .unwrap_or(0)
}

fn chars_after(text: &str, index: usize, count: usize) -> usize {
    let index = floor_boundary(text, index);
    text[index..]
        .char_indices()
        .nth(count)
        .map(|(offset, _)| index + offset)
        .unwrap_or(text.len())
}

/// Нижний регистр текста с картой обратно в байтовые границы оригинала.
/// Нужен, чтобы поиск был регистронезависимым, а срезы - по `char`-границам.
struct PlainMap {
    plain: String,
    low: String,
    boundaries: Vec<(usize, usize)>,
}

impl PlainMap {
    fn new(plain: String) -> Self {
        let mut low = String::with_capacity(plain.len());
        let mut boundaries = Vec::new();
        for (plain_pos, ch) in plain.char_indices() {
            boundaries.push((low.len(), plain_pos));
            for lower in ch.to_lowercase() {
                low.push(lower);
            }
        }
        boundaries.push((low.len(), plain.len()));
        Self {
            plain,
            low,
            boundaries,
        }
    }

    fn to_plain(&self, low_pos: usize) -> usize {
        match self
            .boundaries
            .binary_search_by_key(&low_pos, |(low, _)| *low)
        {
            Ok(index) => self.boundaries[index].1,
            Err(index) => self
                .boundaries
                .get(index)
                .map(|(_, plain)| *plain)
                .unwrap_or(self.plain.len()),
        }
    }

    fn to_low(&self, plain_pos: usize) -> usize {
        match self
            .boundaries
            .binary_search_by_key(&plain_pos, |(_, plain)| *plain)
        {
            Ok(index) => self.boundaries[index].0,
            Err(index) => self
                .boundaries
                .get(index)
                .map(|(low, _)| *low)
                .unwrap_or(self.low.len()),
        }
    }

    fn find_all(&self, needle: &str, limit: usize) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let mut offset = 0usize;
        while let Some(found) = self.low.get(offset..).and_then(|tail| tail.find(needle)) {
            let start = offset + found;
            let end = start + needle.len();
            out.push((self.to_plain(start), self.to_plain(end)));
            offset = start + 1;
            if out.len() >= limit {
                break;
            }
        }
        out
    }
}

fn percent_near(text: &str, start: usize, end: usize, limit: usize) -> Option<f64> {
    let window_start = chars_before(text, start, 120);
    let limit = if limit == 0 { text.len() } else { limit };
    let window_end = chars_after(text, end, 400).min(limit);
    if window_start >= window_end {
        return None;
    }
    let window = &text[window_start..window_end];
    let re = Regex::new(r"(\d{1,3}(?:[.,]\d+)?)\s*%").ok()?;
    let mut best: Option<(usize, String)> = None;
    for found in re.captures_iter(window) {
        let Some(whole) = found.get(0) else { continue };
        let Some(number) = found.get(1) else { continue };
        let name_start = start.saturating_sub(window_start);
        let name_end = end.saturating_sub(window_start);
        let distance = if whole.start() >= name_end.saturating_sub(1) {
            whole.start().saturating_sub(name_end)
        } else {
            name_start.saturating_sub(whole.end()) + 10_000
        };
        if best.as_ref().map(|(current, _)| distance < *current).unwrap_or(true) {
            best = Some((distance, number.as_str().to_string()));
        }
    }
    best.and_then(|(_, number)| {
        let value = Value::String(number);
        parse_uptime(Some(&value))
    })
}

fn state_near(text: &str) -> Option<&'static str> {
    let low = text.to_lowercase();
    for phrase in DOWN_PHRASES {
        if low.contains(phrase) {
            return Some("down");
        }
    }
    for phrase in DEGRADED_PHRASES {
        if low.contains(phrase) {
            return Some("degraded");
        }
    }
    for word in ["down", "offline", "unavailable", "недоступ", "не работает"] {
        if low.contains(word) {
            return Some("down");
        }
    }
    for word in ["degraded", "partial", "сбой", "деградац"] {
        if low.contains(word) {
            return Some("degraded");
        }
    }
    for phrase in UP_PHRASES {
        if low.contains(phrase) {
            return Some("up");
        }
    }
    for word in ["operational", "working", "работает", "доступн"] {
        if low.contains(word) {
            return Some("up");
        }
    }
    None
}

fn row_end(map: &PlainMap, end: usize, known: &[String], current: &str) -> usize {
    let mut limit = map.plain.len();
    let low_end = map.to_low(end);
    for other in known {
        if other == current {
            continue;
        }
        for variant in variants(other) {
            let needle = variant.to_lowercase();
            if needle.chars().count() < 3 {
                continue;
            }
            if let Some(found) = map
                .low
                .get(low_end..)
                .and_then(|tail| tail.find(&needle))
            {
                limit = limit.min(map.to_plain(low_end + found));
            }
        }
    }
    limit
}

fn parse_text(
    text: &str,
    known: &[String],
    found: &mut BTreeMap<String, ModelStatus>,
    info: &mut GlobalInfo,
) {
    let map = PlainMap::new(visible_text(text));
    let plain = &map.plain;
    for mid in known {
        let mut positions = Vec::new();
        for variant in variants(mid) {
            let needle = variant.to_lowercase();
            if needle.chars().count() < 3 {
                continue;
            }
            positions.extend(map.find_all(&needle, 40));
        }
        if positions.is_empty() {
            continue;
        }
        positions.truncate(20);
        let mut best_uptime: Option<f64> = None;
        let mut best_state: Option<&str> = None;
        for (start, end) in positions {
            let limit = row_end(&map, end, known, mid);
            let uptime = percent_near(plain, start, end, limit);
            let state_start = chars_before(plain, start, 40);
            let state_end = chars_after(plain, end, 300).min(limit);
            if state_start < state_end {
                if let Some(state) = state_near(&plain[state_start..state_end]) {
                    if severity(state) >= severity(best_state.unwrap_or("unknown")) {
                        best_state = Some(state);
                    }
                }
            }
            if let Some(value) = uptime {
                best_uptime = Some(match best_uptime {
                    Some(current) => current.min(value),
                    None => value,
                });
            }
        }
        if best_uptime.is_some() || best_state.is_some() {
            merge_model(found, mid, best_uptime, best_state, mid);
        }
    }

    if known.is_empty() {
        if let Ok(re) = Regex::new(
            r"(?i)([a-z0-9][a-z0-9._:/+-]{2,})\s*(?:[-–:|]\s*)?(\d{1,3}(?:[.,]\d+)?)\s*%",
        ) {
            for capture in re.captures_iter(plain) {
                let Some(mid) = capture.get(1).map(|found| found.as_str()) else {
                    continue;
                };
                if !plausible_model(mid) {
                    continue;
                }
                let raw = capture.get(0).map(|found| found.as_str()).unwrap_or(mid);
                let uptime = capture.get(2).and_then(|value| {
                    parse_uptime_percent(Some(&Value::String(value.as_str().to_string())), true)
                });
                merge_model(found, mid, uptime, None, raw);
            }
        }
    }

    if info.uptime.is_none() {
        for keyword in ["uptime", "доступность", "availability"] {
            let mut offset = 0;
            while let Some(found_at) = map
                .low
                .get(offset..)
                .and_then(|tail| tail.find(keyword))
            {
                let start_low = offset + found_at;
                let end_low = start_low + keyword.len();
                let start = map.to_plain(start_low);
                let end = map.to_plain(end_low);
                if let Some(value) = percent_near(plain, start, end, plain.len()) {
                    info.uptime = Some(value);
                    break;
                }
                offset = start_low + 1;
            }
            if info.uptime.is_some() {
                break;
            }
        }
    }

    if found.is_empty() {
        if let Some(state) = state_near(plain) {
            info.gateway = Some(state.to_string());
        }
    }
}

/// Разобрать страницу статуса без сети.
pub fn parse(text: &str, known: &[String]) -> StatusReport {
    let lookup = lookup_map(known);
    let mut found = BTreeMap::new();
    let mut info = GlobalInfo::default();
    let mut parsed = false;

    match serde_json::from_str::<Value>(text) {
        Ok(data) => {
            parsed = true;
            walk_json(&data, &lookup, &mut found, &mut info, 0, false, false);
        }
        Err(_) => {
            for item in embedded_json(text) {
                parsed = true;
                walk_json(&item, &lookup, &mut found, &mut info, 0, false, false);
            }
            if !text.trim().is_empty() {
                parse_text(text, known, &mut found, &mut info);
                parsed = true;
            }
        }
    }

    let mut gateway = info.gateway.unwrap_or_else(unknown_state);
    let states: Vec<&str> = found
        .values()
        .map(|item| item.state.as_str())
        .filter(|state| *state != "unknown")
        .collect();
    if gateway == "unknown" && !states.is_empty() {
        if states.iter().all(|state| *state == "down") {
            gateway = "down".to_string();
        } else if states
            .iter()
            .any(|state| matches!(*state, "down" | "degraded" | "maintenance"))
        {
            gateway = if states.iter().all(|state| *state == "down") {
                "down".to_string()
            } else {
                "degraded".to_string()
            };
        } else {
            gateway = "up".to_string();
        }
    }

    let mut uptime = info.uptime;
    if uptime.is_none() {
        let values: Vec<f64> = found.values().filter_map(|item| item.uptime).collect();
        if !values.is_empty() {
            uptime = Some(round2(values.iter().sum::<f64>() / values.len() as f64));
        }
    }

    let mut report = StatusReport {
        ok: parsed,
        gateway,
        uptime,
        models: found,
        raw_excerpt: text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(MAX_EXCERPT)
            .collect(),
        ..StatusReport::default()
    };
    if !parsed {
        report.error = "страница статуса пуста".to_string();
    }
    report
}

fn truncate_bytes(mut text: String, limit: usize) -> String {
    if text.len() <= limit {
        return text;
    }
    let mut end = limit;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text
}

/// Адрес JSON API рядом со страницей статуса (корень сайта).
pub fn api_url(path: &str) -> String {
    let base = url();
    let Some((scheme, rest)) = base.split_once("://") else {
        return path.to_string();
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    if host.is_empty() {
        return path.to_string();
    }
    format!("{scheme}://{host}{path}")
}

fn fetch_text(target: &str, timeout: Duration) -> (Option<String>, String) {
    if target.is_empty() {
        return (None, "адрес статуса не задан".to_string());
    }
    let headers = [(
        "Accept",
        "application/json,text/html;q=0.9,*/*;q=0.8",
    )];
    match http::get(target, &headers, timeout) {
        Ok(text) => (Some(truncate_bytes(text, MAX_BYTES)), String::new()),
        Err(error) => {
            let message = match error.status {
                Some(code) => format!("HTTP {code}"),
                None => format!("сеть: {}", error.message),
            };
            (None, message)
        }
    }
}

/// Скачать страницу: `(текст, ошибка)`, ошибка не бросается.
pub fn fetch(timeout: Duration) -> (Option<String>, String) {
    fetch_text(&url(), timeout)
}

fn fetch_json(path: &str, timeout: Duration) -> (Option<Value>, Option<String>, String) {
    let (text, error) = fetch_text(&api_url(path), timeout);
    let Some(text) = text else {
        return (None, None, error);
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(value @ Value::Object(_)) => (Some(value), Some(text), String::new()),
        Ok(_) => (None, Some(text), "JSON: не объект".to_string()),
        Err(error) => (None, Some(text), format!("JSON: {error}")),
    }
}

/// Скачать `/api/status.json`. Возвращает `(payload, текст, ошибка)`.
pub fn fetch_status_json(timeout: Duration) -> (Option<Value>, Option<String>, String) {
    fetch_json(STATUS_JSON_PATH, timeout)
}

/// Скачать `/api/usage.json`. Ошибка не критична для статуса.
pub fn fetch_usage_json(timeout: Duration) -> (Option<Value>, String) {
    let (payload, _text, error) = fetch_json(USAGE_JSON_PATH, timeout);
    (payload, error)
}

/// Свежий отчёт: JSON API, при неудаче - HTML страницы.
pub fn fetch_report(timeout: Duration, known: &[String]) -> (Option<StatusReport>, String) {
    let (payload, text, error) = fetch_status_json(timeout);
    if let Some(payload) = payload {
        let excerpt = text
            .unwrap_or_default()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let mut report = parse_status_json(&payload, "", &excerpt);
        let (usage_payload, _usage_error) = fetch_usage_json(timeout);
        if let Some(usage_payload) = usage_payload {
            let usage = parse_usage_json(&usage_payload);
            merge_usage(&mut report, &usage, usage_payload.get("totals"));
        }
        return (Some(report), String::new());
    }

    let (text, html_error) = fetch(timeout);
    if let Some(text) = text {
        let mut report = parse(&text, known);
        report.source = "html".to_string();
        return (Some(report), String::new());
    }
    let message = if !error.is_empty() {
        error
    } else if !html_error.is_empty() {
        html_error
    } else {
        "нет ответа".to_string()
    };
    (None, message)
}

/// В тестах не ходим в сеть: ожидание таймаута замедляет весь прогон.
pub fn network_allowed() -> bool {
    let flag = std::env::var(ENV_FLAG)
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    if matches!(flag.as_str(), "1" | "true" | "yes" | "on") {
        return true;
    }
    if cfg!(test) {
        return false;
    }
    let under_test_binary = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(|parent| parent.file_name().is_some_and(|name| name == "deps")))
        .unwrap_or(false);
    !under_test_binary
}

pub fn load(path: &Path) -> Option<StatusReport> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            debug::warn(
                "status",
                "status.json не читается",
                &[("error", &error.to_string())],
            );
            return None;
        }
    };
    match StatusReport::from_json(&text) {
        Ok(report) => Some(report),
        Err(error) => {
            debug::warn(
                "status",
                "status.json не разбирается",
                &[("error", &error.to_string())],
            );
            None
        }
    }
}

pub fn save(path: &Path, report: &StatusReport) -> bool {
    let text = match report.to_json() {
        Ok(text) => text + "\n",
        Err(error) => {
            debug::warn(
                "status",
                "status.json не собрался",
                &[("error", &error.to_string())],
            );
            return false;
        }
    };
    match utils::atomic_write(path, &text) {
        Ok(()) => true,
        Err(error) => {
            debug::warn(
                "status",
                "status.json не записан",
                &[("error", &error.to_string())],
            );
            false
        }
    }
}

fn refresh_if_due_with<F>(
    paths: &AppPaths,
    force: bool,
    known: &[String],
    now: DateTime<Local>,
    timeout: Duration,
    fetch: F,
) -> Option<StatusReport>
where
    F: FnOnce(Duration, &[String]) -> (Option<StatusReport>, String),
{
    if !enabled() {
        return None;
    }
    let current = load(&paths.status_cache());
    if !force && !due(current.as_ref(), now, INTERVAL) {
        return current;
    }

    let (report, error) = fetch(timeout, known);
    let moment = now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    if let Some(mut report) = report {
        report.fetched_at = moment;
        report.ok = true;
        save(&paths.status_cache(), &report);
        let source = if report.source.is_empty() {
            "html".to_string()
        } else {
            report.source.clone()
        };
        debug::event(
            "status",
            "статус обновлён",
            &[
                ("gateway", &report.gateway),
                ("models", &report.models.len().to_string()),
                (
                    "uptime",
                    &report
                        .uptime
                        .map(|value| value.to_string())
                        .unwrap_or_else(|| "-".to_string()),
                ),
                ("source", &source),
            ],
        );
        Some(report)
    } else {
        let message = if error.is_empty() {
            "нет ответа".to_string()
        } else {
            error
        };
        let mut report = StatusReport {
            fetched_at: moment,
            ok: false,
            error: message.clone(),
            ..StatusReport::default()
        };
        if let Some(previous) = current {
            // Последний удачный снимок остаётся в кеше: интерфейс показывает
            // его с пометкой «нет связи», а sync не делает выводов.
            report.gateway = previous.gateway;
            report.uptime = previous.uptime;
            report.models = previous.models;
            report.raw_excerpt = previous.raw_excerpt;
            report.source = previous.source;
            report.tps = previous.tps;
            report.success_1h = previous.success_1h;
            report.updated = previous.updated;
        }
        save(&paths.status_cache(), &report);
        debug::warn(
            "status",
            "страница статуса недоступна",
            &[("error", &message)],
        );
        Some(report)
    }
}

/// Обновить кеш, если прошёл новый 10-минутный интервал.
pub fn refresh_if_due(
    paths: &AppPaths,
    force: bool,
    known: &[String],
    now: DateTime<Local>,
    timeout: Duration,
) -> Option<StatusReport> {
    if !network_allowed() {
        // Под тестами статус выключен: реальный кеш пользователя не должен
        // влиять на правки конфига в чужом прогоне.
        return None;
    }
    refresh_if_due_with(paths, force, known, now, timeout, |timeout, known| {
        fetch_report(timeout, known)
    })
}

fn gateway_text(gateway: &str) -> &'static str {
    match gateway {
        "up" => "работает",
        "degraded" => "деградация",
        "down" => "недоступен",
        _ => "неизвестно",
    }
}

fn age_text(seconds: i64) -> String {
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

fn format_g(value: f64) -> String {
    if !value.is_finite() {
        return value.to_string();
    }
    if value == 0.0 {
        return "0".to_string();
    }
    let abs = value.abs();
    if !(1e-4..1e6).contains(&abs) {
        return format!("{value:e}");
    }
    let exponent = abs.log10().floor() as i32;
    let decimals = (5 - exponent).max(0) as usize;
    let formatted = format!("{value:.decimals$}");
    if formatted.contains('.') {
        formatted
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_string()
    } else {
        formatted
    }
}

pub fn short_status(report: Option<&StatusReport>) -> String {
    let Some(report) = report else {
        return "статус=нет данных".to_string();
    };
    if !report.ok {
        return "статус=нет связи".to_string();
    }
    let mut parts = vec![format!("статус={}", gateway_text(&report.gateway))];
    if let Some(uptime) = report.uptime {
        parts.push(format!("uptime={}%", format_g(uptime)));
    }
    if let Some(tps) = report.tps {
        parts.push(format!("tps={}", format_g(tps)));
    }
    let down = down_models(Some(report)).len();
    if down > 0 {
        parts.push(format!("недоступно={down}"));
    }
    parts.join(" ")
}

pub fn status_line(report: Option<&StatusReport>, now: DateTime<Local>) -> String {
    let Some(report) = report else {
        return "статус шлюза: нет данных (агент обновит при следующем цикле)".to_string();
    };
    if !report.ok {
        let detail = if report.error.is_empty() {
            "нет ответа"
        } else {
            &report.error
        };
        let mut line = format!("статус шлюза: нет связи ({detail})");
        if let Some(uptime) = report.uptime {
            line.push_str(&format!(", последний uptime {}%", format_g(uptime)));
        }
        return line;
    }
    let mut parts = vec![format!("статус шлюза: {}", gateway_text(&report.gateway))];
    if let Some(uptime) = report.uptime {
        parts.push(format!("uptime {}%", format_g(uptime)));
    }
    if let Some(tps) = report.tps {
        parts.push(format!("скорость {} t/s", format_g(tps)));
    }
    if let Some(success) = report.success_1h {
        parts.push(format!("успешность {}%", format_g(success)));
    }
    if !report.models.is_empty() {
        parts.push(format!("моделей {}", report.models.len()));
        let up = up_models(Some(report)).len();
        let down = down_models(Some(report)).len();
        if up > 0 || down > 0 {
            parts.push(format!("доступно {up}, недоступно {down}"));
        }
    }
    if let Some(fetched) = parsed_time(&report.fetched_at) {
        let age = now.signed_duration_since(fetched).num_seconds().max(0);
        parts.push(format!("обновлён {}", age_text(age)));
    }
    parts.join(" · ")
}

pub fn is_down(info: &ModelStatus) -> bool {
    info.state == "down" || info.uptime.map(|uptime| uptime < 50.0).unwrap_or(false)
}

pub fn model_status<'a>(report: Option<&'a StatusReport>, mid: &str) -> Option<&'a ModelStatus> {
    report?.models.get(mid)
}

pub fn is_up(info: &ModelStatus) -> bool {
    if info.state == "down" {
        return false;
    }
    if info.state == "up" {
        return true;
    }
    if info.state == "degraded" || info.state == "maintenance" {
        return false;
    }
    info.uptime.map(|uptime| uptime >= 90.0).unwrap_or(false)
}

pub fn down_models(report: Option<&StatusReport>) -> Vec<String> {
    let Some(report) = report else {
        return Vec::new();
    };
    report
        .models
        .iter()
        .filter(|(_, info)| is_down(info))
        .map(|(mid, _)| mid.clone())
        .collect()
}

pub fn up_models(report: Option<&StatusReport>) -> Vec<String> {
    let Some(report) = report else {
        return Vec::new();
    };
    report
        .models
        .iter()
        .filter(|(_, info)| is_up(info))
        .map(|(mid, _)| mid.clone())
        .collect()
}

/// Модель, спрятанная по статусу.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct HiddenEntry {
    #[serde(default)]
    pub since: String,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uptime: Option<f64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub state: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub seen: String,
}

pub type HiddenState = BTreeMap<String, HiddenEntry>;

pub fn load_hidden(path: &Path) -> HiddenState {
    let Ok(text) = std::fs::read_to_string(path) else {
        return HiddenState::new();
    };
    match serde_json::from_str::<HiddenState>(&text) {
        Ok(state) => state,
        Err(error) => {
            debug::warn(
                "status",
                "status-hidden.json не читается",
                &[("error", &error.to_string())],
            );
            HiddenState::new()
        }
    }
}

pub fn save_hidden(path: &Path, state: &HiddenState) -> bool {
    let text = match serde_json::to_string_pretty(state) {
        Ok(text) => text + "\n",
        Err(error) => {
            debug::warn(
                "status",
                "status-hidden.json не собрался",
                &[("error", &error.to_string())],
            );
            return false;
        }
    };
    match utils::atomic_write(path, &text) {
        Ok(()) => true,
        Err(error) => {
            debug::warn(
                "status",
                "status-hidden.json не записан",
                &[("error", &error.to_string())],
            );
            false
        }
    }
}

fn hours_since(value: &str, now: DateTime<Local>) -> Option<f64> {
    let since = parsed_time(value)?;
    Some(now.signed_duration_since(since).num_seconds() as f64 / 3600.0)
}

/// Сколько часов модель должна быть недоступна, прежде чем её прятать.
pub fn hide_after_hours(value: Option<f64>) -> f64 {
    if let Some(value) = value {
        return value.max(0.0);
    }
    std::env::var("REFORMBOSS_STATUS_HIDE_AFTER_HOURS")
        .ok()
        .and_then(|raw| raw.replace(',', ".").parse::<f64>().ok())
        .map(|value| value.max(0.0))
        .unwrap_or(HIDE_AFTER_HOURS)
}

/// Решение по статусу: кого спрятать, вернуть и не добавлять.
#[derive(Clone, Debug, Default)]
pub struct Plan {
    pub state: HiddenState,
    pub hide: Vec<String>,
    pub restore: Vec<String>,
    pub skip: Vec<String>,
}

pub fn plan(
    report: Option<&StatusReport>,
    live: &[String],
    cfg_models: &[String],
    state: HiddenState,
    now: DateTime<Local>,
    hide_after: Option<f64>,
) -> Plan {
    plan_with_keep(report, live, cfg_models, state, now, hide_after, &[])
}

/// Как [`plan`], но дополнительные модели из `keep` (основная и малая)
/// никогда не прячутся.
pub fn plan_with_keep(
    report: Option<&StatusReport>,
    live: &[String],
    cfg_models: &[String],
    state: HiddenState,
    now: DateTime<Local>,
    hide_after: Option<f64>,
    keep: &[String],
) -> Plan {
    let mut result = Plan {
        state: state.clone(),
        ..Plan::default()
    };
    let Some(report) = report else {
        return result;
    };
    if !report.ok || report.gateway == "down" {
        return result;
    }

    let after = hide_after_hours(hide_after);
    let live_set: HashSet<&str> = live.iter().map(String::as_str).collect();
    let cfg_set: HashSet<&str> = cfg_models.iter().map(String::as_str).collect();
    let known: HashSet<&str> = live_set.union(&cfg_set).copied().collect();
    let reported: HashSet<&str> = report.models.keys().map(String::as_str).collect();

    let stale: Vec<String> = result
        .state
        .iter()
        .filter(|(mid, item)| {
            (!reported.contains(mid.as_str()) && !item.hidden)
                || !known.contains(mid.as_str())
        })
        .map(|(mid, _)| mid.clone())
        .collect();
    for mid in stale {
        result.state.remove(&mid);
    }

    let mut candidates = Vec::new();
    let mut sorted: Vec<&String> = report.models.keys().collect();
    sorted.sort();
    for mid in sorted {
        if !known.contains(mid.as_str()) {
            continue;
        }
        let Some(info) = report.models.get(mid) else {
            continue;
        };
        if is_down(info) {
            let entry = result
                .state
                .entry(mid.clone())
                .or_insert_with(|| HiddenEntry {
                    since: now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                    hidden: false,
                    ..HiddenEntry::default()
                });
            entry.uptime = info.uptime;
            entry.state = info.state.clone();
            entry.seen = now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
            if !cfg_set.contains(mid.as_str()) {
                result.skip.push(mid.clone());
                continue;
            }
            if entry.hidden {
                if cfg_set.contains(mid.as_str()) {
                    // Модель вернули руками: отсчитываем срок заново.
                    entry.hidden = false;
                    entry.since = now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
                } else {
                    continue;
                }
            }
            if let Some(hours) = hours_since(&entry.since, now) {
                if hours >= after {
                    candidates.push(mid.clone());
                }
            }
        } else if is_up(info) {
            if let Some(entry) = result.state.remove(mid) {
                if entry.hidden && !cfg_set.contains(mid.as_str()) {
                    result.restore.push(mid.clone());
                }
            }
        }
    }

    let primary = refs::primary_model(live.iter().cloned());
    let mut protected: HashSet<&str> = keep.iter().map(String::as_str).collect();
    if let Some(primary) = primary.as_deref() {
        protected.insert(primary);
    }
    let mut hide = Vec::new();
    for mid in candidates {
        if protected.contains(mid.as_str()) {
            continue;
        }
        if cfg_set.len().saturating_sub(hide.len()) <= 1 {
            break;
        }
        hide.push(mid);
    }
    for mid in &hide {
        if let Some(entry) = result.state.get_mut(mid) {
            entry.hidden = true;
        }
    }
    result.hide = hide;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(hour: u32, minute: u32) -> DateTime<Local> {
        Local
            .with_ymd_and_hms(2026, 12, 10, hour, minute, 0)
            .single()
            .unwrap()
    }

    fn known(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    fn report(models: &[(&str, f64, &str)]) -> StatusReport {
        StatusReport {
            ok: true,
            gateway: "up".to_string(),
            models: models
                .iter()
                .map(|(mid, uptime, state)| {
                    (
                        mid.to_string(),
                        ModelStatus {
                            model: mid.to_string(),
                            uptime: Some(*uptime),
                            state: state.to_string(),
                            raw: String::new(),
                            ..ModelStatus::default()
                        },
                    )
                })
                .collect(),
            ..StatusReport::new()
        }
    }

    #[test]
    fn parses_flat_json_with_provider_prefix() {
        let text = r#"{"status":"ok","uptime":99.95,"models":{
            "reformboss/deepseek-v4-1-flash":{"uptime":99.8,"status":"operational"},
            "qwen-max":{"availability":"44%","state":"down"}}}"#;
        let parsed = parse(text, &known(&["deepseek-v4-1-flash", "qwen-max"]));
        assert!(parsed.ok);
        assert_eq!(parsed.uptime, Some(99.95));
        assert_eq!(parsed.models["deepseek-v4-1-flash"].uptime, Some(99.8));
        assert_eq!(parsed.models["deepseek-v4-1-flash"].state, "up");
        assert_eq!(parsed.models["qwen-max"].uptime, Some(44.0));
        assert_eq!(parsed.models["qwen-max"].state, "down");
    }

    #[test]
    fn parses_nested_ratio_uptime() {
        let text = r#"{"data":{"models":[{"name":"qwen-max",
            "uptime_percentage":0.97,"status":"degraded"}]}}"#;
        let parsed = parse(text, &known(&["qwen-max"]));
        assert_eq!(parsed.models["qwen-max"].uptime, Some(97.0));
        assert_eq!(parsed.models["qwen-max"].state, "degraded");
        assert_eq!(parsed.gateway, "degraded");
    }

    #[test]
    fn parses_statuspage_components() {
        let text = r#"{"status":{"indicator":"minor"},"components":[
            {"name":"qwen-max","status":"operational"},
            {"name":"kimi-k3","status":"major_outage"}]}"#;
        let parsed = parse(text, &known(&["qwen-max", "kimi-k3"]));
        assert_eq!(parsed.gateway, "degraded");
        assert_eq!(parsed.models["qwen-max"].state, "up");
        assert_eq!(parsed.models["kimi-k3"].state, "down");
        assert_eq!(down_models(Some(&parsed)), vec!["kimi-k3".to_string()]);
    }

    #[test]
    fn parses_embedded_json() {
        let text = r#"<html><script type="application/json">
            {"models":{"qwen-max":{"uptime":99,"status":"up"}}}
            </script><p>All systems operational</p></html>"#;
        let parsed = parse(text, &known(&["qwen-max"]));
        assert!(parsed.ok);
        assert_eq!(parsed.models["qwen-max"].uptime, Some(99.0));
        assert_eq!(parsed.gateway, "up");
    }

    #[test]
    fn table_rows_take_their_own_percent() {
        let text = r#"<table>
            <tr><td>DeepSeek V4.1 Flash</td><td>99.9%</td><td>operational</td></tr>
            <tr><td>qwen-max</td><td>44%</td><td>down</td></tr>
        </table>"#;
        let parsed = parse(text, &known(&["deepseek-v4-1-flash", "qwen-max"]));
        assert_eq!(
            parsed.models["deepseek-v4-1-flash"].uptime,
            Some(99.9)
        );
        assert_eq!(parsed.models["deepseek-v4-1-flash"].state, "up");
        assert_eq!(parsed.models["qwen-max"].uptime, Some(44.0));
        assert_eq!(parsed.models["qwen-max"].state, "down");
        assert_eq!(parsed.gateway, "degraded");
    }

    #[test]
    fn russian_words_and_comma_percent() {
        let text = "<div>Все системы работают</div><div>qwen-max доступна, 98,5%</div>";
        let parsed = parse(text, &known(&["qwen-max"]));
        assert_eq!(parsed.models["qwen-max"].uptime, Some(98.5));
        assert_eq!(parsed.models["qwen-max"].state, "up");
        assert_eq!(parsed.gateway, "up");
    }

    #[test]
    fn empty_page_is_error() {
        let parsed = parse("", &[]);
        assert!(!parsed.ok);
        assert!(parsed.error.contains("пуста"));
    }

    #[test]
    fn invalid_uptime_is_ignored() {
        let parsed = parse(
            r#"{"models":{"qwen-max":{"uptime":250,"status":"up"}}}"#,
            &known(&["qwen-max"]),
        );
        assert_eq!(parsed.models["qwen-max"].uptime, None);
    }

    #[test]
    fn report_roundtrip_through_json() {
        let parsed = report(&[("qwen-max", 91.25, "up")]);
        let text = parsed.to_json().unwrap();
        let restored = StatusReport::from_json(&text).unwrap();
        assert_eq!(restored.models["qwen-max"].uptime, Some(91.25));
        assert_eq!(restored.models["qwen-max"].state, "up");
    }

    #[test]
    fn next_tick_is_aligned_to_ten_minutes() {
        assert_eq!(next_tick(at(19, 5), INTERVAL), at(19, 10));
        assert_eq!(next_tick(at(19, 10), INTERVAL), at(19, 20));
    }

    #[test]
    fn next_tick_rolls_over_midnight() {
        assert_eq!(next_tick(at(23, 59), INTERVAL), at(0, 0) + chrono::Duration::days(1));
    }

    #[test]
    fn due_uses_clock_buckets() {
        let same = StatusReport {
            fetched_at: at(19, 0).to_rfc3339(),
            ok: true,
            ..StatusReport::new()
        };
        assert!(!due(Some(&same), at(19, 5), INTERVAL));
        let old = StatusReport {
            fetched_at: at(18, 59).to_rfc3339(),
            ok: true,
            ..StatusReport::new()
        };
        assert!(due(Some(&old), at(19, 5), INTERVAL));
    }

    #[test]
    fn missing_time_is_due_and_future_time_is_due() {
        assert!(due(None, at(19, 5), INTERVAL));
        let future = StatusReport {
            fetched_at: at(19, 20).to_rfc3339(),
            ok: true,
            ..StatusReport::new()
        };
        assert!(due(Some(&future), at(19, 5), INTERVAL));
    }

    #[test]
    fn down_model_hides_after_grace() {
        let mut state = HiddenState::new();
        state.insert(
            "qwen-max".to_string(),
            HiddenEntry {
                since: (at(19, 10) - chrono::Duration::hours(7)).to_rfc3339(),
                hidden: false,
                ..HiddenEntry::default()
            },
        );
        let parsed = report(&[
            ("deepseek-v4-1-flash", 99.9, "up"),
            ("qwen-max", 10.0, "down"),
        ]);
        let result = plan(
            Some(&parsed),
            &known(&["deepseek-v4-1-flash", "qwen-max"]),
            &known(&["deepseek-v4-1-flash", "qwen-max"]),
            state,
            at(19, 10),
            Some(6.0),
        );
        assert_eq!(result.hide, vec!["qwen-max".to_string()]);
        assert!(result.state["qwen-max"].hidden);
    }

    #[test]
    fn short_outage_does_not_hide() {
        let parsed = report(&[("qwen-max", 10.0, "down")]);
        let result = plan(
            Some(&parsed),
            &known(&["qwen-max", "qwen-max-plus"]),
            &known(&["qwen-max", "qwen-max-plus"]),
            HiddenState::new(),
            at(19, 10),
            Some(6.0),
        );
        assert!(result.hide.is_empty());
        assert!(!result.state["qwen-max"].hidden);
    }

    #[test]
    fn primary_and_last_model_are_never_hidden() {
        let parsed = report(&[("deepseek-v4-1-flash", 5.0, "down")]);
        let result = plan(
            Some(&parsed),
            &known(&["deepseek-v4-1-flash"]),
            &known(&["deepseek-v4-1-flash"]),
            HiddenState::new(),
            at(19, 10),
            Some(0.0),
        );
        assert!(result.hide.is_empty());
    }

    #[test]
    fn down_new_model_is_skipped() {
        let parsed = report(&[
            ("deepseek-v4-1-flash", 99.0, "up"),
            ("qwen-max", 5.0, "down"),
        ]);
        let result = plan(
            Some(&parsed),
            &known(&["deepseek-v4-1-flash", "qwen-max"]),
            &known(&["deepseek-v4-1-flash"]),
            HiddenState::new(),
            at(19, 10),
            Some(0.0),
        );
        assert_eq!(result.skip, vec!["qwen-max".to_string()]);
        assert!(result.hide.is_empty());
    }

    #[test]
    fn hidden_model_comes_back_when_up() {
        let mut state = HiddenState::new();
        state.insert(
            "qwen-max".to_string(),
            HiddenEntry {
                since: (at(19, 10) - chrono::Duration::days(2)).to_rfc3339(),
                hidden: true,
                ..HiddenEntry::default()
            },
        );
        let parsed = report(&[("qwen-max", 99.9, "up")]);
        let result = plan(
            Some(&parsed),
            &known(&["deepseek-v4-1-flash", "qwen-max"]),
            &known(&["deepseek-v4-1-flash"]),
            state,
            at(19, 10),
            Some(6.0),
        );
        assert_eq!(result.restore, vec!["qwen-max".to_string()]);
        assert!(!result.state.contains_key("qwen-max"));
    }

    #[test]
    fn failed_page_never_changes_config() {
        let mut state = HiddenState::new();
        state.insert(
            "qwen-max".to_string(),
            HiddenEntry {
                since: at(0, 0).to_rfc3339(),
                hidden: true,
                ..HiddenEntry::default()
            },
        );
        let failed = StatusReport {
            ok: false,
            ..StatusReport::new()
        };
        let result = plan(
            Some(&failed),
            &known(&["qwen-max", "deepseek-v4-1-flash"]),
            &known(&["qwen-max", "deepseek-v4-1-flash"]),
            state.clone(),
            at(19, 10),
            Some(0.0),
        );
        assert!(result.hide.is_empty());
        assert!(result.restore.is_empty());
        assert_eq!(result.state, state);
    }

    #[test]
    fn hidden_state_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("status-hidden.json");
        let mut state = HiddenState::new();
        state.insert(
            "qwen-max".to_string(),
            HiddenEntry {
                since: "2026-12-10T19:10:00+00:00".to_string(),
                hidden: true,
                ..HiddenEntry::default()
            },
        );
        assert!(save_hidden(&path, &state));
        assert_eq!(load_hidden(&path), state);
    }

    #[test]
    fn status_cache_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("status.json");
        let mut parsed = report(&[("qwen-max", 98.0, "up")]);
        parsed.fetched_at = "2026-12-10T19:10:00+00:00".to_string();
        assert!(save(&path, &parsed));
        let loaded = load(&path).unwrap();
        assert_eq!(loaded.models["qwen-max"].uptime, Some(98.0));
    }

    #[test]
    fn down_and_up_helpers() {
        let down = ModelStatus {
            uptime: Some(49.0),
            ..ModelStatus::new("x")
        };
        let up = ModelStatus {
            uptime: Some(90.0),
            ..ModelStatus::new("y")
        };
        assert!(is_down(&down));
        assert!(is_up(&up));
        assert!(!is_up(&down));
    }

    #[test]
    fn status_line_handles_missing_and_failed_reports() {
        assert!(status_line(None, at(19, 10)).contains("нет данных"));
        let failed = StatusReport {
            ok: false,
            error: "timeout".to_string(),
            ..StatusReport::new()
        };
        assert!(status_line(Some(&failed), at(19, 10)).contains("timeout"));
    }

    #[test]
    fn parses_status_json_with_usage_fields() {
        let payload = serde_json::json!({
            "overall": "up",
            "uptime": {"d24": 1, "h1": 1},
            "median_latency_ms": 1234,
            "updated": 123,
            "models": [
                {"id": "qwen-max", "state": "up", "uptime_24h": 1, "uptime_1h": "1%"},
                {"id": "deepseek-v4.1-flash", "state": "up", "uptime_1h": 99.5,
                 "uptime_24h": 99.5, "latency_ms": "321", "probe_forbidden": true}
            ]
        });
        let report = parse_status_json(&payload, "2026-12-10T19:10:00+00:00", "raw");
        assert!(report.ok);
        assert_eq!(report.source, "api");
        assert_eq!(report.updated, Some(123));
        assert_eq!(report.gateway, "up");
        assert_eq!(report.uptime, Some(1.0));
        let qwen = &report.models["qwen-max"];
        assert_eq!(qwen.uptime_24h, Some(1.0));
        assert_eq!(qwen.uptime_1h, Some(1.0));
        assert_eq!(qwen.latency_ms, None);
        let forbidden = &report.models["deepseek-v4.1-flash"];
        assert_eq!(forbidden.state, "unknown");
        assert_eq!(forbidden.uptime, None);
        assert_eq!(forbidden.uptime_1h, Some(99.5));
        assert_eq!(forbidden.latency_ms, Some(321));
        assert!(forbidden.probe_forbidden);

        let busy = parse_status_json(&serde_json::json!({"overall": "busy"}), "", "");
        assert_eq!(busy.gateway, "degraded");
        let derived = parse_status_json(
            &serde_json::json!({"models": [
                {"id": "a", "state": "down"},
                {"id": "b", "state": "degraded"}
            ]}),
            "",
            "",
        );
        assert_eq!(derived.gateway, "degraded");
        let all_down = parse_status_json(
            &serde_json::json!({"models": [{"id": "a", "state": "down"}]}),
            "",
            "",
        );
        assert_eq!(all_down.gateway, "down");
    }

    #[test]
    fn parse_uptime_and_number_edges() {
        assert_eq!(parse_uptime(Some(&Value::from(1))), Some(1.0));
        assert_eq!(parse_uptime(Some(&Value::from(0.5))), Some(50.0));
        assert_eq!(parse_uptime(Some(&Value::from(0.0))), Some(0.0));
        assert_eq!(
            parse_uptime(Some(&Value::String("1%".to_string()))),
            Some(1.0)
        );
        assert_eq!(
            parse_uptime(Some(&Value::String("100 %".to_string()))),
            Some(100.0)
        );
        assert_eq!(parse_uptime(Some(&Value::from(101))), None);
        assert_eq!(parse_uptime(Some(&Value::from(-1))), None);
        assert_eq!(
            parse_uptime(Some(&Value::String("NaN".to_string()))),
            None
        );
        assert_eq!(parse_uptime(Some(&Value::Bool(true))), None);
        assert_eq!(
            parse_float(Some(&Value::String(" 12,5 ".to_string()))),
            Some(12.5)
        );
        assert_eq!(parse_float(Some(&Value::String("inf".to_string()))), None);
        assert_eq!(parse_int(Some(&Value::from(3.9))), Some(3));
        assert_eq!(
            parse_state(Some(&Value::String("none".to_string()))),
            Some("up".to_string())
        );
    }

    #[test]
    fn usage_json_merges_speed_and_totals() {
        let payload = serde_json::json!({
            "models": {
                "qwen-max": {"tps_1h": 26.3, "requests_7d": 410486, "tokens_7d": 123},
                "ignored": {"tps_1h": 5.0},
                "empty": {}
            },
            "totals": {"tps_1h": 9.0, "success_1h": "66,3%"}
        });
        let mut report = report(&[("qwen-max", 98.0, "up"), ("kimi-k3", 90.0, "up")]);
        let usage = parse_usage_json(&payload);
        assert_eq!(usage.len(), 2);
        assert_eq!(usage["qwen-max"].tokens_7d, Some(123));
        merge_usage(&mut report, &usage, payload.get("totals"));
        assert_eq!(report.models["qwen-max"].tps, Some(26.3));
        assert_eq!(report.models["qwen-max"].requests_7d, Some(410486));
        assert_eq!(report.models["kimi-k3"].tps, None);
        assert_eq!(report.tps, Some(9.0));
        assert_eq!(report.success_1h, Some(66.3));

        let mut untouched = report.clone();
        untouched.tps = None;
        untouched.success_1h = None;
        merge_usage(&mut untouched, &UsageMap::new(), payload.get("totals"));
        assert_eq!(untouched.tps, None);
        assert_eq!(untouched.success_1h, None);
    }

    #[test]
    fn script_end_tag_with_attributes_is_stripped() {
        let text = "<script>var dead = 'qwen-max 0%';</script foo=\"bar\">\
            <p>qwen-max 99% operational</p>";
        let parsed = parse(text, &known(&["qwen-max"]));
        assert_eq!(parsed.models["qwen-max"].uptime, Some(99.0));
        assert_eq!(parsed.models["qwen-max"].state, "up");
    }

    #[test]
    fn all_systems_phrase_without_models() {
        let parsed = parse("All systems operational", &[]);
        assert_eq!(parsed.gateway, "up");
        assert!(parsed.models.is_empty());
        let unknown = parse("<div>no models here</div>", &[]);
        assert!(unknown.models.is_empty());
        assert_eq!(unknown.gateway, "unknown");
    }

    #[test]
    fn utf8_offsets_and_excerpt_truncation_do_not_panic() {
        let text = format!("{}qwen-max 99,5% работает", "новости ".repeat(30));
        let parsed = parse(&text, &known(&["qwen-max"]));
        assert_eq!(parsed.models["qwen-max"].uptime, Some(99.5));
        assert_eq!(parsed.models["qwen-max"].state, "up");

        assert_eq!(truncate_bytes("привет".to_string(), 3), "п");
        let payload = serde_json::json!({
            "ok": true,
            "raw_excerpt": "я".repeat(MAX_EXCERPT + 100),
            "models": {"m": {"state": "up", "raw": "я".repeat(350)}}
        });
        let report = StatusReport::from_value(&payload);
        assert_eq!(report.raw_excerpt.chars().count(), MAX_EXCERPT);
        assert_eq!(report.models["m"].raw.chars().count(), 300);
        assert_eq!(report.models["m"].uptime_1h, None);
    }

    #[test]
    fn short_status_and_status_line_include_speed_and_success() {
        let mut parsed = report(&[
            ("qwen-max", 98.0, "up"),
            ("kimi-k3", 10.0, "down"),
        ]);
        parsed.uptime = Some(99.5);
        parsed.tps = Some(12.25);
        parsed.success_1h = Some(66.3);
        parsed.fetched_at = at(19, 5).to_rfc3339();
        let short = short_status(Some(&parsed));
        assert!(short.contains("статус=работает"), "{short}");
        assert!(short.contains("uptime=99.5%"), "{short}");
        assert!(short.contains("tps=12.25"), "{short}");
        assert!(short.contains("недоступно=1"), "{short}");
        let line = status_line(Some(&parsed), at(19, 10));
        assert!(line.contains("скорость 12.25 t/s"), "{line}");
        assert!(line.contains("успешность 66.3%"), "{line}");
        assert!(line.contains("моделей 2"), "{line}");
        assert!(line.contains("доступно 1, недоступно 1"), "{line}");
        assert!(line.contains("обновлён 5 мин назад"), "{line}");
    }

    #[test]
    fn refresh_failure_keeps_previous_details() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = AppPaths::new(tmp.path().join("opencode.json"), tmp.path().join("cache"));
        paths.ensure_cache().unwrap();
        let mut successful = parse_status_json(
            &serde_json::json!({
                "overall": "up",
                "uptime": {"d24": 97.5},
                "updated": 42,
                "models": [{"id": "qwen-max", "state": "up", "uptime_24h": 97.5}]
            }),
            "",
            "",
        );
        successful.source = "api".to_string();
        successful.tps = Some(15.5);
        successful.success_1h = Some(88.8);
        let first = refresh_if_due_with(
            &paths,
            true,
            &known(&["qwen-max"]),
            at(19, 0),
            Duration::from_secs(1),
            |_, _| (Some(successful.clone()), String::new()),
        )
        .unwrap();
        assert!(first.ok);
        assert_eq!(first.fetched_at, at(19, 0).to_rfc3339_opts(chrono::SecondsFormat::Secs, true));

        let failed = refresh_if_due_with(
            &paths,
            true,
            &known(&["qwen-max"]),
            at(19, 10),
            Duration::from_secs(1),
            |_, _| (None, "сеть: timeout".to_string()),
        )
        .unwrap();
        assert!(!failed.ok);
        assert!(failed.error.contains("timeout"));
        assert_eq!(failed.gateway, "up");
        assert_eq!(failed.uptime, Some(97.5));
        assert_eq!(failed.models["qwen-max"].uptime, Some(97.5));
        assert_eq!(failed.source, "api");
        assert_eq!(failed.tps, Some(15.5));
        assert_eq!(failed.success_1h, Some(88.8));
        assert_eq!(failed.updated, Some(42));
        let loaded = load(&paths.status_cache()).unwrap();
        assert!(!loaded.ok);
        assert_eq!(loaded.tps, Some(15.5));
        assert_eq!(loaded.models["qwen-max"].uptime, Some(97.5));
    }

    #[test]
    fn api_url_uses_site_root() {
        static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = ENV_LOCK.lock().unwrap();
        let previous = std::env::var(ENV_URL).ok();
        std::env::set_var(ENV_URL, "https://example.test/status?x=1");
        assert_eq!(
            api_url(STATUS_JSON_PATH),
            "https://example.test/api/status.json"
        );
        assert_eq!(
            api_url(USAGE_JSON_PATH),
            "https://example.test/api/usage.json"
        );
        match previous {
            Some(value) => std::env::set_var(ENV_URL, value),
            None => std::env::remove_var(ENV_URL),
        }
        let previous_flag = std::env::var(ENV_FLAG).ok();
        std::env::set_var(ENV_FLAG, "1");
        assert!(network_allowed());
        std::env::set_var(ENV_FLAG, "0");
        assert!(!network_allowed());
        match previous_flag {
            Some(value) => std::env::set_var(ENV_FLAG, value),
            None => std::env::remove_var(ENV_FLAG),
        }
    }

    #[test]
    fn format_g_matches_python_style() {
        assert_eq!(format_g(0.0), "0");
        assert_eq!(format_g(99.95), "99.95");
        assert_eq!(format_g(12.25), "12.25");
        assert_eq!(format_g(100.0), "100");
        assert_eq!(format_g(123456.0), "123456");
    }
}
