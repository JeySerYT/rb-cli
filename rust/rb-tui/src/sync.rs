//! Синхронизация конфига с каталогом: состояние, пропавшие модели, откат.
//!
//! Порт `rb_tui/sync.py`. Пути передаются явно через [`AppPaths`], а время и
//! окружение для `auto_sync` можно задать через [`SyncOptions`]: так тесты не
//! зависят от домашнего кеша и не гоняются за системными часами.
//!
//! `apply_edits` и `_fix_model_refs` живут здесь же: в Rust-версии `config.rs`
//! и `refs.rs` пока знают только о нормализации имён и простой починке ссылок,
//! а синхронизации нужны комментарии, восстановление и принудительный выбор
//! основной/малой модели.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, Local, NaiveDate};
use regex::Regex;
use serde_json::{Map, Value};

use crate::app::AppPaths;
use crate::catalog::{CatalogMeta, CatalogSource};
use crate::config;
use crate::debug;
use crate::metrics;
use crate::probe::Row;
use crate::refs;
use crate::settings::Settings;
use crate::status::{self, HiddenEntry, HiddenState, Plan, StatusReport};
use crate::utils;

/// Каталог из IDE-кеша старше суток: верить ему нельзя.
pub const STALE_CACHE_HOURS: u64 = 24;

/// Сколько дней модель должна отсутствовать, чтобы её убрали из конфига.
pub const DEFAULT_PRUNE_DAYS: u64 = 3;

/// Причина по умолчанию в комментарии рядом со спрятанной моделью.
pub const DEFAULT_NOTE: &str = "нет в каталоге с";

/// Причина, с которой `hide_failed` комментирует неответившие модели.
pub const FAILED_NOTE: &str = "не отвечает с";

/// Причина скрытия модели по статусу шлюза.
pub const STATUS_NOTE: &str = "недоступна по статусу с";

/// Состояние каталога: дата, модели и владельцы из последней синхронизации.
#[derive(Clone, Debug, PartialEq)]
pub struct CatalogState {
    pub date: Option<String>,
    pub models: Option<Vec<String>>,
    pub owned: BTreeMap<String, String>,
}

/// Прочитать прошлый каталог: `(дата, модели)`. Битый файл не фатален.
pub fn load_prev_catalog(path: &Path) -> (Option<String>, Option<Vec<String>>) {
    let state = load_catalog_state(path);
    (state.date, state.models)
}

fn load_catalog_state(path: &Path) -> CatalogState {
    let mut state = CatalogState {
        date: None,
        models: None,
        owned: BTreeMap::new(),
    };
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return state,
        Err(error) => {
            debug::error(
                "sync",
                "не прочитал прошлый каталог",
                &[("error", &error.to_string())],
            );
            return state;
        }
    };
    let value: Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(error) => {
            debug::error(
                "sync",
                "не прочитал прошлый каталог",
                &[("error", &error.to_string())],
            );
            return state;
        }
    };
    state.date = value
        .get("date")
        .and_then(Value::as_str)
        .map(str::to_string);
    state.models = value.get("models").and_then(Value::as_array).map(|items| {
        items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_string))
            .collect()
    });
    state.owned = owned_from_value(value.get("owned"));
    state
}

fn owned_from_value(value: Option<&Value>) -> BTreeMap<String, String> {
    let mut owned = BTreeMap::new();
    let Some(object) = value.and_then(Value::as_object) else {
        return owned;
    };
    for (model, provider) in object {
        if let Some(provider) = provider.as_str() {
            owned.insert(model.clone(), provider.to_string());
        }
    }
    owned
}

/// Сохранить каталог: дата в локальном формате и модели. `owned` пишется,
/// только если он непустой, как в Python-версии.
pub fn save_catalog(
    path: &Path,
    models: &[String],
    owned: Option<&BTreeMap<String, String>>,
) -> io::Result<()> {
    let mut data = Map::new();
    data.insert(
        "date".to_string(),
        Value::String(Local::now().format("%d.%m.%Y %H:%M").to_string()),
    );
    data.insert(
        "models".to_string(),
        Value::Array(models.iter().cloned().map(Value::String).collect()),
    );
    if let Some(owned) = owned.filter(|owned| !owned.is_empty()) {
        data.insert(
            "owned".to_string(),
            Value::Object(
                owned
                    .iter()
                    .map(|(model, provider)| {
                        (model.clone(), Value::String(provider.clone()))
                    })
                    .collect(),
            ),
        );
    }
    let text = serde_json::to_string_pretty(&Value::Object(data))
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    utils::atomic_write(path, &text)
}

/// Кэш владельцев из последней синхронизации, без сети.
pub fn load_catalog_owned(path: &Path) -> BTreeMap<String, String> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return BTreeMap::new(),
        Err(error) => {
            debug::error(
                "sync",
                "не прочитал кэш владельцев",
                &[("error", &error.to_string())],
            );
            return BTreeMap::new();
        }
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(value) => owned_from_value(value.get("owned")),
        Err(error) => {
            debug::error(
                "sync",
                "не прочитал кэш владельцев",
                &[("error", &error.to_string())],
            );
            BTreeMap::new()
        }
    }
}

/// Счётчики пропавших моделей: `model -> {count, since}`.
pub type Missing = Map<String, Value>;

pub fn load_missing(path: &Path) -> Missing {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Missing::new(),
        Err(error) => {
            debug::error(
                "sync",
                "не прочитал missing.json",
                &[("error", &error.to_string())],
            );
            return Missing::new();
        }
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(map)) => map,
        Ok(_) => Missing::new(),
        Err(error) => {
            debug::error(
                "sync",
                "не прочитал missing.json",
                &[("error", &error.to_string())],
            );
            Missing::new()
        }
    }
}

pub fn save_missing(path: &Path, missing: &Missing) -> io::Result<()> {
    let text = serde_json::to_string_pretty(&Value::Object(missing.clone()))
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    utils::atomic_write(path, &text)
}

/// Строка в `auto-sync.log` и в stdout. Ошибку файла глотаем: событие всё
/// равно попадёт в отладочную папку.
pub fn log_auto(path: &Path, message: &str) {
    let line = format!(
        "{} {message}",
        Local::now().format("%Y-%m-%d %H:%M:%S")
    );
    let result = (|| -> io::Result<()> {
        let mut file = OpenOptions::new().create(true).append(true).open(path)?;
        writeln!(file, "{line}")
    })();
    if let Err(error) = result {
        debug::error(
            "sync",
            "не записал auto-sync.log",
            &[("error", &error.to_string())],
        );
    }
    println!("{line}");
}

/// Каталог из IDE-кеша старше суток: правки конфига пропускаем.
pub fn cache_is_stale(meta: Option<&CatalogMeta>) -> bool {
    match meta {
        Some(meta) if meta.source == CatalogSource::Ide => meta
            .age_seconds
            .map(|age| age > STALE_CACHE_HOURS * 3600)
            .unwrap_or(false),
        _ => false,
    }
}

/// Сколько дней держать пропавшую модель перед удалением из конфига.
pub fn prune_days() -> u64 {
    let raw = env::var("REFORMBOSS_PRUNE_AFTER_DAYS").unwrap_or_else(|_| "3".to_string());
    match raw.trim().parse::<i64>() {
        Ok(value) => value.max(1) as u64,
        Err(_) => DEFAULT_PRUNE_DAYS,
    }
}

/// Сколько дней модель числится пропавшей по полю `since`.
pub fn missing_days(item: &Value, today: NaiveDate) -> i64 {
    let Some(since) = item.get("since").and_then(Value::as_str) else {
        return 0;
    };
    match NaiveDate::parse_from_str(since, "%Y-%m-%d") {
        Ok(date) => (today - date).num_days(),
        Err(_) => 0,
    }
}

/// Модели, которые недавно падали: не добавлять их повторно каждый sync.
pub fn known_dead(paths: &AppPaths, models: &[String], days: i64) -> Vec<String> {
    let metrics = metrics::load_metrics(&paths.metrics_history());
    models
        .iter()
        .filter(|mid| metrics::recently_dead(&metrics, mid, days))
        .cloned()
        .collect()
}

/// Автовыбор лучшей модели включён? `REFORMBOSS_AUTO_MODEL=0/false/off/no/нет`
/// его выключает.
pub fn auto_model_enabled() -> bool {
    let value = env::var("REFORMBOSS_AUTO_MODEL")
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    !matches!(value.as_str(), "0" | "false" | "off" | "no" | "нет")
}

/// Выбрать `(основная, малая)` для конфига. С живым статусом решает picker,
/// без него остаются старые предпочтения по имени.
pub fn choose_refs(live: &[String], status: Option<&StatusReport>) -> (Option<String>, Option<String>) {
    if live.is_empty() {
        return (None, None);
    }
    if let Some(report) = status {
        if report.ok {
            let (primary, small) = picker::choose(live, Some(report));
            if let Some(primary) = primary {
                let small = small
                    .filter(|value| !value.is_empty())
                    .unwrap_or_else(|| primary.clone());
                return (Some(primary), Some(small));
            }
        }
    }
    match primary_model_fallback(live) {
        Some(primary) => (Some(primary.clone()), Some(primary)),
        None => (None, None),
    }
}

/// Запасной выбор основной модели без статуса: порядок предпочтений как в
/// `setup.primary_model`. В `refs::PRIMARY_PREFS` пока нет свежих снимков
/// DeepSeek, поэтому синхронизация держит полный список у себя.
pub fn primary_model_fallback(models: &[String]) -> Option<String> {
    let ids: Vec<&String> = models.iter().filter(|mid| !mid.is_empty()).collect();
    if ids.is_empty() {
        return None;
    }
    for wanted in [
        "deepseek-v4.1-flash-1017",
        "deepseek-v4.1-flash",
        "deepseek-v4-1-flash",
        "deepseek-v4-flash",
        "deepseek-v4-pro",
    ] {
        if ids.iter().any(|mid| mid.as_str() == wanted) {
            return Some(wanted.to_string());
        }
    }
    for needle in ["pro", "flash"] {
        if let Some(found) = ids
            .iter()
            .find(|mid| mid.to_lowercase().contains(needle))
        {
            return Some((*found).clone());
        }
    }
    ids.first().map(|mid| (*mid).clone())
}

/// Параметры одного прогона `auto_sync`. Обычно строятся из окружения,
/// тесты передают свои значения явно.
#[derive(Clone, Debug)]
pub struct SyncOptions {
    pub now: DateTime<Local>,
    pub prune_days: u64,
    pub legacy_runs: Option<String>,
    pub auto_model: bool,
    /// Предел скрытия по статусу в часах; `None` берёт значение из окружения.
    pub hide_after: Option<f64>,
}

impl SyncOptions {
    pub fn from_env(now: DateTime<Local>) -> Self {
        Self {
            now,
            prune_days: prune_days(),
            legacy_runs: env::var("REFORMBOSS_PRUNE_AFTER").ok(),
            auto_model: auto_model_enabled(),
            hide_after: None,
        }
    }
}

impl Default for SyncOptions {
    fn default() -> Self {
        Self::from_env(Local::now())
    }
}

fn comment_note_re() -> &'static Regex {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"\s*//\s*(?:нет в каталоге с|не отвечает с|спрятана по замерам с|недоступна по статусу с)\s+[^\n]*$",
        )
        .expect("шаблон примечания")
    })
}

fn brace_delta(text: &str) -> i64 {
    let mut depth = 0i64;
    let mut in_string = false;
    let mut escaped = false;
    for ch in text.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' && in_string {
            escaped = true;
            continue;
        }
        if ch == '"' {
            in_string = !in_string;
            continue;
        }
        if in_string {
            continue;
        }
        match ch {
            '{' => depth += 1,
            '}' => depth -= 1,
            _ => {}
        }
    }
    depth
}

fn line_bounds(bytes: &[u8], start: usize) -> (usize, usize) {
    let end = bytes[start..]
        .iter()
        .position(|&byte| byte == b'\n')
        .map(|offset| start + offset)
        .unwrap_or(bytes.len());
    (start, end)
}

fn skip_spaces_tabs(bytes: &[u8], mut i: usize, end: usize) -> usize {
    while i < end && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    i
}

fn matches_commented_line_start(line: &str, mid: &str) -> bool {
    let bytes = line.as_bytes();
    let end = bytes.len();
    let mut i = skip_spaces_tabs(bytes, 0, end);
    if i + 1 >= end || bytes[i] != b'/' || bytes[i + 1] != b'/' {
        return false;
    }
    i += 2;
    while i < end && (bytes[i] as char).is_ascii_whitespace() {
        i += 1;
    }
    if i >= end || bytes[i] != b'"' {
        return false;
    }
    i += 1;
    let mid_bytes = mid.as_bytes();
    if i + mid_bytes.len() > end || &bytes[i..i + mid_bytes.len()] != mid_bytes {
        return false;
    }
    i += mid_bytes.len();
    if i >= end || bytes[i] != b'"' {
        return false;
    }
    i += 1;
    while i < end && (bytes[i] as char).is_ascii_whitespace() {
        i += 1;
    }
    i < end && bytes[i] == b':'
}

/// Тело закомментированной строки после `//` и одного пробела.
fn commented_body(raw_line: &str) -> Option<String> {
    let bytes = raw_line.as_bytes();
    let end = bytes.len();
    let mut i = skip_spaces_tabs(bytes, 0, end);
    if i + 1 >= end || bytes[i] != b'/' || bytes[i + 1] != b'/' {
        return None;
    }
    i += 2;
    if i < end && bytes[i] == b' ' {
        i += 1;
    }
    let mut rest = &raw_line[i..];
    if let Some(stripped) = rest.strip_suffix('\n') {
        rest = stripped;
    }
    if let Some(stripped) = rest.strip_suffix('\r') {
        rest = stripped;
    }
    Some(rest.to_string())
}

/// Границы закомментированной записи `// "mid": ...` в блоке models.
fn commented_span(block: &str, mid: &str) -> Option<(usize, usize)> {
    let bytes = block.as_bytes();
    let mut pos = 0usize;
    let mut offset = None;
    while pos <= bytes.len() {
        if pos == bytes.len() {
            break;
        }
        let (start, end) = line_bounds(bytes, pos);
        if matches_commented_line_start(&block[start..end], mid) {
            offset = Some(start);
            break;
        }
        if end == bytes.len() {
            break;
        }
        pos = end + 1;
    }
    let offset = offset?;
    let mut cursor = offset;
    let mut depth = 0i64;
    let mut first = true;
    loop {
        if cursor >= bytes.len() {
            return None;
        }
        let (_, line_end) = line_bounds(bytes, cursor);
        let next = if line_end < bytes.len() {
            line_end + 1
        } else {
            bytes.len()
        };
        let raw_line = &block[cursor..next];
        let mut body = commented_body(raw_line)?;
        if first {
            body = comment_note_re().replace_all(&body, "").into_owned();
            first = false;
        }
        depth += brace_delta(&body);
        if depth <= 0 {
            return Some((offset, next));
        }
        if next >= bytes.len() {
            return None;
        }
        cursor = next;
    }
}

/// Начало и конец значения записи `"mid": ...` в блоке models.
fn entry_span(block: &str, mid: &str) -> Option<(usize, usize)> {
    let bytes = block.as_bytes();
    let mut line_start = 0usize;
    while line_start <= bytes.len() {
        if line_start == bytes.len() {
            break;
        }
        let (start, line_end) = line_bounds(bytes, line_start);
        let i = skip_spaces_tabs(bytes, start, line_end);
        if i < line_end && bytes[i] == b'"' {
            let after_quote = i + 1;
            let mid_end = after_quote + mid.len();
            if mid_end < line_end
                && &bytes[after_quote..mid_end] == mid.as_bytes()
                && bytes[mid_end] == b'"'
            {
                let j = skip_spaces_tabs(bytes, mid_end + 1, line_end);
                if j < line_end && bytes[j] == b':' {
                    let n = bytes.len();
                    let mut k = j + 1;
                    while k < n && matches!(bytes[k], b' ' | b'\t') {
                        k += 1;
                    }
                    if k < n && (bytes[k] == b'{' || bytes[k] == b'[') {
                        let end = config::scan_balanced(bytes, k)?;
                        return Some((start, end + 1));
                    }
                    let mut in_string = false;
                    while k < n {
                        let ch = bytes[k];
                        if ch == b'\\' && in_string {
                            k += 2;
                            continue;
                        }
                        if ch == b'"' {
                            in_string = !in_string;
                        }
                        if !in_string && (ch == b',' || ch == b'\n') {
                            break;
                        }
                        k += 1;
                    }
                    return Some((start, k));
                }
            }
        }
        if line_end == bytes.len() {
            break;
        }
        line_start = line_end + 1;
    }
    None
}

/// `(индекс запятой, индекс после перевода строки)` после значения записи.
fn entry_tail(block: &str, end: usize) -> (Option<usize>, usize) {
    let bytes = block.as_bytes();
    let n = bytes.len();
    let mut i = end;
    while i < n && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    let comma = if i < n && bytes[i] == b',' {
        let index = i;
        i += 1;
        Some(index)
    } else {
        None
    };
    while i < n && matches!(bytes[i], b' ' | b'\t' | b'\r') {
        i += 1;
    }
    if i < n && bytes[i] == b'\n' {
        i += 1;
    }
    (comma, i)
}

/// Переписать `model`/`small_model` с поддержкой малой модели и `force`.
///
/// `force=true` ставит выбранные модели даже поверх живых: так работает
/// автоматический выбор лучшей модели. Чужого провайдера не трогаем.
pub fn fix_model_refs_ext(
    text: &str,
    live: &HashSet<String>,
    primary: Option<&str>,
    small: Option<&str>,
    force: bool,
) -> String {
    let mut current = text.to_string();
    for key in ["model", "small_model"] {
        let target = if key == "model" {
            primary
        } else {
            small.filter(|value| !value.is_empty()).or(primary)
        };
        let Some(target) = target.filter(|value| !value.is_empty()) else {
            continue;
        };
        let Some((start, end)) = refs::member_value_span(&current, key) else {
            continue;
        };
        let Ok(Value::String(value)) = serde_json::from_str::<Value>(&current[start..end]) else {
            continue;
        };
        let (had_provider, model_id) = match value.split_once('/') {
            Some(("reformboss", model_id)) => (true, model_id),
            Some(_) => continue,
            None => (false, value.as_str()),
        };
        if !force && live.contains(model_id) {
            continue;
        }
        if model_id == target {
            continue;
        }
        let fixed = if had_provider {
            format!("reformboss/{target}")
        } else {
            target.to_string()
        };
        let replacement =
            serde_json::to_string(&fixed).unwrap_or_else(|_| format!("\"{fixed}\""));
        current.replace_range(start..end, &replacement);
    }
    current
}

/// Внешние ссылки, которые правка ставит в `model`/`small_model`.
#[derive(Clone, Debug, Default)]
pub struct Refs {
    pub live: Vec<String>,
    pub primary: String,
    pub small: Option<String>,
}

/// Аргументы построчной правки конфига.
#[derive(Clone, Debug, Default)]
pub struct Edits {
    pub adds: Vec<String>,
    pub comment_out: Vec<String>,
    pub deletes: Vec<String>,
    pub note_date: String,
    /// Причина в комментарии; пустая строка означает [`DEFAULT_NOTE`].
    pub note: String,
    pub refs: Option<Refs>,
    /// Причины по конкретным моделям: `mid -> (причина, дата)`.
    pub notes: BTreeMap<String, (String, String)>,
    pub restore: Vec<String>,
    pub force_refs: bool,
}

/// Правка конфига: добавить, закомментировать, удалить, вернуть и починить
/// ссылки. Возвращает `(успех, сообщение)`, как Python `config.apply_edits`.
pub fn apply_edits(paths: &AppPaths, settings: &Settings, edits: &Edits) -> (bool, String) {
    let mut raw = match config::read_raw(&paths.config) {
        Ok(raw) => raw,
        Err(error) => return (false, error.to_string()),
    };
    let mut refs_changed = false;
    if let Some(refs) = &edits.refs {
        let live: HashSet<String> = refs.live.iter().cloned().collect();
        let fixed = fix_model_refs_ext(
            &raw,
            &live,
            Some(&refs.primary),
            refs.small.as_deref(),
            edits.force_refs,
        );
        refs_changed = fixed != raw;
        raw = fixed;
    }
    let Some((open, close)) = config::find_models_span(&raw) else {
        return (
            false,
            "не нашёл блок models в конфиге".to_string(),
        );
    };
    let before = raw[..=open].to_string();
    let mut block = raw[open + 1..close].to_string();
    let after = raw[close..].to_string();
    let current = match config::load_config(&paths.config) {
        Ok(data) => data.models,
        Err(error) => return (false, error.to_string()),
    };
    let has_entries = !current.is_empty();
    let mut models_changed = false;
    let default_note = if edits.note.is_empty() {
        DEFAULT_NOTE
    } else {
        edits.note.as_str()
    };

    for mid in &edits.restore {
        if let Some((start, end)) = commented_span(&block, mid) {
            block.replace_range(start..end, "");
            models_changed = true;
        }
    }

    if !edits.adds.is_empty() {
        let ind = config::indent_of_entry(&raw, open);
        let mut lines = String::new();
        for (index, mid) in edits.adds.iter().enumerate() {
            let comma = if has_entries || index + 1 < edits.adds.len() {
                ","
            } else {
                ""
            };
            lines.push_str(&format!(
                "\n{ind}\"{mid}\": {{ \"name\": \"{}\" }}{comma}",
                utils::pretty_name(mid)
            ));
        }
        block = format!("{lines}{block}");
        models_changed = true;
    }

    for mid in &edits.comment_out {
        let Some((start, end)) = entry_span(&block, mid) else {
            continue;
        };
        if block[start..].trim_start().starts_with("//") {
            continue;
        }
        let (comma, _tail_end) = entry_tail(&block, end);
        let text = match comma {
            Some(index) => block[start..index].to_string(),
            None => block[start..end].to_string(),
        };
        let lines: Vec<&str> = text.trim_end().lines().collect();
        if lines.is_empty() {
            continue;
        }
        let ind_len = lines[0]
            .bytes()
            .take_while(|byte| *byte == b' ' || *byte == b'\t')
            .count();
        let ind = &lines[0][..ind_len];
        let (why, why_date) = edits
            .notes
            .get(mid)
            .map(|(why, date)| (why.as_str(), date.as_str()))
            .unwrap_or((default_note, edits.note_date.as_str()));
        let repl = lines
            .iter()
            .enumerate()
            .map(|(index, line)| {
                let base = format!("{ind}// {}", line.trim());
                if index == 0 {
                    format!("{base}  // {why} {why_date}")
                } else {
                    base
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let delta = repl.len() as isize - (end - start) as isize;
        block.replace_range(start..end, &repl);
        if let Some(index) = comma {
            let shifted = (index as isize + delta) as usize;
            block.replace_range(shifted..shifted + 1, "");
        }
        models_changed = true;
    }

    for mid in &edits.deletes {
        let Some((start, end)) = entry_span(&block, mid) else {
            continue;
        };
        let (_comma, tail_end) = entry_tail(&block, end);
        block.replace_range(start..tail_end, "");
        models_changed = true;
    }

    if models_changed
        && (!edits.comment_out.is_empty()
            || !edits.deletes.is_empty()
            || !edits.restore.is_empty())
    {
        if let Some((start, end, comma)) = last_active_line(&block) {
            let replacement = block[start..comma].to_string();
            block.replace_range(start..end, &replacement);
        }
    }

    if !(models_changed || refs_changed) {
        return (false, "нечего менять".to_string());
    }
    let new_raw = format!("{before}{block}{after}");
    if !utils::parse_ok(&new_raw) {
        return (
            false,
            "правка сломала JSON, откат (файл не тронут)".to_string(),
        );
    }
    let backup = match utils::backup_config(&paths.config, settings.backups_enabled) {
        Ok(backup) => backup,
        Err(error) => return (false, error.to_string()),
    };
    if backup.is_some() {
        let _ = utils::prune_backups(&paths.config, settings.backups_days, settings.backups_keep);
    }
    if let Err(error) = utils::atomic_write(&paths.config, &new_raw) {
        return (false, error.to_string());
    }
    let message = backup
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "бэкапы выключены".to_string());
    (true, message)
}

/// Последняя активная запись модели в блоке: `(начало, конец строки, запятая)`.
/// Если у последней записи нет запятой, возвращаем `None`: трогать более
/// ранние строки нельзя, иначе между соседними записями пропадёт разделитель.
fn last_active_line(block: &str) -> Option<(usize, usize, usize)> {
    let bytes = block.as_bytes();
    let mut last: Option<(usize, usize, usize)> = None;
    let mut pos = 0usize;
    while pos < bytes.len() {
        let (start, end) = line_bounds(bytes, pos);
        let i = skip_spaces_tabs(bytes, start, end);
        if i < end && bytes[i] == b'"' {
            let quote = i;
            let mut j = quote + 1;
            while j < end && bytes[j] != b'"' {
                j += 1;
            }
            if j > quote + 1 && j < end {
                let k = skip_spaces_tabs(bytes, j + 1, end);
                if k < end && bytes[k] == b':' {
                    let mut tail = end;
                    while tail > start && (bytes[tail - 1] as char).is_ascii_whitespace() {
                        tail -= 1;
                    }
                    last = Some((start, end, tail));
                }
            }
        }
        if end == bytes.len() {
            break;
        }
        pos = end + 1;
    }
    let (start, end, tail) = last?;
    if tail > start && bytes[tail - 1] == b',' {
        Some((start, end, tail - 1))
    } else {
        None
    }
}

/// Закомментировать новые модели, которые не ответили на пробе.
///
/// `results` - строки `probe_all`: `(model, status, ...)`. `SKIP`/`THROTTLE` не
/// трогаем: это лимит ключа, а не приговор модели. Возвращает
/// `(сколько скрыто, сообщение)`.
pub fn hide_failed(
    paths: &AppPaths,
    results: &[Row],
    candidates: &[String],
    note_date: Option<&str>,
) -> (usize, String) {
    let candidates: HashSet<&str> = candidates.iter().map(String::as_str).collect();
    let mut failed: BTreeSet<String> = BTreeSet::new();
    for row in results {
        if !candidates.contains(row.0.as_str()) {
            continue;
        }
        if row.1 == "ERR" || row.1 == "NO" {
            failed.insert(row.0.clone());
        }
    }
    if failed.is_empty() {
        return (0, "новых сбоев нет".to_string());
    }
    let date = note_date
        .map(str::to_string)
        .unwrap_or_else(|| Local::now().format("%d.%m.%Y").to_string());
    let failed_list: Vec<String> = failed.into_iter().collect();
    let edits = Edits {
        comment_out: failed_list.clone(),
        note_date: date,
        note: FAILED_NOTE.to_string(),
        ..Edits::default()
    };
    let settings = Settings::load(&paths.settings());
    let (ok, message) = apply_edits(paths, &settings, &edits);
    if !ok {
        if message == "нечего менять" {
            return (0, message);
        }
        log_auto(
            &paths.auto_log(),
            &format!("sync: не удалось скрыть сбойные модели: {message}"),
        );
        return (0, message);
    }
    log_auto(
        &paths.auto_log(),
        &format!(
            "sync: скрыто сбойных={}: {}",
            failed_list.len(),
            failed_list.join(", ")
        ),
    );
    (failed_list.len(), message)
}

fn hours_since(value: &str, now: DateTime<Local>) -> Option<f64> {
    let since = metrics::parse_ts(&Value::String(value.to_string()))?;
    Some(now.signed_duration_since(since).num_seconds() as f64 / 3600.0)
}

/// План по статусу с учётом `keep`: выбранные автоматически основная и
/// малая модели никогда не прячутся.
///
/// Копия `status::plan` из `status.rs`, где параметра `keep` пока нет. Когда
/// он появится в `status.rs`, эту функцию можно заменить вызовом `status::plan`.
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
    let after = status::hide_after_hours(hide_after);
    let live_set: HashSet<&str> = live.iter().map(String::as_str).collect();
    let cfg_set: HashSet<&str> = cfg_models.iter().map(String::as_str).collect();
    let known: HashSet<&str> = live_set.union(&cfg_set).copied().collect();
    let reported: HashSet<&str> = report.models.keys().map(String::as_str).collect();
    let stamp = now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);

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
        if status::is_down(info) {
            let entry = result
                .state
                .entry(mid.clone())
                .or_insert_with(|| HiddenEntry {
                    since: stamp.clone(),
                    hidden: false,
                    ..HiddenEntry::default()
                });
            entry.uptime = info.uptime;
            entry.state = info.state.clone();
            entry.seen = stamp.clone();
            if !cfg_set.contains(mid.as_str()) {
                result.skip.push(mid.clone());
                continue;
            }
            if entry.hidden {
                // Модель вернули руками: уважаем выбор и отсчитываем срок заново.
                entry.hidden = false;
                entry.since = stamp.clone();
            }
            if let Some(hours) = hours_since(&entry.since, now) {
                if hours >= after {
                    candidates.push(mid.clone());
                }
            }
        } else if status::is_up(info) {
            if let Some(entry) = result.state.remove(mid) {
                if entry.hidden && !cfg_set.contains(mid.as_str()) {
                    result.restore.push(mid.clone());
                }
            }
        }
    }

    let mut protected: HashSet<String> = keep.iter().cloned().collect();
    if let Some(primary) = primary_model_fallback(live) {
        protected.insert(primary);
    }
    let mut hide = Vec::new();
    for mid in candidates {
        if protected.contains(&mid) {
            continue;
        }
        if cfg_set.len().saturating_sub(hide.len()) <= 1 {
            // Последнюю активную модель не прячем: без неё конфиг пуст.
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

/// Выбор основной и малой модели по статусу шлюза.
///
/// Порт `rb_tui/picker.py`. Доступный [`ModelStatus`] пока знает только
/// `state` и `uptime`; скорость, задержку, часовой uptime и `probe_forbidden`
/// добавим сюда, когда они появятся в `status.rs`. Алгоритм уже учитывает
/// эти поля в [`Candidate`], поэтому расширение статуса не потребует
/// переписывать ранжирование.
pub mod picker {
    use std::collections::HashSet;

    use serde_json::{json, Value};

    use crate::status::{ModelStatus, StatusReport};

    pub const FAMILY: [(&str, f64); 11] = [
        ("deepseek", 52.0),
        ("claude", 42.0),
        ("gpt", 40.0),
        ("kimi", 36.0),
        ("qwen", 32.0),
        ("glm", 30.0),
        ("minimax", 24.0),
        ("gemini", 22.0),
        ("mimo", 18.0),
        ("fh", 12.0),
        ("ovh", 10.0),
    ];
    pub const DEEPSEEK_BONUS: f64 = 22.0;
    pub const CLASS_SMART: [&str; 7] = ["pro", "opus", "max", "ultra", "397b", "70b", "235b"];
    pub const CLASS_NORMAL: [&str; 10] = [
        "sonnet",
        "sol",
        "astra",
        "luna",
        "terra",
        "prime",
        "carbon",
        "hydrogen",
        "argon",
        "ember",
    ];
    pub const CLASS_FAST: [&str; 13] = [
        "flash",
        "fast",
        "highspeed",
        "turbo",
        "lite",
        "mini",
        "nano",
        "small",
        "9b",
        "27b",
        "30b",
        "26b",
        "24b",
    ];
    pub const SMALL_HINTS: [&str; 13] = CLASS_FAST;
    pub const SMART_HINTS: [&str; 7] = CLASS_SMART;
    pub const SNAPSHOT_BONUS: f64 = 8.0;
    pub const UP_BONUS: f64 = 45.0;
    pub const DEGRADED_PENALTY: f64 = -40.0;
    pub const UNKNOWN_REPORTED_PENALTY: f64 = -10.0;
    pub const UNKNOWN_UNREPORTED_PENALTY: f64 = -28.0;
    pub const TPS_WEIGHT: f64 = 0.6;
    pub const TPS_CAP: f64 = 60.0;
    pub const UPTIME_WEIGHT: f64 = 0.25;
    pub const LATENCY_BONUS: f64 = 20.0;
    pub const LATENCY_MS_PER_POINT: f64 = 1000.0;

    /// Одна модель с очками и объяснением выбора.
    #[derive(Clone, Debug, Default, PartialEq)]
    pub struct Candidate {
        pub model: String,
        pub score: f64,
        pub quality: f64,
        pub state: String,
        pub uptime: Option<f64>,
        pub tps: Option<f64>,
        pub latency_ms: Option<i64>,
        pub probe_forbidden: bool,
        pub reason: String,
    }

    impl Candidate {
        pub fn to_dict(&self) -> Value {
            let mut data = serde_json::Map::new();
            data.insert("model".to_string(), Value::String(self.model.clone()));
            data.insert(
                "score".to_string(),
                json!((self.score * 10.0).round() / 10.0),
            );
            data.insert("state".to_string(), Value::String(self.state.clone()));
            if let Some(value) = self.uptime {
                data.insert("uptime".to_string(), json!(value));
            }
            if let Some(value) = self.tps {
                data.insert("tps".to_string(), json!(value));
            }
            if let Some(value) = self.latency_ms {
                data.insert("latency_ms".to_string(), json!(value));
            }
            if !self.reason.is_empty() {
                data.insert("reason".to_string(), Value::String(self.reason.clone()));
            }
            Value::Object(data)
        }
    }

    fn norm(mid: &str) -> String {
        mid.to_lowercase().replace('_', "-")
    }

    pub fn family(mid: &str) -> (&'static str, f64) {
        let low = norm(mid);
        for (needle, bonus) in FAMILY {
            if low.contains(needle) {
                return (needle, bonus);
            }
        }
        ("", 6.0)
    }

    pub fn class_bonus(mid: &str) -> f64 {
        let low = norm(mid);
        if CLASS_SMART.iter().any(|hint| low.contains(hint)) {
            return 30.0;
        }
        if CLASS_FAST.iter().any(|hint| low.contains(hint)) {
            return 8.0;
        }
        if CLASS_NORMAL.iter().any(|hint| low.contains(hint)) {
            return 22.0;
        }
        16.0
    }

    pub fn quality(mid: &str) -> f64 {
        let (_, family_bonus) = family(mid);
        let mut value = family_bonus;
        let low = norm(mid);
        if low.contains("deepseek") {
            value += DEEPSEEK_BONUS;
        }
        value += class_bonus(mid);
        if low.contains("1017") {
            value += SNAPSHOT_BONUS;
        }
        value
    }

    fn info_for<'a>(report: Option<&'a StatusReport>, mid: &str) -> Option<&'a ModelStatus> {
        report.and_then(|report| report.models.get(mid))
    }

    /// Кандидат из известных полей статуса. Недостающие метрики (tps,
    /// latency_ms, uptime_1h, probe_forbidden) считаются отсутствующими.
    pub fn candidate(mid: &str, report: Option<&StatusReport>) -> Candidate {
        let info = info_for(report, mid);
        let state = info
            .map(|item| item.state.as_str())
            .filter(|value| !value.is_empty())
            .unwrap_or("unknown")
            .to_string();
        let uptime = info.and_then(|item| item.uptime);
        let quality = quality(mid);
        let mut score = quality;
        let reason: String;

        if info.is_none() {
            score += UNKNOWN_UNREPORTED_PENALTY;
            reason = "нет статуса".to_string();
        } else if state == "forbidden" {
            return Candidate {
                model: mid.to_string(),
                score: -1.0,
                quality,
                state: "forbidden".to_string(),
                uptime,
                tps: None,
                latency_ms: None,
                probe_forbidden: true,
                reason: "проба запрещена".to_string(),
            };
        } else if state == "up" {
            score += UP_BONUS;
            reason = "тест прошёл".to_string();
        } else if state == "degraded" {
            score += DEGRADED_PENALTY;
            reason = "деградация".to_string();
        } else if state == "down" {
            reason = "недоступна".to_string();
        } else if uptime.map(|value| value >= 90.0).unwrap_or(false) {
            score += UP_BONUS * 0.5;
            reason = "тесты идут".to_string();
        } else {
            score += UNKNOWN_REPORTED_PENALTY;
            reason = "статус неясен".to_string();
        }

        if let Some(uptime) = uptime {
            score += uptime.clamp(0.0, 100.0) * UPTIME_WEIGHT;
        }
        Candidate {
            model: mid.to_string(),
            score,
            quality,
            state,
            uptime,
            tps: None,
            latency_ms: None,
            probe_forbidden: false,
            reason,
        }
    }

    fn sort_rows(rows: &mut [Candidate]) {
        rows.sort_by(|left, right| {
            right
                .score
                .partial_cmp(&left.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| left.model.cmp(&right.model))
        });
    }

    pub fn rank(models: &[String], report: Option<&StatusReport>, include_down: bool) -> Vec<Candidate> {
        let mut rows = Vec::new();
        for mid in models {
            if mid.is_empty() {
                continue;
            }
            let row = candidate(mid, report);
            if row.probe_forbidden || row.state == "forbidden" {
                continue;
            }
            if row.state == "down" && !include_down {
                continue;
            }
            rows.push(row);
        }
        sort_rows(&mut rows);
        rows
    }

    fn small_candidate(mid: &str, report: Option<&StatusReport>) -> Candidate {
        let base = candidate(mid, report);
        if base.state == "down" || base.state == "forbidden" {
            return base;
        }
        let low = norm(mid);
        let mut score = 0.0;
        if SMALL_HINTS.iter().any(|hint| low.contains(hint)) {
            score += 30.0;
        }
        if low.contains("deepseek") {
            score += 18.0;
        }
        if SMART_HINTS.iter().any(|hint| low.contains(hint)) {
            score -= 25.0;
        }
        let tps = base.tps.unwrap_or(0.0);
        score += tps.min(TPS_CAP) * 2.0;
        if let Some(uptime) = base.uptime {
            score += uptime * 0.3;
        }
        match base.state.as_str() {
            "up" => score += 20.0,
            "degraded" => score -= 20.0,
            _ => {}
        }
        score += base.quality * 0.2;
        Candidate {
            score,
            ..base
        }
    }

    fn normalize_pin(value: Option<&str>) -> Option<String> {
        let value = value?.trim();
        let value = match value.split_once('/') {
            Some((_, rest)) => rest,
            None => value,
        };
        if value.is_empty() {
            None
        } else {
            Some(value.to_string())
        }
    }

    fn pinned(name: &str) -> Option<String> {
        let raw = std::env::var(name).ok();
        normalize_pin(raw.as_deref())
    }

    fn pinned_usable(mid: &str, report: Option<&StatusReport>) -> bool {
        let Some(info) = info_for(report, mid) else {
            return true;
        };
        if matches!(info.state.as_str(), "down" | "forbidden") {
            return false;
        }
        info.uptime.map(|uptime| uptime >= 50.0).unwrap_or(true)
    }

    /// Вернуть `(основная, малая)` с явными фиксациями из окружения.
    pub fn choose(models: &[String], report: Option<&StatusReport>) -> (Option<String>, Option<String>) {
        let primary_pin = pinned("REFORMBOSS_MODEL");
        let small_pin = pinned("REFORMBOSS_SMALL_MODEL");
        choose_with_pins(models, report, primary_pin.as_deref(), small_pin.as_deref())
    }

    /// Вариант [`choose`] без чтения окружения: фиксации передаются явно.
    pub fn choose_with_pins(
        models: &[String],
        report: Option<&StatusReport>,
        primary_pin: Option<&str>,
        small_pin: Option<&str>,
    ) -> (Option<String>, Option<String>) {
        let ids: Vec<&String> = models.iter().filter(|mid| !mid.is_empty()).collect();
        if ids.is_empty() {
            return (None, None);
        }
        let names: Vec<String> = ids.iter().map(|mid| (*mid).clone()).collect();
        let rows = rank(&names, report, false);
        if rows.is_empty() {
            return (None, None);
        }
        let id_set: HashSet<&str> = ids.iter().map(|mid| mid.as_str()).collect();
        let primary_pin = normalize_pin(primary_pin);
        let primary = match primary_pin {
            Some(pinned) if id_set.contains(pinned.as_str()) && pinned_usable(&pinned, report) => {
                pinned
            }
            _ => rows[0].model.clone(),
        };
        if primary.is_empty() {
            return (None, None);
        }
        let small_pin = normalize_pin(small_pin);
        let small = match small_pin {
            Some(pinned) if id_set.contains(pinned.as_str()) && pinned_usable(&pinned, report) => {
                pinned
            }
            _ => {
                let mut small_rows: Vec<Candidate> = names
                    .iter()
                    .map(|mid| small_candidate(mid, report))
                    .filter(|row| row.state != "down" && row.state != "forbidden")
                    .collect();
                sort_rows(&mut small_rows);
                small_rows
                    .first()
                    .map(|row| row.model.clone())
                    .unwrap_or_else(|| primary.clone())
            }
        };
        (Some(primary), Some(small))
    }

    /// Строки для `rb-tui models`: место, модель, статус, tps и очки.
    pub fn explain(
        models: &[String],
        report: Option<&StatusReport>,
        limit: usize,
        include_down: bool,
    ) -> Vec<String> {
        let rows = rank(models, report, include_down);
        let limit = limit.max(1);
        let mut lines = Vec::new();
        for (index, row) in rows.iter().take(limit).enumerate() {
            let mut bits = vec![
                format!("{:>2}.", index + 1),
                format!("{:<32}", row.model),
                format!("{:<9}", row.state),
            ];
            if let Some(uptime) = row.uptime {
                bits.push(format!("uptime {:5.1}%", uptime));
            }
            if let Some(tps) = row.tps {
                bits.push(format!("{:5.1} t/s", tps));
            }
            if let Some(latency) = row.latency_ms {
                bits.push(format!("{:5.1} с", latency as f64 / 1000.0));
            }
            bits.push(format!("очки {:5.1}", row.score));
            if !row.reason.is_empty() {
                bits.push(row.reason.clone());
            }
            lines.push(bits.join("  "));
        }
        lines
    }
}

fn int_field(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value.trunc() as i64)),
        Value::String(text) => text
            .trim()
            .parse::<i64>()
            .ok()
            .or_else(|| text.trim().parse::<f64>().ok().map(|value| value.trunc() as i64)),
        _ => None,
    }
}

/// Привести конфиг к каталогу с настройками из окружения.
///
/// Статус обновляется не чаще раза в 10 минут; ошибка страницы не мешает
/// каталогу. Возвращает `true`, если правки не сорвались: решение об
/// остановке принимает вызывающий код.
pub fn auto_sync(
    paths: &AppPaths,
    new: &[String],
    gone: &[String],
    live: &[String],
    source_meta: Option<&CatalogMeta>,
) -> bool {
    let options = SyncOptions::default();
    let new_set: HashSet<&str> = new.iter().map(String::as_str).collect();
    let mut known: Vec<String> = live
        .iter()
        .filter(|mid| !new_set.contains(mid.as_str()))
        .cloned()
        .collect();
    known.extend(gone.iter().cloned());
    known.extend(live.iter().cloned());
    let status = status::refresh_if_due(
        paths,
        false,
        &known,
        options.now,
        Duration::from_secs(status::TIMEOUT_SECONDS),
    );
    auto_sync_with(
        paths,
        new,
        gone,
        live,
        source_meta,
        status.as_ref(),
        &options,
    )
}

/// Вариант [`auto_sync`] с готовым отчётом статуса и параметрами прогона.
///
/// Нужен тестам и вызывающему коду, который уже обновил статус: сеть и
/// системные часы остаются снаружи.
pub fn auto_sync_with(
    paths: &AppPaths,
    new: &[String],
    gone: &[String],
    live: &[String],
    source_meta: Option<&CatalogMeta>,
    status: Option<&StatusReport>,
    options: &SyncOptions,
) -> bool {
    let prune_limit = options.prune_days;
    let legacy_runs = options
        .legacy_runs
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());

    if cache_is_stale(source_meta) {
        let hours = source_meta
            .and_then(|meta| meta.age_seconds)
            .unwrap_or(0)
            / 3600;
        log_auto(
            &paths.auto_log(),
            &format!(
                "sync: IDE-кеш устарел ({hours} ч), правки пропущены (каталог={})",
                live.len()
            ),
        );
        return true;
    }

    let current_set: HashSet<&str> = new.iter().map(String::as_str).collect();
    let mut cfg_models: Vec<String> = live
        .iter()
        .filter(|mid| !current_set.contains(mid.as_str()))
        .cloned()
        .collect();
    cfg_models.extend(gone.iter().cloned());

    if let Some(report) = status {
        log_auto(
            &paths.auto_log(),
            &format!("status: {}", status::short_status(Some(report))),
        );
    }

    let has_up = status
        .filter(|report| report.ok)
        .map(|report| report.models.values().any(status::is_up))
        .unwrap_or(false);
    let auto_model = options.auto_model && has_up;
    let (mut primary, mut small) = choose_refs(live, if auto_model { status } else { None });

    let mut status_plan = Plan::default();
    if let Some(report) = status {
        let keep: Vec<String> = [primary.clone(), small.clone()]
            .into_iter()
            .flatten()
            .collect();
        let state = status::load_hidden(&paths.status_hidden());
        status_plan = plan_with_keep(
            Some(report),
            live,
            &cfg_models,
            state,
            options.now,
            options.hide_after,
            &keep,
        );
    }

    let status_skip: BTreeSet<String> = status_plan.skip.iter().cloned().collect();
    let mut new_models: Vec<String> = new.to_vec();
    if !status_skip.is_empty() {
        new_models.retain(|mid| !status_skip.contains(mid));
        let listed: Vec<String> = status_skip.iter().cloned().collect();
        log_auto(
            &paths.auto_log(),
            &format!(
                "status: недоступны, не добавляю={}: {}",
                listed.len(),
                listed.join(", ")
            ),
        );
    }
    let to_hide = status_plan.hide.clone();
    let to_restore = status_plan.restore.clone();

    let skip_dead: BTreeSet<String> = known_dead(paths, &new_models, 7).into_iter().collect();
    if !skip_dead.is_empty() {
        new_models.retain(|mid| !skip_dead.contains(mid));
        let listed: Vec<String> = skip_dead.iter().cloned().collect();
        log_auto(
            &paths.auto_log(),
            &format!(
                "sync: пропущено недавно мёртвых={}: {}",
                listed.len(),
                listed.join(", ")
            ),
        );
    }

    let mut missing = load_missing(&paths.missing());
    let today_date = options.now.date_naive();
    let today = today_date.format("%Y-%m-%d").to_string();
    for mid in live {
        missing.remove(mid);
    }
    for mid in gone {
        match missing.get_mut(mid) {
            Some(Value::Object(item)) => {
                let next = int_field(item.get("count")).unwrap_or(0) + 1;
                item.insert("count".to_string(), Value::from(next));
                if !item.contains_key("since") {
                    item.insert("since".to_string(), Value::String(today.clone()));
                }
            }
            _ => {
                let mut item = Map::new();
                item.insert("count".to_string(), Value::from(1));
                item.insert("since".to_string(), Value::String(today.clone()));
                missing.insert(mid.clone(), Value::Object(item));
            }
        }
    }
    let known: HashSet<String> = live.iter().chain(gone.iter()).cloned().collect();
    missing.retain(|mid, _| known.contains(mid));

    let mut to_prune = Vec::new();
    for (mid, item) in missing.iter() {
        let Some(object) = item.as_object() else {
            continue;
        };
        if missing_days(item, today_date) >= prune_limit as i64 {
            to_prune.push(mid.clone());
            continue;
        }
        if let Some(raw) = legacy_runs {
            match raw.parse::<i64>() {
                Ok(limit) => {
                    let count = int_field(object.get("count")).unwrap_or(0);
                    if count >= limit.max(1) {
                        to_prune.push(mid.clone());
                    }
                }
                Err(error) => {
                    let message = error.to_string();
                    debug::warn(
                        "sync",
                        "нечитаемый счётчик запусков модели",
                        &[("model", mid.as_str()), ("error", &message)],
                    );
                }
            }
        }
    }

    let blocked: HashSet<&str> = to_hide
        .iter()
        .chain(status_skip.iter())
        .chain(skip_dead.iter())
        .map(String::as_str)
        .collect();
    let active: Vec<String> = live
        .iter()
        .filter(|mid| !blocked.contains(mid.as_str()))
        .cloned()
        .collect();
    let mut refs_edit = None;
    let mut force_refs = false;
    let mut stale_refs = false;
    if !active.is_empty() {
        if auto_model {
            let (chosen_primary, chosen_small) = choose_refs(&active, status);
            primary = chosen_primary;
            small = chosen_small;
            force_refs = true;
        } else if !matches!(&primary, Some(value) if active.contains(value)) {
            let (chosen_primary, chosen_small) = choose_refs(&active, None);
            primary = chosen_primary;
            small = chosen_small;
        }
        if let Some(primary_now) = primary.as_deref() {
            let small_now = small
                .as_deref()
                .filter(|value| !value.is_empty())
                .unwrap_or(primary_now);
            refs_edit = Some(Refs {
                live: active.clone(),
                primary: primary_now.to_string(),
                small: Some(small_now.to_string()),
            });
            match config::read_raw(&paths.config) {
                Ok(current) => {
                    let live_set: HashSet<String> = active.iter().cloned().collect();
                    let fixed = fix_model_refs_ext(
                        &current,
                        &live_set,
                        Some(primary_now),
                        Some(small_now),
                        force_refs,
                    );
                    stale_refs = fixed != current;
                }
                Err(error) => {
                    let message = error.to_string();
                    debug::warn(
                        "sync",
                        "не прочитал конфиг для сверки model",
                        &[("error", &message)],
                    );
                }
            }
        }
    }

    if new_models.is_empty()
        && to_prune.is_empty()
        && !stale_refs
        && to_hide.is_empty()
        && to_restore.is_empty()
    {
        if let Err(error) = save_missing(&paths.missing(), &missing) {
            let message = error.to_string();
            debug::error(
                "sync",
                "не записал missing.json",
                &[("error", &message)],
            );
        }
        status::save_hidden(&paths.status_hidden(), &status_plan.state);
        auto_cleanup(paths, None, None);
        let tail = if gone.is_empty() {
            String::new()
        } else {
            format!(", пропало={} (ждут {prune_limit} дн)", gone.len())
        };
        let model_note = primary
            .as_ref()
            .map(|value| format!(", model={value}"))
            .unwrap_or_default();
        log_auto(
            &paths.auto_log(),
            &format!(
                "sync: каталог={}, новых нет{tail}{model_note}",
                live.len()
            ),
        );
        return true;
    }

    let date = options.now.format("%d.%m.%Y").to_string();
    let notes: BTreeMap<String, (String, String)> = to_hide
        .iter()
        .map(|mid| (mid.clone(), (STATUS_NOTE.to_string(), date.clone())))
        .collect();
    let mut comment_out = to_prune.clone();
    comment_out.extend(to_hide.iter().cloned());
    let edits = Edits {
        adds: new_models.clone(),
        comment_out,
        deletes: Vec::new(),
        note_date: date,
        note: String::new(),
        refs: refs_edit,
        notes,
        restore: to_restore.clone(),
        force_refs,
    };
    let settings = Settings::load(&paths.settings());
    let (ok, message) = apply_edits(paths, &settings, &edits);
    if ok {
        for mid in &to_prune {
            missing.remove(mid);
        }
        if let Err(error) = save_missing(&paths.missing(), &missing) {
            let message = error.to_string();
            debug::error(
                "sync",
                "не записал missing.json",
                &[("error", &message)],
            );
        }
        status::save_hidden(&paths.status_hidden(), &status_plan.state);
        let mut parts = vec![
            format!("каталог={}", live.len()),
            format!("добавлено={}", new_models.len()),
        ];
        if let Some(value) = primary.as_ref() {
            parts.push(format!("model={value}"));
        }
        if let Some(value) = small.as_deref().filter(|value| !value.is_empty()) {
            if Some(value) != primary.as_deref() {
                parts.push(format!("small_model={value}"));
            }
        }
        if !gone.is_empty() {
            parts.push(format!("пропало={}", gone.len()));
        }
        if !to_prune.is_empty() {
            parts.push(format!("закомментировано={}", to_prune.len()));
        }
        if !to_hide.is_empty() {
            parts.push(format!("скрыто по статусу={}", to_hide.len()));
        }
        parts.push(format!("бэкап={message}"));
        log_auto(&paths.auto_log(), &format!("sync: {}", parts.join(", ")));
        if !to_prune.is_empty() {
            log_auto(
                &paths.auto_log(),
                &format!("  - {}", to_prune.join(", ")),
            );
        }
        if !to_hide.is_empty() {
            log_auto(
                &paths.auto_log(),
                &format!("  - по статусу: {}", to_hide.join(", ")),
            );
        }
        if !to_restore.is_empty() {
            log_auto(
                &paths.auto_log(),
                &format!("status: вернул в конфиг={}", to_restore.join(", ")),
            );
        }
        true
    } else {
        log_auto(
            &paths.auto_log(),
            &format!("sync: ошибка правки: {message}"),
        );
        debug::error(
            "sync",
            "не удалось поправить конфиг",
            &[
                ("detail", &message),
                ("add", &new_models.len().to_string()),
                ("prune", &to_prune.len().to_string()),
                ("hide", &to_hide.len().to_string()),
                ("restore", &to_restore.len().to_string()),
            ],
        );
        false
    }
}

/// Откатиться к последнему валидному бэкапу, если конфиг сломан.
pub fn auto_rollback(paths: &AppPaths) -> (bool, String) {
    let directory = match paths.config.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => Path::new(".").to_path_buf(),
    };
    let prefix = utils::backup_prefix(&paths.config);
    let mut names: Vec<String> = match fs::read_dir(&directory) {
        Ok(entries) => entries
            .filter_map(|entry| entry.ok())
            .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
            .filter(|name| name.starts_with(&prefix))
            .collect(),
        Err(_) => Vec::new(),
    };
    names.sort();
    names.reverse();
    for name in names {
        let backup = directory.join(&name);
        let raw = match fs::read_to_string(&backup) {
            Ok(raw) => raw,
            Err(error) => {
                let message = error.to_string();
                debug::warn(
                    "sync",
                    "бэкап не читается, пробую следующий",
                    &[("backup", &name), ("error", &message)],
                );
                continue;
            }
        };
        if !utils::parse_ok(&raw) {
            continue;
        }
        let settings = Settings::load(&paths.settings());
        match utils::backup_config(&paths.config, settings.backups_enabled) {
            Ok(Some(_)) => {
                let _ = utils::prune_backups(
                    &paths.config,
                    settings.backups_days,
                    settings.backups_keep,
                );
            }
            Ok(None) => {}
            Err(error) => {
                let message = error.to_string();
                debug::warn(
                    "sync",
                    "не удалось сохранить сломанный конфиг перед откатом",
                    &[("error", &message)],
                );
            }
        }
        if let Err(error) = utils::atomic_copy(&backup, &paths.config) {
            let message = error.to_string();
            debug::error(
                "sync",
                "не удалось восстановить бэкап",
                &[("backup", &name), ("error", &message)],
            );
            return (false, message);
        }
        log_auto(&paths.auto_log(), &format!("rollback: восстановлен {name}"));
        return (true, name);
    }
    (false, "нет валидных бэкапов".to_string())
}

/// Автоочистка бэкапов: возраст и количество из настроек rb-tui.
pub fn auto_cleanup(paths: &AppPaths, days: Option<u64>, keep: Option<u64>) -> usize {
    let settings = Settings::load(&paths.settings());
    let days = days.unwrap_or(settings.backups_days);
    let keep = keep.unwrap_or(settings.backups_keep);
    let pruned = utils::prune_backups(&paths.config, days, keep).unwrap_or(0);
    if pruned > 0 {
        log_auto(
            &paths.auto_log(),
            &format!("cleanup: удалено {pruned} бэкапов (макс. {keep}, возраст {days} дн)"),
        );
    }
    pruned
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};
    use serde_json::json;

    use crate::catalog::CatalogMeta;
    use crate::status::{HiddenEntry, ModelStatus, StatusReport};

    const BASE_CONFIG: &str = r#"{
  // чужой провайдер не трогаем
  "providers": {
    "other": {
      "models": {
        "wrong-model": { "name": "Wrong" }
      }
    },
    "reformboss": {
      "models": {
        "deepseek-v4-1-flash": { "name": "DeepSeek V4.1 Flash" },
        "qwen-max": { "name": "Qwen Max" }
      }
    }
  },
  "model": "reformboss/qwen-max"
}
"#;

    const ALIVE_GONE_CONFIG: &str = r#"{
  "providers": {
    "reformboss": {
      "models": {
        "alive": { "name": "Alive" },
        "gone": { "name": "Gone" }
      }
    }
  },
  "model": "reformboss/alive"
}
"#;

    fn setup(config_text: &str) -> (tempfile::TempDir, AppPaths) {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tmp.path().join("cache");
        fs::create_dir_all(&cache).unwrap();
        let config = tmp.path().join("opencode.json");
        fs::write(&config, config_text).unwrap();
        (tmp, AppPaths::new(config, cache))
    }

    fn at_noon() -> DateTime<Local> {
        Local
            .with_ymd_and_hms(2026, 12, 24, 12, 0, 0)
            .single()
            .unwrap()
    }

    fn options() -> SyncOptions {
        SyncOptions {
            now: at_noon(),
            prune_days: 3,
            legacy_runs: None,
            auto_model: true,
            hide_after: None,
        }
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    fn report(models: &[(&str, f64, &str)], gateway: &str, ok: bool) -> StatusReport {
        StatusReport {
            ok,
            gateway: gateway.to_string(),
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

    fn settings_for(paths: &AppPaths) -> Settings {
        Settings::load(&paths.settings())
    }

    fn log_text(paths: &AppPaths) -> String {
        fs::read_to_string(paths.auto_log()).unwrap_or_default()
    }

    fn backup_count(directory: &Path, config: &Path) -> usize {
        let prefix = utils::backup_prefix(config);
        fs::read_dir(directory)
            .map(|entries| {
                entries
                    .filter_map(|entry| entry.ok())
                    .filter(|entry| {
                        entry
                            .file_name()
                            .to_str()
                            .map(|name| name.starts_with(&prefix))
                            .unwrap_or(false)
                    })
                    .count()
            })
            .unwrap_or(0)
    }

    #[test]
    fn catalog_roundtrip_keeps_owners() {
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().join("catalog-state.json");
        let mut owned = BTreeMap::new();
        owned.insert("a".to_string(), "deepseek".to_string());
        save_catalog(&state, &strings(&["a", "b"]), Some(&owned)).unwrap();
        let (date, models) = load_prev_catalog(&state);
        assert!(date.is_some());
        assert_eq!(models, Some(strings(&["a", "b"])));
        assert_eq!(load_catalog_owned(&state), owned);

        save_catalog(&state, &strings(&["c"]), None).unwrap();
        assert!(load_catalog_owned(&state).is_empty());
        let raw = fs::read_to_string(&state).unwrap();
        assert!(!raw.contains("owned"));
    }

    #[test]
    fn apply_edits_comments_restores_and_is_noop_without_changes() {
        let (_tmp, paths) = setup(BASE_CONFIG);
        let settings = settings_for(&paths);
        let comment = Edits {
            comment_out: strings(&["qwen-max"]),
            note_date: "10.12.2026".to_string(),
            ..Edits::default()
        };
        let (ok, _msg) = apply_edits(&paths, &settings, &comment);
        assert!(ok);
        let raw = fs::read_to_string(&paths.config).unwrap();
        assert!(raw.contains("// \"qwen-max\""));
        assert!(raw.contains("нет в каталоге с 10.12.2026"));
        assert!(utils::parse_ok(&raw));
        let data = config::load_config(&paths.config).unwrap();
        assert!(!data.models.contains(&"qwen-max".to_string()));

        let restore = Edits {
            adds: strings(&["qwen-max"]),
            restore: strings(&["qwen-max"]),
            note_date: "10.12.2026".to_string(),
            ..Edits::default()
        };
        let (ok, _) = apply_edits(&paths, &settings, &restore);
        assert!(ok);
        let raw = fs::read_to_string(&paths.config).unwrap();
        assert!(utils::parse_ok(&raw));
        assert!(!raw.contains("// \"qwen-max\""));
        let data = config::load_config(&paths.config).unwrap();
        assert!(data.models.contains(&"qwen-max".to_string()));

        let noop = Edits {
            restore: strings(&["qwen-max"]),
            note_date: "10.12.2026".to_string(),
            ..Edits::default()
        };
        let (ok, message) = apply_edits(&paths, &settings, &noop);
        assert!(!ok);
        assert_eq!(message, "нечего менять");
    }

    #[test]
    fn apply_edits_restores_multiline_comment() {
        let (_tmp, paths) = setup(BASE_CONFIG);
        let raw = fs::read_to_string(&paths.config)
            .unwrap()
            .replace(
                "\"qwen-max\": { \"name\": \"Qwen Max\" }",
                "\"qwen-max\": {\n          \"name\": \"Qwen Max\"\n        }",
            );
        fs::write(&paths.config, raw).unwrap();
        let settings = settings_for(&paths);
        let comment = Edits {
            comment_out: strings(&["qwen-max"]),
            note_date: "10.12.2026".to_string(),
            ..Edits::default()
        };
        assert!(apply_edits(&paths, &settings, &comment).0);
        let restore = Edits {
            adds: strings(&["qwen-max"]),
            restore: strings(&["qwen-max"]),
            note_date: "10.12.2026".to_string(),
            ..Edits::default()
        };
        assert!(apply_edits(&paths, &settings, &restore).0);
        let raw = fs::read_to_string(&paths.config).unwrap();
        assert!(utils::parse_ok(&raw));
        let data = config::load_config(&paths.config).unwrap();
        assert!(data.models.contains(&"qwen-max".to_string()));
    }

    #[test]
    fn apply_edits_fixes_refs_and_respects_force_and_foreign_provider() {
        let (_tmp, paths) = setup(
            r#"{"providers":{"reformboss":{"models":{"live-model":{}}}},
               "model":"reformboss/old","small_model":"other/old"}"#,
        );
        let settings = settings_for(&paths);
        let edits = Edits {
            refs: Some(Refs {
                live: strings(&["live-model"]),
                primary: "live-model".to_string(),
                small: Some("live-model".to_string()),
            }),
            force_refs: false,
            ..Edits::default()
        };
        let (ok, _) = apply_edits(&paths, &settings, &edits);
        assert!(ok);
        let value: Value =
            serde_json::from_str(&config::read_raw(&paths.config).unwrap()).unwrap();
        assert_eq!(value["model"], "reformboss/live-model");
        assert_eq!(value["small_model"], "other/old");

        let forced = Edits {
            refs: Some(Refs {
                live: strings(&["live-model"]),
                primary: "new-best".to_string(),
                small: Some("new-small".to_string()),
            }),
            force_refs: true,
            ..Edits::default()
        };
        let (ok, _) = apply_edits(&paths, &settings, &forced);
        assert!(ok);
        let value: Value =
            serde_json::from_str(&config::read_raw(&paths.config).unwrap()).unwrap();
        assert_eq!(value["model"], "reformboss/new-best");
        assert_eq!(value["small_model"], "other/old");
        let fixed = fix_model_refs_ext(
            r#"{"model":"reformboss/old","small_model":"reformboss/old"}"#,
            &HashSet::from(["live-model".to_string()]),
            Some("new-small"),
            None,
            true,
        );
        let value: Value = serde_json::from_str(&fixed).unwrap();
        assert_eq!(value["model"], "reformboss/new-small");
        assert_eq!(value["small_model"], "reformboss/new-small");
    }

    #[test]
    fn hide_failed_comments_only_new_hard_failures() {
        let (_tmp, paths) = setup(
            "{\n  \"providers\": {\n    \"reformboss\": {\n      \"models\": {\n        \"old-err\": {},\n        \"new-err\": {},\n        \"new-no\": {},\n        \"new-skip\": {}\n      }\n    }\n  }\n}\n",
        );
        let row = |mid: &str, status: &str| -> Row {
            (
                mid.to_string(),
                status.to_string(),
                None,
                None,
                Some(1.0),
                0,
                String::new(),
                String::new(),
            )
        };
        let results = vec![
            row("new-err", "ERR"),
            row("new-no", "NO"),
            row("new-skip", "SKIP"),
            row("old-err", "ERR"),
        ];
        let candidates = strings(&["new-err", "new-no", "new-skip"]);
        let (hidden, _msg) = hide_failed(&paths, &results, &candidates, Some("10.12.2026"));
        assert_eq!(hidden, 2);
        let raw = fs::read_to_string(&paths.config).unwrap();
        assert!(utils::parse_ok(&raw));
        assert!(raw.contains("// \"new-err\": {}"));
        assert!(raw.contains("// \"new-no\": {}"));
        assert!(raw.contains("не отвечает с 10.12.2026"));
        for mid in ["old-err", "new-skip"] {
            assert!(raw.contains(&format!("\"{mid}\": {{}}")));
        }
        let data = config::load_config(&paths.config).unwrap();
        assert!(!data.models.contains(&"new-err".to_string()));
        assert!(!data.models.contains(&"new-no".to_string()));
        assert!(data.models.contains(&"old-err".to_string()));
        assert!(data.models.contains(&"new-skip".to_string()));
        assert!(log_text(&paths).contains("sync: скрыто сбойных=2: new-err, new-no"));

        let clean: Vec<Row> = vec![row("new-skip", "THROTTLE")];
        let (hidden, message) = hide_failed(&paths, &clean, &candidates, None);
        assert_eq!(hidden, 0);
        assert_eq!(message, "новых сбоев нет");
    }

    #[test]
    fn auto_sync_adds_new_models_and_logs_summary() {
        let (_tmp, paths) = setup(BASE_CONFIG);
        let live = strings(&["deepseek-v4-1-flash", "qwen-max", "new-model"]);
        let new = strings(&["new-model"]);
        let ok = auto_sync_with(&paths, &new, &[], &live, None, None, &options());
        assert!(ok);
        let raw = fs::read_to_string(&paths.config).unwrap();
        assert!(utils::parse_ok(&raw));
        let data = config::load_config(&paths.config).unwrap();
        assert!(data.models.contains(&"new-model".to_string()));
        let log = log_text(&paths);
        assert!(log.contains("sync: каталог=3, добавлено=1"));
        assert!(log.contains("model=deepseek-v4-1-flash"));
        assert!(log.contains("бэкап="));
    }

    fn write_recent_dead_metrics(paths: &AppPaths, mid: &str) {
        let stamp = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let data = json!({mid: [{"ts": stamp, "status": "ERR"}]});
        fs::write(paths.metrics_history(), data.to_string()).unwrap();
    }

    #[test]
    fn known_dead_new_models_are_skipped_and_excluded_from_refs() {
        let (_tmp, paths) = setup(
            r#"{"providers":{"reformboss":{"models":{"dead":{},"alive":{}}}},
               "model":"reformboss/dead","small_model":"reformboss/dead"}"#,
        );
        write_recent_dead_metrics(&paths, "dead");
        let live = strings(&["dead", "alive", "new"]);
        let new = strings(&["dead", "new"]);
        let ok = auto_sync_with(&paths, &new, &[], &live, None, None, &options());
        assert!(ok);
        let raw = fs::read_to_string(&paths.config).unwrap();
        assert!(utils::parse_ok(&raw));
        let value: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(value["model"], "reformboss/alive");
        assert_eq!(value["small_model"], "reformboss/alive");
        let data = config::load_config(&paths.config).unwrap();
        assert!(data.models.contains(&"new".to_string()));
        assert!(data.models.contains(&"alive".to_string()));
        let log = log_text(&paths);
        assert!(log.contains("пропущено недавно мёртвых=1: dead"));
        assert!(log.contains("добавлено=1"));
    }

    #[test]
    fn stale_model_ref_is_fixed_on_quiet_sync() {
        let (_tmp, paths) = setup(
            r#"{"provider":{"reformboss":{"models":{"gone":{}}}},
               "model":"reformboss/gone"}"#,
        );
        let ok = auto_sync_with(&paths, &[], &[], &strings(&["live-model"]), None, None, &options());
        assert!(ok);
        let value: Value =
            serde_json::from_str(&config::read_raw(&paths.config).unwrap()).unwrap();
        assert_eq!(value["model"], "reformboss/live-model");
        assert!(backup_count(paths.config.parent().unwrap(), &paths.config) >= 1);
    }

    #[test]
    fn missing_models_are_pruned_after_days() {
        let (_tmp, paths) = setup(ALIVE_GONE_CONFIG);
        let missing = json!({"gone": {"count": 1, "since": "2020-01-01"}});
        fs::write(paths.missing(), missing.to_string()).unwrap();
        let ok = auto_sync_with(
            &paths,
            &[],
            &strings(&["gone"]),
            &strings(&["alive"]),
            None,
            None,
            &options(),
        );
        assert!(ok);
        let raw = fs::read_to_string(&paths.config).unwrap();
        assert!(utils::parse_ok(&raw));
        assert!(raw.contains("// \"gone\""));
        assert!(raw.contains("нет в каталоге с 24.12.2026"));
        let data = config::load_config(&paths.config).unwrap();
        assert_eq!(data.models, strings(&["alive"]));
        let remaining = load_missing(&paths.missing());
        assert!(!remaining.contains_key("gone"));
        let log = log_text(&paths);
        assert!(log.contains("закомментировано=1"));
        assert!(log.contains("  - gone"));
    }

    #[test]
    fn recent_missing_is_not_pruned_and_counter_is_saved() {
        let (_tmp, paths) = setup(ALIVE_GONE_CONFIG);
        let ok = auto_sync_with(
            &paths,
            &[],
            &strings(&["gone"]),
            &strings(&["alive"]),
            None,
            None,
            &options(),
        );
        assert!(ok);
        assert_eq!(fs::read_to_string(&paths.config).unwrap(), ALIVE_GONE_CONFIG);
        assert_eq!(backup_count(paths.config.parent().unwrap(), &paths.config), 0);
        let missing = load_missing(&paths.missing());
        let item = missing.get("gone").unwrap();
        assert_eq!(item["count"], 1);
        assert_eq!(item["since"], "2026-12-24");
        let log = log_text(&paths);
        assert!(log.contains("новых нет, пропало=1 (ждут 3 дн)"));
        assert!(log.contains("model=alive"));
    }

    #[test]
    fn missing_models_are_pruned_after_legacy_threshold() {
        let (_tmp, paths) = setup(ALIVE_GONE_CONFIG);
        let mut opts = options();
        opts.legacy_runs = Some("2".to_string());
        let first = auto_sync_with(
            &paths,
            &[],
            &strings(&["gone"]),
            &strings(&["alive"]),
            None,
            None,
            &opts,
        );
        assert!(first);
        assert_eq!(fs::read_to_string(&paths.config).unwrap(), ALIVE_GONE_CONFIG);
        assert_eq!(load_missing(&paths.missing())["gone"]["count"], 1);
        let second = auto_sync_with(
            &paths,
            &[],
            &strings(&["gone"]),
            &strings(&["alive"]),
            None,
            None,
            &opts,
        );
        assert!(second);
        let raw = fs::read_to_string(&paths.config).unwrap();
        assert!(raw.contains("// \"gone\""));
        assert!(!load_missing(&paths.missing()).contains_key("gone"));
    }

    #[test]
    fn stale_ide_cache_skips_config_edits() {
        let (_tmp, paths) = setup(BASE_CONFIG);
        let meta = CatalogMeta::ide(None, None, Some(90 * 3600), None);
        let live = strings(&["new"]);
        let new = strings(&["new"]);
        let ok = auto_sync_with(&paths, &new, &[], &live, Some(&meta), None, &options());
        assert!(ok);
        assert_eq!(fs::read_to_string(&paths.config).unwrap(), BASE_CONFIG);
        assert_eq!(backup_count(paths.config.parent().unwrap(), &paths.config), 0);
        assert!(log_text(&paths).contains("IDE-кеш устарел (90 ч)"));
    }

    #[test]
    fn fresh_ide_cache_still_syncs() {
        let (_tmp, paths) = setup(BASE_CONFIG);
        let meta = CatalogMeta::ide(None, None, Some(3600), None);
        let live = strings(&["new"]);
        let new = strings(&["new"]);
        let ok = auto_sync_with(&paths, &new, &[], &live, Some(&meta), None, &options());
        assert!(ok);
        let data = config::load_config(&paths.config).unwrap();
        assert!(data.models.contains(&"new".to_string()));
        assert!(!log_text(&paths).contains("IDE-кеш устарел"));
    }

    #[test]
    fn failed_edit_keeps_missing_counters() {
        let (_tmp, paths) = setup("{broken");
        let mut opts = options();
        opts.legacy_runs = Some("1".to_string());
        let ok = auto_sync_with(
            &paths,
            &[],
            &strings(&["gone"]),
            &strings(&["alive"]),
            None,
            None,
            &opts,
        );
        assert!(!ok);
        assert!(!paths.missing().exists());
        let log = log_text(&paths);
        assert!(log.contains("sync: ошибка правки:"));
    }

    #[test]
    fn rollback_restores_last_valid_backup() {
        let tmp = tempfile::tempdir().unwrap();
        let config_path = tmp.path().join("opencode.json");
        let backup = tmp.path().join("opencode.json.bak-20260101-000000");
        fs::write(&backup, r#"{"providers": {"reformboss": {}}}"#).unwrap();
        fs::write(&config_path, "{broken").unwrap();
        let cache = tmp.path().join("cache");
        fs::create_dir_all(&cache).unwrap();
        let paths = AppPaths::new(config_path.clone(), cache);
        let (ok, name) = auto_rollback(&paths);
        assert!(ok);
        assert_eq!(name, "opencode.json.bak-20260101-000000");
        let raw = fs::read_to_string(&config_path).unwrap();
        assert!(raw.contains("reformboss"));
        assert!(log_text(&paths).contains("rollback: восстановлен opencode.json.bak-20260101-000000"));
    }

    #[test]
    fn rollback_skips_unreadable_backup() {
        let tmp = tempfile::tempdir().unwrap();
        let config_path = tmp.path().join("opencode.json");
        let good = tmp.path().join("opencode.json.bak-20260101-000000");
        let bad = tmp.path().join("opencode.json.bak-20260102-000000");
        fs::write(&good, r#"{"providers": {"reformboss": {}}}"#).unwrap();
        fs::write(&bad, [0xffu8, 0xfe, 0x00]).unwrap();
        fs::write(&config_path, "{broken").unwrap();
        let cache = tmp.path().join("cache");
        fs::create_dir_all(&cache).unwrap();
        let paths = AppPaths::new(config_path.clone(), cache);
        let (ok, name) = auto_rollback(&paths);
        assert!(ok);
        assert_eq!(name, "opencode.json.bak-20260101-000000");
        let raw = fs::read_to_string(&config_path).unwrap();
        assert!(raw.contains("reformboss"));
    }

    #[test]
    fn rollback_without_backups_reports_nothing_to_restore() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = AppPaths::new(tmp.path().join("none.json"), tmp.path().join("cache"));
        let (ok, message) = auto_rollback(&paths);
        assert!(!ok);
        assert!(message.contains("нет"));
    }

    #[test]
    fn down_model_is_commented_with_status_note() {
        let (_tmp, paths) = setup(BASE_CONFIG);
        let rep = report(
            &[
                ("deepseek-v4-1-flash", 99.0, "up"),
                ("qwen-max", 5.0, "down"),
            ],
            "up",
            true,
        );
        let live = strings(&["deepseek-v4-1-flash", "qwen-max"]);
        let mut opts = options();
        opts.hide_after = Some(0.0);
        let ok = auto_sync_with(&paths, &[], &[], &live, None, Some(&rep), &opts);
        assert!(ok);
        let raw = fs::read_to_string(&paths.config).unwrap();
        assert!(utils::parse_ok(&raw));
        assert!(raw.contains("// \"qwen-max\""));
        assert!(raw.contains("недоступна по статусу с 24.12.2026"));
        assert!(raw.contains("\"model\": \"reformboss/deepseek-v4-1-flash\""));
        let data = config::load_config(&paths.config).unwrap();
        assert_eq!(data.models, strings(&["deepseek-v4-1-flash"]));
        let hidden = status::load_hidden(&paths.status_hidden());
        assert_eq!(hidden.len(), 1);
        assert!(hidden["qwen-max"].hidden);
        let log = log_text(&paths);
        assert!(log.contains("скрыто по статусу=1"));
        assert!(log.contains("  - по статусу: qwen-max"));
    }

    #[test]
    fn unreachable_page_changes_nothing() {
        let (_tmp, paths) = setup(BASE_CONFIG);
        let live = strings(&["deepseek-v4-1-flash", "qwen-max"]);
        let mut opts = options();
        opts.hide_after = Some(0.0);
        let ok = auto_sync_with(&paths, &[], &[], &live, None, None, &opts);
        assert!(ok);
        assert_eq!(fs::read_to_string(&paths.config).unwrap(), BASE_CONFIG);
        assert_eq!(backup_count(paths.config.parent().unwrap(), &paths.config), 0);
        assert!(log_text(&paths).contains("новых нет"));
    }

    #[test]
    fn gateway_down_changes_nothing() {
        let (_tmp, paths) = setup(BASE_CONFIG);
        let rep = report(&[("qwen-max", 1.0, "down")], "down", true);
        let live = strings(&["deepseek-v4-1-flash", "qwen-max"]);
        let mut opts = options();
        opts.hide_after = Some(0.0);
        let ok = auto_sync_with(&paths, &[], &[], &live, None, Some(&rep), &opts);
        assert!(ok);
        assert_eq!(fs::read_to_string(&paths.config).unwrap(), BASE_CONFIG);
        assert_eq!(backup_count(paths.config.parent().unwrap(), &paths.config), 0);
    }

    #[test]
    fn down_new_model_is_not_added() {
        let (_tmp, paths) = setup(
            r#"{"providers":{"reformboss":{"models":{
               "deepseek-v4-1-flash":{}}}},
               "model":"reformboss/deepseek-v4-1-flash"}"#,
        );
        let rep = report(
            &[
                ("deepseek-v4-1-flash", 99.0, "up"),
                ("new-up", 99.0, "up"),
                ("new-down", 1.0, "down"),
            ],
            "up",
            true,
        );
        let live = strings(&["deepseek-v4-1-flash", "new-up", "new-down"]);
        let new = strings(&["new-up", "new-down"]);
        let ok = auto_sync_with(&paths, &new, &[], &live, None, Some(&rep), &options());
        assert!(ok);
        let data = config::load_config(&paths.config).unwrap();
        assert!(data.models.contains(&"new-up".to_string()));
        assert!(!data.models.contains(&"new-down".to_string()));
        let hidden = status::load_hidden(&paths.status_hidden());
        assert!(hidden.contains_key("new-down"));
        assert!(!hidden["new-down"].hidden);
        assert!(log_text(&paths).contains("status: недоступны, не добавляю=1: new-down"));
    }

    #[test]
    fn hidden_model_is_restored_when_up() {
        let (_tmp, paths) = setup(
            r#"{
  "providers": {
    "reformboss": {
      "models": {
        "deepseek-v4-1-flash": { "name": "DeepSeek V4.1 Flash" }
        // "qwen-max": { "name": "Qwen Max" }  // недоступна по статусу с 01.12.2026
      }
    }
  },
  "model": "reformboss/deepseek-v4-1-flash"
}
"#,
        );
        let mut state = HiddenState::new();
        state.insert(
            "qwen-max".to_string(),
            HiddenEntry {
                since: "2026-12-01T00:00:00+00:00".to_string(),
                hidden: true,
                ..HiddenEntry::default()
            },
        );
        assert!(status::save_hidden(&paths.status_hidden(), &state));
        let rep = report(
            &[
                ("deepseek-v4-1-flash", 99.0, "up"),
                ("qwen-max", 99.0, "up"),
            ],
            "up",
            true,
        );
        let live = strings(&["deepseek-v4-1-flash", "qwen-max"]);
        let ok = auto_sync_with(
            &paths,
            &strings(&["qwen-max"]),
            &[],
            &live,
            None,
            Some(&rep),
            &options(),
        );
        assert!(ok);
        let raw = fs::read_to_string(&paths.config).unwrap();
        assert!(utils::parse_ok(&raw));
        assert!(!raw.contains("// \"qwen-max\""));
        let data = config::load_config(&paths.config).unwrap();
        assert!(data.models.contains(&"deepseek-v4-1-flash".to_string()));
        assert!(data.models.contains(&"qwen-max".to_string()));
        assert!(status::load_hidden(&paths.status_hidden()).is_empty());
        assert!(log_text(&paths).contains("status: вернул в конфиг=qwen-max"));
    }

    #[test]
    fn state_is_not_saved_when_edit_fails() {
        let (_tmp, paths) = setup("{broken");
        let mut state = HiddenState::new();
        state.insert(
            "qwen-max".to_string(),
            HiddenEntry {
                since: "2026-12-01T00:00:00+00:00".to_string(),
                hidden: true,
                ..HiddenEntry::default()
            },
        );
        assert!(status::save_hidden(&paths.status_hidden(), &state));
        let rep = report(
            &[
                ("deepseek-v4-1-flash", 99.0, "up"),
                ("qwen-max", 99.0, "up"),
            ],
            "up",
            true,
        );
        let live = strings(&["deepseek-v4-1-flash", "qwen-max"]);
        let ok = auto_sync_with(
            &paths,
            &strings(&["qwen-max"]),
            &[],
            &live,
            None,
            Some(&rep),
            &options(),
        );
        assert!(!ok);
        let saved = status::load_hidden(&paths.status_hidden());
        assert_eq!(saved.len(), 1);
        assert!(saved["qwen-max"].hidden);
    }

    #[test]
    fn best_model_is_selected_automatically() {
        let (_tmp, paths) = setup(BASE_CONFIG);
        let rep = report(
            &[
                ("deepseek-v4-1-flash", 96.6, "up"),
                ("qwen-max", 80.0, "up"),
            ],
            "up",
            true,
        );
        let live = strings(&["deepseek-v4-1-flash", "qwen-max"]);
        let ok = auto_sync_with(&paths, &[], &[], &live, None, Some(&rep), &options());
        assert!(ok);
        let raw = fs::read_to_string(&paths.config).unwrap();
        assert!(utils::parse_ok(&raw));
        assert!(raw.contains("\"model\": \"reformboss/deepseek-v4-1-flash\""));
        assert!(!raw.contains("\"model\": \"reformboss/qwen-max\""));
        let log = log_text(&paths);
        assert!(log.contains("model=deepseek-v4-1-flash"));
    }

    #[test]
    fn auto_selection_can_be_disabled() {
        let (_tmp, paths) = setup(BASE_CONFIG);
        let rep = report(
            &[
                ("deepseek-v4-1-flash", 96.6, "up"),
                ("qwen-max", 80.0, "up"),
            ],
            "up",
            true,
        );
        let live = strings(&["deepseek-v4-1-flash", "qwen-max"]);
        let mut opts = options();
        opts.auto_model = false;
        let ok = auto_sync_with(&paths, &[], &[], &live, None, Some(&rep), &opts);
        assert!(ok);
        assert_eq!(fs::read_to_string(&paths.config).unwrap(), BASE_CONFIG);
        assert_eq!(backup_count(paths.config.parent().unwrap(), &paths.config), 0);
        assert!(log_text(&paths).contains("новых нет"));
    }

    #[test]
    fn picker_prefers_deepseek_and_skips_down_and_forbidden() {
        let rep = report(
            &[
                ("qwen-max", 80.0, "up"),
                ("deepseek-v4-1-flash", 96.6, "up"),
            ],
            "up",
            true,
        );
        let models = strings(&["qwen-max", "deepseek-v4-1-flash"]);
        let ranked = picker::rank(&models, Some(&rep), false);
        assert_eq!(ranked[0].model, "deepseek-v4-1-flash");
        let (primary, small) = picker::choose_with_pins(&models, Some(&rep), None, None);
        assert_eq!(primary.as_deref(), Some("deepseek-v4-1-flash"));
        assert_eq!(small.as_deref(), Some("deepseek-v4-1-flash"));
        assert!(picker::quality("deepseek-v4.1-flash-1017")
            > picker::quality("deepseek-v4.1-flash"));

        let with_down = report(
            &[
                ("qwen-max", 5.0, "down"),
                ("deepseek-v4-1-flash", 96.6, "up"),
            ],
            "up",
            true,
        );
        let ranked = picker::rank(&models, Some(&with_down), false);
        assert_eq!(ranked.len(), 1);
        let ranked_all = picker::rank(&models, Some(&with_down), true);
        assert_eq!(ranked_all.len(), 2);
        assert_eq!(
            picker::choose_with_pins(&models, Some(&with_down), None, None).0.as_deref(),
            Some("deepseek-v4-1-flash")
        );

        let all_down = report(
            &[
                ("qwen-max", 5.0, "down"),
                ("deepseek-v4-1-flash", 5.0, "down"),
            ],
            "up",
            true,
        );
        assert_eq!(
            picker::choose_with_pins(&models, Some(&all_down), None, None),
            (None, None)
        );

        let forbidden = report(&[("qwen-max", 99.0, "forbidden")], "up", true);
        assert!(picker::rank(&strings(&["qwen-max"]), Some(&forbidden), true).is_empty());
        assert_eq!(
            picker::choose_with_pins(&strings(&["qwen-max"]), Some(&forbidden), None, None),
            (None, None)
        );
    }

    #[test]
    fn picker_selects_small_model_and_respects_pins() {
        let rep = report(
            &[
                ("deepseek-v4-pro", 99.0, "up"),
                ("deepseek-v4.1-flash", 99.0, "up"),
            ],
            "up",
            true,
        );
        let models = strings(&["deepseek-v4-pro", "deepseek-v4.1-flash"]);
        let (primary, small) = picker::choose_with_pins(&models, Some(&rep), None, None);
        assert_eq!(primary.as_deref(), Some("deepseek-v4-pro"));
        assert_eq!(small.as_deref(), Some("deepseek-v4.1-flash"));

        let (primary, small) = picker::choose_with_pins(
            &models,
            Some(&rep),
            Some("reformboss/deepseek-v4.1-flash"),
            Some("deepseek-v4-pro"),
        );
        assert_eq!(primary.as_deref(), Some("deepseek-v4.1-flash"));
        assert_eq!(small.as_deref(), Some("deepseek-v4-pro"));

        let unusable = report(
            &[
                ("deepseek-v4-pro", 10.0, "down"),
                ("deepseek-v4.1-flash", 99.0, "up"),
            ],
            "up",
            true,
        );
        let (primary, _) = picker::choose_with_pins(
            &models,
            Some(&unusable),
            Some("deepseek-v4-pro"),
            None,
        );
        assert_eq!(primary.as_deref(), Some("deepseek-v4.1-flash"));

        let lines = picker::explain(&models, Some(&rep), 1, false);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("deepseek-v4-pro"));
        assert!(lines[0].contains("очки"));
    }
}
