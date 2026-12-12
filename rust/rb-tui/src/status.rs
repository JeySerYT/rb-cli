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
const MODEL_CONTAINERS: [&str; 10] = [
    "models",
    "model_status",
    "modelStatus",
    "items",
    "data",
    "results",
    "checks",
    "monitors",
    "components",
    "services",
];
const BLOCKLIST: [&str; 24] = [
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
];

/// Состояние одной модели. Строкой, как в Python-версии: неизвестные
/// состояния со страницы не должны ломать десериализацию кеша.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ModelStatus {
    #[serde(default, skip_serializing)]
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uptime: Option<f64>,
    #[serde(default = "unknown_state")]
    pub state: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub raw: String,
}

fn unknown_state() -> String {
    "unknown".to_string()
}

impl ModelStatus {
    fn new(model: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            uptime: None,
            state: unknown_state(),
            raw: String::new(),
        }
    }
}

/// Отчёт по странице статуса.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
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
}

impl StatusReport {
    pub fn new() -> Self {
        Self {
            gateway: unknown_state(),
            ..Self::default()
        }
    }

    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    pub fn from_json(text: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(text)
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

/// Разобрать процент: `99.5`, `"99,5%"`, `0.995` (доля от единицы).
pub fn parse_uptime(value: Option<&Value>) -> Option<f64> {
    let value = value?;
    if value.is_null() || value.is_boolean() {
        return None;
    }
    let number = if let Some(number) = value.as_f64() {
        number
    } else {
        let text = value.as_str()?.replace(',', ".");
        let re = Regex::new(r"\d+(?:\.\d+)?").ok()?;
        let found = re.find(&text)?;
        found.as_str().parse::<f64>().ok()?
    };
    let number = if number > 0.0 && number <= 1.0 {
        number * 100.0
    } else {
        number
    };
    if !(0.0..=100.0).contains(&number) {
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
) {
    if depth > 12 {
        return;
    }
    match node {
        Value::Array(items) => {
            for item in items {
                walk_json(item, lookup, found, info, depth + 1, allow_unknown);
            }
        }
        Value::Object(object) => {
            if depth <= 1 {
                for key in ["uptime", "availability"] {
                    if info.uptime.is_none() {
                        info.uptime = parse_uptime(object.get(key));
                    }
                }
                for key in ["status", "indicator", "state", "health"] {
                    if let Some(value) = object.get(key) {
                        if let Some(state) = parse_state(Some(value)) {
                            info.gateway = Some(state);
                        } else if depth == 0 {
                            if let Value::Object(inner) = value {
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
            }

            let attrs = object.get("attributes").and_then(Value::as_object);
            let candidate = first_value(object, &MODEL_KEYS)
                .and_then(Value::as_str)
                .or_else(|| attrs.and_then(|map| first_value(map, &MODEL_KEYS)).and_then(Value::as_str));
            let uptime = first_value(object, &UPTIME_KEYS)
                .and_then(|value| parse_uptime(Some(value)))
                .or_else(|| {
                    attrs.and_then(|map| first_value(map, &UPTIME_KEYS))
                        .and_then(|value| parse_uptime(Some(value)))
                });
            let state = first_value(object, &STATE_KEYS)
                .and_then(|value| parse_state(Some(value)))
                .or_else(|| {
                    attrs.and_then(|map| first_value(map, &STATE_KEYS))
                        .and_then(|value| parse_state(Some(value)))
                });
            if let Some(candidate) = candidate {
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
                        let inner_uptime = first_value(inner, &UPTIME_KEYS)
                            .and_then(|value| parse_uptime(Some(value)))
                            .or_else(|| {
                                inner
                                    .get("attributes")
                                    .and_then(Value::as_object)
                                    .and_then(|map| first_value(map, &UPTIME_KEYS))
                                    .and_then(|value| parse_uptime(Some(value)))
                            });
                        let inner_state = first_value(inner, &STATE_KEYS)
                            .and_then(|value| parse_state(Some(value)))
                            .or_else(|| {
                                inner
                                    .get("attributes")
                                    .and_then(Value::as_object)
                                    .and_then(|map| first_value(map, &STATE_KEYS))
                                    .and_then(|value| parse_state(Some(value)))
                            });
                        if inner_uptime.is_some() || inner_state.is_some() {
                            if let Some(mid) =
                                match_model(key, lookup, allow_unknown || is_container)
                            {
                                merge_model(
                                    found,
                                    &mid,
                                    inner_uptime,
                                    inner_state.as_deref(),
                                    key,
                                );
                            }
                        }
                        walk_json(
                            value,
                            lookup,
                            found,
                            info,
                            depth + 1,
                            allow_unknown || is_container,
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
    for pattern in [r"(?is)<script\b.*?</script>", r"(?is)<style\b.*?</style>"] {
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

fn percent_near(text: &str, start: usize, end: usize, limit: usize) -> Option<f64> {
    let window_start = start.saturating_sub(120);
    let window_end = text.len().min(end + 400).min(limit);
    if window_start >= window_end || !text.is_char_boundary(window_start) || !text.is_char_boundary(window_end) {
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

fn row_end(low: &str, end: usize, known: &[String], current: &str) -> usize {
    let mut limit = low.len();
    for other in known {
        if other == current {
            continue;
        }
        for variant in variants(other) {
            let needle = variant.to_lowercase();
            if needle.chars().count() < 3 {
                continue;
            }
            if let Some(found) = low.get(end..).and_then(|tail| tail.find(&needle)) {
                limit = limit.min(end + found);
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
    let plain = visible_text(text);
    let low = plain.to_lowercase();
    for mid in known {
        let mut positions = Vec::new();
        for variant in variants(mid) {
            let needle = variant.to_lowercase();
            if needle.chars().count() < 3 {
                continue;
            }
            let mut offset = 0;
            while let Some(found_at) = low.get(offset..).and_then(|tail| tail.find(&needle)) {
                let start = offset + found_at;
                positions.push((start, start + needle.len()));
                offset = start + 1;
                if positions.len() >= 40 {
                    break;
                }
            }
        }
        if positions.is_empty() {
            continue;
        }
        positions.truncate(20);
        let mut best_uptime: Option<f64> = None;
        let mut best_state: Option<&str> = None;
        for (start, end) in positions {
            let limit = row_end(&low, end, known, mid);
            let uptime = percent_near(&plain, start, end, limit);
            let state_start = start.saturating_sub(40);
            let state_end = plain.len().min(end + 300).min(limit);
            if state_start < state_end
                && plain.is_char_boundary(state_start)
                && plain.is_char_boundary(state_end)
            {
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
            for capture in re.captures_iter(&plain) {
                let Some(mid) = capture.get(1).map(|found| found.as_str()) else {
                    continue;
                };
                if !plausible_model(mid) {
                    continue;
                }
                let raw = capture.get(0).map(|found| found.as_str()).unwrap_or(mid);
                let uptime = capture
                    .get(2)
                    .and_then(|value| parse_uptime(Some(&Value::String(value.as_str().to_string()))));
                merge_model(found, mid, uptime, None, raw);
            }
        }
    }

    if info.uptime.is_none() {
        for keyword in ["uptime", "доступность", "availability"] {
            let mut offset = 0;
            while let Some(found_at) = low.get(offset..).and_then(|tail| tail.find(keyword)) {
                let start = offset + found_at;
                if let Some(value) = percent_near(&plain, start, start + keyword.len(), plain.len()) {
                    info.uptime = Some(value);
                    break;
                }
                offset = start + 1;
            }
            if info.uptime.is_some() {
                break;
            }
        }
    }

    if found.is_empty() {
        if let Some(state) = state_near(&plain) {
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
            walk_json(&data, &lookup, &mut found, &mut info, 0, false);
        }
        Err(_) => {
            for item in embedded_json(text) {
                parsed = true;
                walk_json(&item, &lookup, &mut found, &mut info, 0, false);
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
        fetched_at: String::new(),
        ok: parsed,
        error: String::new(),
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
    };
    if !parsed {
        report.error = "страница статуса пуста".to_string();
    }
    report
}

/// Скачать страницу: `(текст, ошибка)`, ошибка не бросается.
pub fn fetch(timeout: Duration) -> (Option<String>, String) {
    let target = url();
    if target.is_empty() {
        return (None, "адрес статуса не задан".to_string());
    }
    let headers = [(
        "Accept",
        "text/html,application/json;q=0.9,*/*;q=0.8",
    )];
    match http::get(&target, &headers, timeout) {
        Ok(mut text) => {
            if text.len() > MAX_BYTES {
                text.truncate(MAX_BYTES);
            }
            (Some(text), String::new())
        }
        Err(error) => {
            let message = match error.status {
                Some(code) => format!("HTTP {code}"),
                None => format!("сеть: {}", error.message),
            };
            (None, message)
        }
    }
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

/// Обновить кеш, если прошёл новый 10-минутный интервал.
pub fn refresh_if_due(
    paths: &AppPaths,
    force: bool,
    known: &[String],
    now: DateTime<Local>,
    timeout: Duration,
) -> Option<StatusReport> {
    if !enabled() {
        return None;
    }
    let current = load(&paths.status_cache());
    if !force && !due(current.as_ref(), now, INTERVAL) {
        return current;
    }
    let (text, error) = fetch(timeout);
    let moment = now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    if let Some(text) = text {
        let mut report = parse(&text, known);
        report.fetched_at = moment;
        report.ok = true;
        save(&paths.status_cache(), &report);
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
            ],
        );
        Some(report)
    } else {
        let previous = current;
        let mut report = StatusReport {
            fetched_at: moment,
            ok: false,
            error: error.clone(),
            ..StatusReport::new()
        };
        if let Some(previous) = previous {
            report.gateway = previous.gateway;
            report.uptime = previous.uptime;
            report.models = previous.models;
            report.raw_excerpt = previous.raw_excerpt;
        }
        save(&paths.status_cache(), &report);
        debug::warn(
            "status",
            "страница статуса недоступна",
            &[("error", &error)],
        );
        Some(report)
    }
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

pub fn short_status(report: Option<&StatusReport>) -> String {
    let Some(report) = report else {
        return "статус=нет данных".to_string();
    };
    if !report.ok {
        return "статус=нет связи".to_string();
    }
    let mut parts = vec![format!("статус={}", gateway_text(&report.gateway))];
    if let Some(uptime) = report.uptime {
        parts.push(format!("uptime={uptime}%"));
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
            line.push_str(&format!(", последний uptime {uptime}%"));
        }
        return line;
    }
    let mut parts = vec![format!("статус шлюза: {}", gateway_text(&report.gateway))];
    if let Some(uptime) = report.uptime {
        parts.push(format!("uptime {uptime}%"));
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
    let mut hide = Vec::new();
    for mid in candidates {
        if Some(&mid) == primary.as_ref() {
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
}
