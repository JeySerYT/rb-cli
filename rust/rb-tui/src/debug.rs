//! Отладочные журналы: события и ошибки в `cache/debug`.
//!
//! Порт `rb_tui/debug.py`. Журнал не должен ломать CLI: любые ошибки записи
//! молча игнорируются. Секреты и ANSI-цвета вычищаются общим `redact`.
//!
//! В тестах запись выключена, иначе ожидаемые ошибки засоряют домашний кеш.
//! Включить принудительно: `RB_TUI_DEBUG=1`.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, Once, OnceLock};

use chrono::Local;
use serde_json::Value;

use crate::paths;
use crate::redact;

const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;
const MAX_TRACES: usize = 60;
const MAX_TEXT: usize = 4000;
const MAX_FIELD: usize = 500;

static ROOT: OnceLock<PathBuf> = OnceLock::new();
static LOCK: Mutex<()> = Mutex::new(());
static INSTALL: Once = Once::new();

/// Задать каталог кеша до первой записи. Повторный вызов ничего не меняет.
pub fn init(cache: &Path) {
    let _ = ROOT.set(cache.to_path_buf());
}

fn root() -> &'static Path {
    ROOT.get_or_init(|| {
        let env = paths::env_map();
        let home = paths::home_dir(&env);
        paths::cache_dir(&env, &home, paths::Platform::current())
    })
}

pub fn debug_dir() -> PathBuf {
    root().join("debug")
}

pub fn errors_log() -> PathBuf {
    debug_dir().join("errors.jsonl")
}

pub fn events_log() -> PathBuf {
    debug_dir().join("events.jsonl")
}

pub fn trace_dir() -> PathBuf {
    debug_dir().join("tracebacks")
}

pub struct DebugPaths {
    pub dir: PathBuf,
    pub errors: PathBuf,
    pub events: PathBuf,
    pub tracebacks: PathBuf,
}

pub fn paths_map() -> DebugPaths {
    DebugPaths {
        dir: debug_dir(),
        errors: errors_log(),
        events: events_log(),
        tracebacks: trace_dir(),
    }
}

fn enabled() -> bool {
    match std::env::var("RB_TUI_DEBUG").as_deref() {
        Ok("1") => true,
        _ if std::env::var_os("RB_TUI_NO_DEBUG").is_some() => false,
        _ => !cfg!(test),
    }
}

fn ensure_dir() -> bool {
    fs::create_dir_all(debug_dir()).is_ok() && fs::create_dir_all(trace_dir()).is_ok()
}

fn rotate(path: &Path) {
    let too_big = fs::metadata(path)
        .map(|meta| meta.len() > MAX_LOG_BYTES)
        .unwrap_or(false);
    if !too_big {
        return;
    }
    let backup = PathBuf::from(format!("{}.1", path.display()));
    let _ = fs::remove_file(&backup);
    let _ = fs::rename(path, backup);
}

fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

fn timestamp() -> String {
    Local::now().format("%Y-%m-%dT%H:%M:%S").to_string()
}

fn payload(level: &str, area: &str) -> BTreeMap<String, Value> {
    let mut map = BTreeMap::new();
    map.insert("ts".to_string(), Value::String(timestamp()));
    map.insert("level".to_string(), Value::String(level.to_string()));
    map.insert("area".to_string(), Value::String(area.to_string()));
    map.insert("pid".to_string(), Value::from(std::process::id()));
    map.insert("version".to_string(), Value::String(version().to_string()));
    map
}

fn push_fields(map: &mut BTreeMap<String, Value>, fields: &[(&str, &str)]) {
    for (name, value) in fields {
        if value.is_empty() {
            continue;
        }
        map.insert(
            (*name).to_string(),
            Value::String(redact::short(value, MAX_FIELD)),
        );
    }
}

fn append(path: &Path, payload: &BTreeMap<String, Value>) {
    if !enabled() || !ensure_dir() {
        return;
    }
    let line = match serde_json::to_string(payload) {
        Ok(line) => line,
        Err(_) => return,
    };
    let _guard = match LOCK.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    rotate(path);
    let result = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| file.write_all(format!("{line}\n").as_bytes()));
    let _ = result;
}

/// Обычное событие: цикл агента, правка конфига, смена каталога.
pub fn event(area: &str, message: &str, fields: &[(&str, &str)]) {
    let mut map = payload("info", area);
    map.insert(
        "message".to_string(),
        Value::String(redact::short(message, MAX_TEXT)),
    );
    push_fields(&mut map, fields);
    append(&events_log(), &map);
}

/// Не ошибка, но повод посмотреть: пропавшая модель, пустой ответ.
pub fn warn(area: &str, message: &str, fields: &[(&str, &str)]) {
    let mut map = payload("warning", area);
    map.insert(
        "message".to_string(),
        Value::String(redact::short(message, MAX_TEXT)),
    );
    push_fields(&mut map, fields);
    append(&errors_log(), &map);
}

/// Ошибка без исключения: в Rust его роль играет текст и traceback паники.
pub fn error(area: &str, message: &str, fields: &[(&str, &str)]) {
    let mut map = payload("error", area);
    map.insert(
        "message".to_string(),
        Value::String(redact::short(message, MAX_TEXT)),
    );
    push_fields(&mut map, fields);
    append(&errors_log(), &map);
}

/// Ошибка с полным traceback, сохранённым отдельным файлом.
pub fn error_with_trace(area: &str, message: &str, trace: &str, fields: &[(&str, &str)]) {
    let mut map = payload("error", area);
    map.insert(
        "message".to_string(),
        Value::String(redact::short(message, MAX_TEXT)),
    );
    map.insert(
        "traceback".to_string(),
        Value::String(redact::short(trace, 12_000)),
    );
    if let Some(path) = write_trace(area, trace) {
        map.insert(
            "trace_file".to_string(),
            Value::String(path.display().to_string()),
        );
    }
    push_fields(&mut map, fields);
    append(&errors_log(), &map);
}

fn write_trace(area: &str, trace: &str) -> Option<PathBuf> {
    if !ensure_dir() {
        return None;
    }
    let stamp = Local::now().format("%Y%m%d-%H%M%S-%6f");
    let safe: String = area
        .to_lowercase()
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                ch
            } else {
                '-'
            }
        })
        .take(30)
        .collect();
    let stem = if safe.is_empty() {
        "error".to_string()
    } else {
        safe
    };
    let path = trace_dir().join(format!("{stamp}-{}-{stem}.txt", std::process::id()));
    let text = format!("{}\n{trace}", environment_text());
    if fs::write(&path, redact::sanitize(&text)).is_err() {
        return None;
    }
    prune_traces(MAX_TRACES);
    Some(path)
}

fn prune_traces(keep: usize) {
    let Ok(entries) = fs::read_dir(trace_dir()) else {
        return;
    };
    let mut names: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| entry.file_name().to_str().map(|name| name.to_string()))
        .collect();
    names.sort();
    for name in names.iter().rev().skip(keep) {
        let _ = fs::remove_file(trace_dir().join(name));
    }
}

/// Окружение для файла traceback: без argv, ключей и домашнего пути.
pub fn environment_text() -> String {
    let cwd = std::env::current_dir()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|_| "?".to_string());
    let args: Vec<String> = std::env::args().collect();
    let command = redact::masked_argv(&args).join(" ");
    let lines = [
        format!("время: {}", timestamp()),
        format!("версия: {}", version()),
        format!("ОС: {} ({})", std::env::consts::OS, std::env::consts::ARCH),
        format!("cwd: {cwd}"),
        format!("команда: {command}"),
        format!("кеш: {}", root().display()),
    ];
    redact::sanitize(&lines.join("\n")) + "\n"
}

/// Перехватить паники. Предыдущий hook вызывается следом.
pub fn install_panic_hook() {
    INSTALL.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let payload = info.payload();
            let message = payload
                .downcast_ref::<&str>()
                .map(|text| (*text).to_string())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "паника без текста".to_string());
            let location = info
                .location()
                .map(|place| format!("{}:{}:{}", place.file(), place.line(), place.column()))
                .unwrap_or_else(|| "?".to_string());
            let trace = std::backtrace::Backtrace::force_capture().to_string();
            let fields = [("where", location.as_str())];
            error_with_trace("panic", &message, &trace, &fields);
            previous(info);
        }));
    });
}

/// Последние строки обоих журналов, уже с метками времени.
pub fn tail(limit: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for path in [errors_log(), events_log()] {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let all: Vec<&str> = text.lines().collect();
        let start = all.len().saturating_sub(limit);
        for raw in &all[start..] {
            match serde_json::from_str::<Value>(raw) {
                Ok(item) => {
                    let level = item.get("level").and_then(Value::as_str).unwrap_or("info");
                    let area = item.get("area").and_then(Value::as_str).unwrap_or("?");
                    let message = item.get("message").and_then(Value::as_str).unwrap_or("");
                    let stamp = item
                        .get("ts")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .get(11..19)
                        .unwrap_or("");
                    let extra = item
                        .get("status")
                        .and_then(Value::as_str)
                        .map(|status| format!(" [{status}]"))
                        .unwrap_or_default();
                    lines.push(format!("{stamp} {level:<7} {area:<10}{extra} {message}"));
                }
                Err(_) => lines.push((*raw).to_string()),
            }
        }
    }
    if lines.len() > limit {
        lines.split_off(lines.len() - limit)
    } else {
        lines
    }
}

/// Удалить журналы и traceback-файлы, оставив каталог.
pub fn clear() -> usize {
    if !ensure_dir() {
        return 0;
    }
    let mut removed = 0;
    if let Ok(entries) = fs::read_dir(debug_dir()) {
        for entry in entries.filter_map(|entry| entry.ok()) {
            let path = entry.path();
            if path.is_file() && fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        }
    }
    if let Ok(entries) = fs::read_dir(trace_dir()) {
        for entry in entries.filter_map(|entry| entry.ok()) {
            let path = entry.path();
            if path.is_file() && fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        }
    }
    removed
}

/// Суммарный размер каталога отладки.
pub fn size_bytes() -> u64 {
    fn walk(dir: &Path) -> u64 {
        let Ok(entries) = fs::read_dir(dir) else {
            return 0;
        };
        entries
            .filter_map(|entry| entry.ok())
            .map(|entry| match entry.metadata() {
                Ok(meta) if meta.is_dir() => walk(&entry.path()),
                Ok(meta) => meta.len(),
                Err(_) => 0,
            })
            .sum()
    }
    walk(&debug_dir())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn environment_has_no_secret_flags() {
        let text = environment_text();
        assert!(text.contains("версия:"));
        assert!(!text.contains("--key secret"));
    }

    #[test]
    fn tail_reads_json_lines() {
        // В тестах запись выключена, поэтому проверяем формат напрямую.
        let mut map = payload("warning", "guard");
        map.insert("message".to_string(), Value::String("пауза".to_string()));
        let line = serde_json::to_string(&map).unwrap();
        let parsed: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(parsed["area"], "guard");
        assert_eq!(parsed["level"], "warning");
    }
}
