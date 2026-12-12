//! Телеметрия: локальная очередь в кеше, отправка только по заданному адресу.
//!
//! Порт `rb_tui/telemetry.py`. По умолчанию наружу не уходит ничего:
//! `telemetry_endpoint` пуст, и `flush()` молчит. Выключить можно четырьмя
//! способами, как в Python-версии:
//!
//! * настройкой `telemetry_enabled=false` - очередь не собирается вовсе;
//! * переменной `RB_TUI_TELEMETRY=0` - удобно для CI;
//! * флагом запуска `--no-telemetry` - только этот запуск;
//! * пустым `telemetry_endpoint` - собираем, но никуда не отправляем.
//!
//! Адрес можно перебить на один запуск через `RB_TUI_TELEMETRY_ENDPOINT`.
//! В событии нет ключей, адресов шлюза, путей к файлам и текстов запросов:
//! только версия, ОС, язык, имя команды или модели и числа замеров.
//!
//! Пути передаются явно через [`AppPaths`], чтобы тесты не писали в домашний
//! кеш пользователя.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io;
use std::thread::JoinHandle;
use std::time::Duration;

use chrono::Local;
use rand::RngCore;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::app::AppPaths;
use crate::debug;
use crate::http;
use crate::settings::Settings;
use crate::utils;

/// Переменная «выключить телеметрию»: значения из [`OFF_WORDS`].
pub const ENV_FLAG: &str = "RB_TUI_TELEMETRY";
/// Переменная с адресом приёмника на один запуск.
pub const ENDPOINT_ENV: &str = "RB_TUI_TELEMETRY_ENDPOINT";
/// Переменная «не показывать заметку о телеметрии».
pub const SILENT_ENV: &str = "RB_TUI_TELEMETRY_SILENT";
/// Слова, которыми окружение выключает сбор.
pub const OFF_WORDS: [&str; 6] = ["0", "false", "off", "no", "нет", "выкл"];

/// Очередь на диске: старое отбрасывается.
pub const MAX_EVENTS: usize = 400;
/// Сколько событий уходит в одном POST.
pub const MAX_BATCH: usize = 50;
/// Предел строковых полей: имя команды, модель, статус.
pub const MAX_TEXT: usize = 64;
/// Секунды и токены не бывают больше.
pub const MAX_NUMBER: f64 = 1e6;

const STR_FIELDS: [&str; 4] = ["command", "mode", "model", "status"];
const NUM_FIELDS: [&str; 4] = ["ttft", "tps", "total", "tokens"];
const BASE_FIELDS: [&str; 6] = ["ts", "kind", "v", "os", "py", "bin"];

/// Разрешённое поле события. Всё остальное отбрасывается по имени, чтобы
/// чужой `msg` с текстом ошибки API не уехал наружу.
#[derive(Debug, Clone, Copy)]
pub enum Field<'a> {
    Text(&'a str),
    Number(f64),
}

impl<'a> Field<'a> {
    pub fn text(value: &'a str) -> Self {
        Self::Text(value)
    }

    pub fn number(value: f64) -> Self {
        Self::Number(value)
    }
}

fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

fn timestamp() -> String {
    Local::now().format("%Y-%m-%dT%H:%M:%S").to_string()
}

/// Имя ОС так, как его пишет Python `platform.system()`: старые события
/// и приёмник остаются совместимыми.
fn os_name() -> String {
    match std::env::consts::OS {
        "windows" => "Windows".to_string(),
        "macos" => "Darwin".to_string(),
        "linux" => "Linux".to_string(),
        other => other.to_string(),
    }
}

fn settings(paths: &AppPaths) -> Settings {
    Settings::load(&paths.settings())
}

/// Телеметрия включена? Флаг запуска и окружение перебивают настройки.
pub fn enabled(paths: &AppPaths, no_telemetry: bool) -> bool {
    let env_value = env::var(ENV_FLAG).ok();
    let setting = settings(paths).telemetry_enabled;
    enabled_with(no_telemetry, env_value.as_deref(), setting)
}

fn enabled_with(no_telemetry: bool, env_value: Option<&str>, setting: bool) -> bool {
    if no_telemetry {
        return false;
    }
    let env = env_value.unwrap_or("").trim().to_lowercase();
    if OFF_WORDS.contains(&env.as_str()) {
        return false;
    }
    setting
}

/// Адрес отправки: окружение важнее настроек, чтобы проверить свой релей.
pub fn endpoint(paths: &AppPaths) -> String {
    let env_value = env::var(ENDPOINT_ENV).ok();
    let setting = settings(paths).telemetry_endpoint;
    endpoint_with(env_value.as_deref(), &setting)
}

fn endpoint_with(env_value: Option<&str>, setting: &str) -> String {
    let env = env_value.unwrap_or("").trim();
    if !env.is_empty() {
        return env.to_string();
    }
    setting.trim().to_string()
}

fn random_hex() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn hex_lower(bytes: &[u8]) -> String {
    use std::fmt::Write as _;

    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut text, "{byte:02x}");
    }
    text
}

/// Идентификатор установки: случайный, не связанный с машиной и ключом.
///
/// Наружу уходит sha256 от сохранённого значения, первые 16 символов:
/// восстановить исходник по хешу нельзя.
pub fn install_id(paths: &AppPaths) -> String {
    let path = paths.install_id();
    let raw = match fs::read_to_string(&path) {
        Ok(text) => text.trim().to_string(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let generated = random_hex();
            if let Err(error) = utils::atomic_write(&path, &(generated.clone() + "\n")) {
                debug::warn(
                    "telemetry",
                    "не удалось сохранить install-id",
                    &[("error", &error.to_string())],
                );
            }
            generated
        }
        Err(error) => {
            debug::warn(
                "telemetry",
                "install-id не читается",
                &[("error", &error.to_string())],
            );
            random_hex()
        }
    };
    let raw = if raw.is_empty() { random_hex() } else { raw };
    let digest = Sha256::digest(raw.as_bytes());
    let mut text = hex_lower(&digest);
    text.truncate(16);
    text
}

fn allowed_fields(kind: &str) -> &'static [&'static str] {
    match kind {
        "cli" => &["command", "mode"],
        "probe" => &["model", "status", "ttft", "tps", "total", "tokens"],
        _ => &[],
    }
}

/// Только разрешённые поля нужного типа, без переводов строк и секретов.
fn clean(kind: &str, fields: &[(&str, Field<'_>)]) -> Vec<(String, Value)> {
    let allowed = allowed_fields(kind);
    let mut out = Vec::new();
    for (name, field) in fields {
        if !allowed.contains(name) {
            continue;
        }
        match field {
            Field::Text(raw) => {
                if !STR_FIELDS.contains(name) {
                    continue;
                }
                let text = raw.split_whitespace().collect::<Vec<_>>().join(" ");
                if text.is_empty() {
                    continue;
                }
                let clipped: String = text.chars().take(MAX_TEXT).collect();
                out.push(((*name).to_string(), Value::String(clipped)));
            }
            Field::Number(value) => {
                if !NUM_FIELDS.contains(name) {
                    continue;
                }
                if !value.is_finite() || *value < 0.0 || *value > MAX_NUMBER {
                    continue;
                }
                let rounded = (value * 1000.0).round() / 1000.0;
                if let Some(number) = serde_json::Number::from_f64(rounded) {
                    out.push(((*name).to_string(), Value::Number(number)));
                }
            }
        }
    }
    out
}

/// Дописать событие в очередь. Никогда не ломает команду.
pub fn record(
    paths: &AppPaths,
    kind: &str,
    fields: &[(&str, Field<'_>)],
    no_telemetry: bool,
) -> bool {
    if !enabled(paths, no_telemetry) {
        return false;
    }
    let mut event = Map::new();
    event.insert("ts".to_string(), Value::String(timestamp()));
    event.insert("kind".to_string(), Value::String(kind.to_string()));
    event.insert("v".to_string(), Value::String(version().to_string()));
    event.insert("os".to_string(), Value::String(os_name()));
    // В Python-версии здесь версия интерпретатора: в Rust её нет, но поле
    // остаётся строкой и не ломает приёмник.
    event.insert("py".to_string(), Value::String("rust".to_string()));
    event.insert("bin".to_string(), Value::Bool(true));
    for (name, value) in clean(kind, fields) {
        event.insert(name, value);
    }

    if let Err(error) = utils::append_jsonl(&paths.telemetry(), &Value::Object(event)) {
        debug::warn(
            "telemetry",
            "очередь не пишется",
            &[("error", &error.to_string())],
        );
        return false;
    }
    trim(paths);
    true
}

/// Очередь списком; битые строки пропускаем с предупреждением.
pub fn events(paths: &AppPaths) -> Vec<Value> {
    let path = paths.telemetry();
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            debug::warn(
                "telemetry",
                "очередь не читается",
                &[("error", &error.to_string())],
            );
            return Vec::new();
        }
    };
    let mut bad = 0usize;
    let mut out = Vec::new();
    for line in text.lines() {
        match serde_json::from_str::<Value>(line) {
            Ok(value @ Value::Object(_)) => out.push(value),
            Ok(_) => bad += 1,
            Err(_) => bad += 1,
        }
    }
    if bad > 0 {
        debug::warn(
            "telemetry",
            "битые строки в очереди пропущены",
            &[("count", &bad.to_string())],
        );
    }
    out
}

pub fn pending(paths: &AppPaths) -> usize {
    events(paths).len()
}

fn rewrite(paths: &AppPaths, kept: &[Value]) -> io::Result<()> {
    let mut text = String::new();
    for event in kept {
        let line = serde_json::to_string(event)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        text.push_str(&line);
        text.push('\n');
    }
    utils::atomic_write(&paths.telemetry(), &text)
}

/// Не давать очереди расти бесконечно, если отправка выключена.
pub fn trim(paths: &AppPaths) -> usize {
    let path = paths.telemetry();
    let size = match fs::metadata(&path) {
        Ok(meta) => meta.len(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return 0,
        Err(error) => {
            debug::warn(
                "telemetry",
                "размер очереди не прочитан",
                &[("error", &error.to_string())],
            );
            return 0;
        }
    };
    // Событие не короче 80 байт - дешёвый порог, чтобы не читать файл зря.
    if size <= (MAX_EVENTS * 80) as u64 {
        return 0;
    }
    let items = events(paths);
    if items.len() <= MAX_EVENTS {
        return 0;
    }
    let kept = &items[items.len() - MAX_EVENTS..];
    if let Err(error) = rewrite(paths, kept) {
        debug::warn(
            "telemetry",
            "очередь не обрезалась",
            &[("error", &error.to_string())],
        );
        return 0;
    }
    items.len() - MAX_EVENTS
}

pub fn clear(paths: &AppPaths) -> bool {
    if paths.telemetry().exists() {
        if let Err(error) = rewrite(paths, &[]) {
            debug::warn(
                "telemetry",
                "очередь не очистилась",
                &[("error", &error.to_string())],
            );
            return false;
        }
    }
    true
}

fn render_value(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Что лежит в очереди: видно до отправки, без похода в файлы вручную.
pub fn dump_text(paths: &AppPaths, limit: usize) -> String {
    let items = events(paths);
    let status = if enabled(paths, false) {
        "включена"
    } else {
        "выключена"
    };
    let endpoint = endpoint(paths);
    let url = if endpoint.is_empty() {
        "не задан (наружу ничего не уходит)".to_string()
    } else {
        endpoint
    };
    let mut lines = vec![
        format!("телеметрия: {status}"),
        format!("адрес отправки: {url}"),
        format!(
            "событий в очереди: {} (лимит {MAX_EVENTS})",
            items.len()
        ),
        format!("файл: {}", paths.telemetry().display()),
        format!("установка: {}", install_id(paths)),
    ];
    if !items.is_empty() {
        let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
        for item in &items {
            let kind = item
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("?")
                .to_string();
            *kinds.entry(kind).or_insert(0) += 1;
        }
        lines.push(format!(
            "по видам: {}",
            kinds
                .iter()
                .map(|(kind, count)| format!("{kind} {count}"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
        let start = if limit == 0 {
            0
        } else {
            items.len().saturating_sub(limit)
        };
        lines.push(format!("последние {}:", items.len() - start));
        for item in &items[start..] {
            let tail = match item.as_object() {
                Some(object) => object
                    .iter()
                    .filter(|(key, _)| !BASE_FIELDS.contains(&key.as_str()))
                    .map(|(key, value)| format!("{key}={}", render_value(value)))
                    .collect::<Vec<_>>()
                    .join(" "),
                None => String::new(),
            };
            let stamp = item.get("ts").and_then(Value::as_str).unwrap_or("?");
            let kind = item.get("kind").and_then(Value::as_str).unwrap_or("?");
            lines.push(format!("  {stamp} {kind} {tail}").trim_end().to_string());
        }
    } else {
        lines.push("очередь пуста".to_string());
    }
    lines.push("выключить: rb-tui config settings telemetry_enabled=false".to_string());
    lines.join("\n")
}

/// Отправить очередь одной пачкой. Возвращает `(отправлено, сообщение)`.
///
/// Сеть здесь best-effort: сбой пишется в отладку, очередь остаётся на диске
/// и уезжает в следующий раз. Команду отправка не останавливает.
pub fn flush(paths: &AppPaths, no_telemetry: bool, timeout: Duration) -> (usize, String) {
    if !enabled(paths, no_telemetry) {
        return (0, "телеметрия выключена".to_string());
    }
    let url = endpoint(paths);
    if url.is_empty() {
        return (0, "адрес отправки не задан".to_string());
    }
    let pending_events = events(paths);
    if pending_events.is_empty() {
        return (0, "очередь пуста".to_string());
    }

    let batch: Vec<Value> = pending_events.iter().take(MAX_BATCH).cloned().collect();
    let sent = batch.len();
    let payload = serde_json::json!({
        "install": install_id(paths),
        "events": batch,
    });
    if let Err(error) = http::check_url(&url) {
        debug::warn(
            "telemetry",
            "некорректный адрес отправки",
            &[("error", &error.to_string())],
        );
        return (0, format!("некорректный адрес: {error}"));
    }

    let headers = [("Content-Type", "application/json")];
    if let Err(error) = http::post_json(&url, &headers, &payload, timeout) {
        debug::warn(
            "telemetry",
            "отправка не удалась",
            &[("error", &error.to_string())],
        );
        return (0, format!("отправка не удалась: {error}"));
    }

    // Пришедшие за время запроса события не теряем: срезаем только пачку.
    let items = events(paths);
    let kept: &[Value] = if sent >= items.len() {
        &[]
    } else {
        &items[sent..]
    };
    if let Err(error) = rewrite(paths, kept) {
        debug::warn(
            "telemetry",
            "отправленное не убрано из очереди",
            &[("error", &error.to_string())],
        );
    }
    (sent, format!("отправлено {sent}"))
}

/// Отправить очередь в фоне: команда не ждёт сеть.
///
/// Поток не демон, но процесс его не ждёт: при выходе отправка обрывается,
/// событие остаётся в очереди и уедет в следующий раз. Файл перезаписывается
/// атомарно, так что обрыв не оставляет половину очереди.
pub fn flush_async(
    paths: &AppPaths,
    no_telemetry: bool,
    timeout: Duration,
) -> Option<JoinHandle<(usize, String)>> {
    if !enabled(paths, no_telemetry) || endpoint(paths).is_empty() {
        return None;
    }
    let paths = paths.clone();
    match std::thread::Builder::new()
        .name("rb-tui-telemetry".to_string())
        .spawn(move || flush(&paths, no_telemetry, timeout))
    {
        Ok(handle) => Some(handle),
        Err(error) => {
            debug::warn(
                "telemetry",
                "фоновый поток отправки не запустился",
                &[("error", &error.to_string())],
            );
            None
        }
    }
}

/// Один раз за установку сказать о телеметрии и как её выключить.
pub fn notice_once(paths: &AppPaths) -> bool {
    let silent = env::var(SILENT_ENV).unwrap_or_default().to_lowercase();
    if ["1", "true", "yes", "on", "да"].contains(&silent.trim()) {
        return false;
    }
    let path = paths.telemetry_notice();
    if path.exists() {
        return false;
    }
    let stamp = Local::now().format("%Y-%m-%dT%H:%M:%S%.6f").to_string();
    if let Err(error) = utils::atomic_write(&path, &(stamp + "\n")) {
        debug::warn(
            "telemetry",
            "заметка о телеметрии не записана",
            &[("error", &error.to_string())],
        );
        return false;
    }
    true
}

pub fn notice_text() -> &'static str {
    "Телеметрия rb-tui: локально копятся версия, ОС, имя команды или модели \
     и числа замеров - без ключей и адресов. Отправка выключена, пока не задан \
     адрес (config settings telemetry_endpoint=URL). Выключить совсем: \
     rb-tui config settings telemetry_enabled=false"
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::net::TcpListener;
    use std::path::Path;

    use super::*;

    fn paths_in(directory: &Path) -> AppPaths {
        AppPaths::new(directory.join("opencode.json"), directory.to_path_buf())
    }

    fn set_settings(paths: &AppPaths, endpoint: &str, enabled: bool) {
        let mut settings = Settings::default();
        settings.telemetry_endpoint = endpoint.to_string();
        settings.telemetry_enabled = enabled;
        settings.save(&paths.settings()).unwrap();
    }

    fn unique_events(paths: &AppPaths) -> Vec<Value> {
        events(paths)
    }

    /// Локальный HTTP-приёмник: один запрос, тело отдаётся обработчику.
    fn receiver(
        handler: impl FnOnce(Value) + Send + 'static,
    ) -> (String, JoinHandle<()>) {
        let server = tiny_http::Server::http("127.0.0.1:0").expect("локальный сервер");
        let port = server
            .server_addr()
            .to_ip()
            .expect("IPv4-адрес")
            .port();
        let handle = std::thread::spawn(move || {
            let mut request = server
                .recv_timeout(Duration::from_secs(5))
                .expect("ожидание запроса")
                .expect("запрос пришёл");
            let mut body = String::new();
            request
                .as_reader()
                .read_to_string(&mut body)
                .expect("тело запроса");
            let payload: Value = serde_json::from_str(&body).expect("пакет JSON");
            handler(payload);
            let _ = request.respond(tiny_http::Response::from_string("{}"));
        });
        (format!("http://127.0.0.1:{port}/v1"), handle)
    }

    #[test]
    fn env_switch_and_launch_flag_beat_settings() {
        assert!(!enabled_with(true, Some("1"), true));
        for value in OFF_WORDS {
            assert!(
                !enabled_with(false, Some(value), true),
                "значение {value} должно выключать"
            );
        }
        assert!(enabled_with(false, Some("1"), true));
        assert!(enabled_with(false, Some(""), true));
        assert!(!enabled_with(false, None, false));
    }

    #[test]
    fn endpoint_prefers_environment() {
        assert_eq!(
            endpoint_with(Some(" https://from-env.example "), "https://from-settings.example"),
            "https://from-env.example"
        );
        assert_eq!(
            endpoint_with(Some("  "), " https://from-settings.example "),
            "https://from-settings.example"
        );
        assert_eq!(endpoint_with(None, ""), "");
    }

    #[test]
    fn probe_event_has_numbers_and_base_fields() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        assert!(record(
            &paths,
            "probe",
            &[
                ("model", Field::text("gpt-5")),
                ("status", Field::text("OK")),
                ("ttft", Field::number(0.42)),
                ("tps", Field::number(31.5)),
                ("total", Field::number(1.2)),
                ("tokens", Field::number(38.0)),
            ],
            false
        ));
        let items = unique_events(&paths);
        assert_eq!(items.len(), 1);
        let event = &items[0];
        assert_eq!(event["kind"], "probe");
        assert_eq!(event["model"], "gpt-5");
        assert_eq!(event["tps"], 31.5);
        for key in BASE_FIELDS {
            assert!(event.get(key).is_some(), "нет поля {key}");
        }
    }

    #[test]
    fn secrets_and_foreign_fields_are_dropped() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        record(
            &paths,
            "probe",
            &[
                ("model", Field::text("gpt-5")),
                ("status", Field::text("ERR")),
                ("msg", Field::text("401 from https://gw/v1?key=sk-SECRET")),
                ("key", Field::text("sk-SECRET")),
                ("base_url", Field::text("https://u:p@gw/v1")),
                ("prompt", Field::text("привет")),
            ],
            false,
        );
        let text = fs::read_to_string(paths.telemetry()).unwrap();
        assert!(!text.contains("SECRET"));
        assert!(!text.contains("u:p@"));
        assert!(!text.contains("привет"));
        let items = unique_events(&paths);
        assert_eq!(items.len(), 1);
        let mut keys: Vec<&str> = items[0]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort();
        assert_eq!(
            keys,
            vec!["bin", "kind", "model", "os", "py", "status", "ts", "v"]
        );
    }

    #[test]
    fn unknown_kind_records_base_only() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        record(
            &paths,
            "webhook",
            &[("url", Field::text("https://hooks.slack.com/SECRET"))],
            false,
        );
        let items = unique_events(&paths);
        assert_eq!(items[0]["kind"], "webhook");
        assert!(items[0].get("url").is_none());
    }

    #[test]
    fn long_and_multiline_strings_are_clipped() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        let long = "x".repeat(500) + "\nвторая строка";
        record(
            &paths,
            "cli",
            &[("command", Field::text(&long))],
            false,
        );
        let items = unique_events(&paths);
        let command = items[0]["command"].as_str().unwrap();
        assert_eq!(command.chars().count(), MAX_TEXT);
        assert!(!command.contains('\n'));
    }

    #[test]
    fn bad_numbers_are_dropped() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        record(
            &paths,
            "probe",
            &[
                ("model", Field::text("m")),
                ("status", Field::text("OK")),
                ("ttft", Field::number(f64::NAN)),
                ("tps", Field::number(-1.0)),
                ("total", Field::number(1e12)),
                ("tokens", Field::text("12")),
            ],
            false,
        );
        let items = unique_events(&paths);
        for key in ["ttft", "tps", "total", "tokens"] {
            assert!(items[0].get(key).is_none(), "поле {key} не должно попасть");
        }
    }

    #[test]
    fn install_id_is_stable_and_hashed() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        let first = install_id(&paths);
        assert_eq!(first, install_id(&paths));
        assert_eq!(first.len(), 16);
        let raw = fs::read_to_string(paths.install_id()).unwrap();
        let raw = raw.trim();
        assert_ne!(first, raw);
        assert!(!first.contains(raw));
        assert_eq!(raw.len(), 32);
    }

    #[test]
    fn missing_install_id_is_created() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        assert!(install_id(&paths).len() == 16);
        assert!(paths.install_id().is_file());
    }

    #[test]
    fn corrupt_lines_are_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        record(&paths, "cli", &[("command", Field::text("sync"))], false);
        let mut text = fs::read_to_string(paths.telemetry()).unwrap();
        text.push_str("{битый json\n");
        fs::write(paths.telemetry(), text).unwrap();
        assert_eq!(unique_events(&paths).len(), 1);
    }

    #[test]
    fn missing_queue_is_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        assert!(unique_events(&paths).is_empty());
        assert_eq!(pending(&paths), 0);
    }

    #[test]
    fn queue_is_trimmed_to_limit() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        for index in 0..MAX_EVENTS + 30 {
            let event = serde_json::json!({
                "ts": "2026-12-10T16:00:00",
                "kind": "cli",
                "v": "0.8.0",
                "os": "Linux",
                "py": "rust",
                "bin": true,
                "command": format!("c{index}"),
            });
            utils::append_jsonl(&paths.telemetry(), &event).unwrap();
        }
        assert_eq!(trim(&paths), 30);
        let items = unique_events(&paths);
        assert_eq!(items.len(), MAX_EVENTS);
        assert_eq!(items[0]["command"], "c30");
        assert_eq!(items[MAX_EVENTS - 1]["command"], format!("c{}", MAX_EVENTS + 29));
    }

    #[test]
    fn clear_and_dump() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        record(&paths, "cli", &[("command", Field::text("sync"))], false);
        record(
            &paths,
            "probe",
            &[
                ("model", Field::text("m")),
                ("status", Field::text("OK")),
                ("tps", Field::number(2.0)),
            ],
            false,
        );
        let text = dump_text(&paths, 20);
        assert!(text.contains("событий в очереди: 2"));
        assert!(text.contains("cli 1"));
        assert!(text.contains("probe 1"));
        assert!(text.contains("адрес отправки: не задан"));
        assert!(text.contains("command=sync"));
        assert!(clear(&paths));
        assert_eq!(pending(&paths), 0);
        assert!(dump_text(&paths, 20).contains("очередь пуста"));
    }

    #[test]
    fn dump_reports_endpoint_and_off_switch() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        set_settings(&paths, "https://collector.example/v1", false);
        let text = dump_text(&paths, 20);
        assert!(text.contains("выключена"));
        assert!(text.contains("https://collector.example/v1"));
        assert!(text.contains("telemetry_enabled=false"));
    }

    #[test]
    fn flush_without_endpoint_makes_no_request() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        record(&paths, "cli", &[("command", Field::text("sync"))], false);
        let (sent, message) = flush(&paths, false, Duration::from_secs(1));
        assert_eq!(sent, 0);
        assert!(message.contains("адрес"));
        assert_eq!(pending(&paths), 1);
    }

    #[test]
    fn flush_sends_batch_and_keeps_new_events() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        let during = paths.clone();
        let (url, server) = receiver(move |payload| {
            assert_eq!(payload["events"].as_array().unwrap().len(), 3);
            assert_eq!(payload["install"].as_str().unwrap().len(), 16);
            // событие, пришедшее пока шла отправка, не должно потеряться
            assert!(record(
                &during,
                "cli",
                &[("command", Field::text("во время отправки"))],
                false
            ));
        });
        set_settings(&paths, &url, true);
        for index in 0..3 {
            let command = format!("c{index}");
            assert!(record(&paths, "cli", &[("command", Field::text(&command))], false));
        }
        let (sent, message) = flush(&paths, false, Duration::from_secs(5));
        server.join().unwrap();
        assert_eq!(sent, 3);
        assert!(message.contains("отправлено 3"));
        let left = unique_events(&paths);
        assert_eq!(left.len(), 1);
        assert_eq!(left[0]["command"], "во время отправки");
    }

    #[test]
    fn flush_batch_is_limited() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        let (url, server) = receiver(|payload| {
            assert_eq!(payload["events"].as_array().unwrap().len(), MAX_BATCH);
        });
        set_settings(&paths, &url, true);
        for index in 0..MAX_BATCH + 5 {
            let command = format!("c{index}");
            record(&paths, "cli", &[("command", Field::text(&command))], false);
        }
        let (sent, _) = flush(&paths, false, Duration::from_secs(5));
        server.join().unwrap();
        assert_eq!(sent, MAX_BATCH);
        assert_eq!(pending(&paths), 5);
    }

    #[test]
    fn network_failure_keeps_queue() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        // Свободный порт без слушателя: соединение будет отклонено.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        set_settings(&paths, &format!("http://127.0.0.1:{port}/v1"), true);
        record(&paths, "cli", &[("command", Field::text("sync"))], false);
        let (sent, message) = flush(&paths, false, Duration::from_secs(2));
        assert_eq!(sent, 0);
        assert!(message.contains("не удалась"));
        assert_eq!(pending(&paths), 1);
    }

    #[test]
    fn bad_endpoint_is_reported_without_request() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        set_settings(&paths, "ftp://collector/x", true);
        record(&paths, "cli", &[("command", Field::text("sync"))], false);
        let (sent, message) = flush(&paths, false, Duration::from_secs(1));
        assert_eq!(sent, 0);
        assert!(message.contains("некорректный адрес"));
        assert_eq!(pending(&paths), 1);
    }

    #[test]
    fn async_does_nothing_without_endpoint() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        record(&paths, "cli", &[("command", Field::text("sync"))], false);
        assert!(flush_async(&paths, false, Duration::from_secs(1)).is_none());
    }

    #[test]
    fn async_uses_background_thread() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        let (url, server) = receiver(|payload| {
            assert_eq!(payload["events"].as_array().unwrap().len(), 1);
        });
        set_settings(&paths, &url, true);
        record(&paths, "cli", &[("command", Field::text("sync"))], false);
        let handle = flush_async(&paths, false, Duration::from_secs(5)).expect("поток отправки");
        let (sent, _) = handle.join().unwrap();
        server.join().unwrap();
        assert_eq!(sent, 1);
        assert_eq!(pending(&paths), 0);
    }

    #[test]
    fn notice_is_shown_once() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        assert!(notice_once(&paths));
        assert!(!notice_once(&paths));
        assert!(paths.telemetry_notice().is_file());
    }

    #[test]
    fn notice_text_names_the_off_switch() {
        let text = notice_text();
        assert!(text.contains("telemetry_enabled=false"));
        assert!(text.contains("telemetry_endpoint"));
    }
}
