//! Настройки самого rb-tui: JSON в папке кеша.
//!
//! Порт `rb_tui/settings.py`: это не конфиг OpenCode, а поведение инструмента
//! (бэкапы, телеметрия). При порче файла читаются дефолты.

use std::fs;
use std::io;
use std::path::Path;

use serde_json::{Map, Value};

use crate::utils::atomic_write;

pub const KEYS: [&str; 5] = [
    "backups_enabled",
    "backups_keep",
    "backups_days",
    "telemetry_enabled",
    "telemetry_endpoint",
];

const TRUTHY: [&str; 6] = ["1", "true", "yes", "on", "y", "да"];
const FALSY: [&str; 6] = ["0", "false", "no", "off", "n", "нет"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub backups_enabled: bool,
    pub backups_keep: u64,
    pub backups_days: u64,
    pub telemetry_enabled: bool,
    pub telemetry_endpoint: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            // копия конфига перед каждой правкой
            backups_enabled: true,
            // сколько последних бэкапов храним всегда
            backups_keep: 20,
            // старше этого периода удаляем, если их больше keep
            backups_days: 30,
            // без endpoint никуда не уходит
            telemetry_enabled: true,
            telemetry_endpoint: String::new(),
        }
    }
}

impl Settings {
    pub fn load(path: &Path) -> Self {
        let mut merged = Settings::default();
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(_) => return merged,
        };
        let data: Value = match serde_json::from_str(&text) {
            Ok(value) => value,
            Err(_) => return merged,
        };
        let object = match data.as_object() {
            Some(object) => object,
            None => return merged,
        };
        for key in KEYS {
            let Some(value) = object.get(key) else {
                continue;
            };
            match key {
                "backups_enabled" => {
                    if let Some(flag) = value.as_bool() {
                        merged.backups_enabled = flag;
                    }
                }
                "telemetry_enabled" => {
                    if let Some(flag) = value.as_bool() {
                        merged.telemetry_enabled = flag;
                    }
                }
                "backups_keep" => {
                    if let Some(number) = value.as_u64() {
                        merged.backups_keep = number;
                    }
                }
                "backups_days" => {
                    if let Some(number) = value.as_u64() {
                        merged.backups_days = number;
                    }
                }
                "telemetry_endpoint" => {
                    if let Some(text) = value.as_str() {
                        merged.telemetry_endpoint = text.to_string();
                    }
                }
                _ => {}
            }
        }
        merged
    }

    /// Задать одну настройку. Возвращает сообщение или текст ошибки.
    pub fn set_value(&mut self, key: &str, raw: &str) -> Result<String, String> {
        let raw = raw.trim();
        match key {
            "backups_enabled" => {
                self.backups_enabled = parse_bool(key, raw)?;
                Ok(format!("{key} = {}", self.backups_enabled))
            }
            "telemetry_enabled" => {
                self.telemetry_enabled = parse_bool(key, raw)?;
                Ok(format!("{key} = {}", self.telemetry_enabled))
            }
            "backups_keep" => {
                let mut number = parse_count(key, raw)?;
                if number < 3 {
                    number = 3; // пара файлов на случай отката нужнее
                }
                self.backups_keep = number;
                Ok(format!("{key} = {number}"))
            }
            "backups_days" => {
                self.backups_days = parse_count(key, raw)?;
                Ok(format!("{key} = {}", self.backups_days))
            }
            "telemetry_endpoint" => {
                self.telemetry_endpoint = raw.to_string();
                Ok(format!("{key} = {}", self.telemetry_endpoint))
            }
            _ => Err(format!(
                "нет такой настройки: {key} (есть: {})",
                KEYS.join(", ")
            )),
        }
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        let mut map = Map::new();
        map.insert(
            "backups_enabled".to_string(),
            Value::Bool(self.backups_enabled),
        );
        map.insert("backups_keep".to_string(), Value::from(self.backups_keep));
        map.insert("backups_days".to_string(), Value::from(self.backups_days));
        map.insert(
            "telemetry_enabled".to_string(),
            Value::Bool(self.telemetry_enabled),
        );
        map.insert(
            "telemetry_endpoint".to_string(),
            Value::String(self.telemetry_endpoint.clone()),
        );
        let text =
            serde_json::to_string_pretty(&Value::Object(map)).unwrap_or_else(|_| "{}".to_string());
        atomic_write(path, &(text + "\n"))
    }

    pub fn summary_lines(&self) -> Vec<String> {
        let mut lines = vec![
            format!("  backups_days = {}", self.backups_days),
            format!("  backups_enabled = {}", self.backups_enabled),
            format!("  backups_keep = {}", self.backups_keep),
            format!("  telemetry_enabled = {}", self.telemetry_enabled),
            format!("  telemetry_endpoint = {:?}", self.telemetry_endpoint),
        ];
        lines.push("  менять: rb-tui config settings ключ=значение".to_string());
        lines
    }
}

fn parse_bool(key: &str, raw: &str) -> Result<bool, String> {
    let low = raw.to_lowercase();
    if TRUTHY.contains(&low.as_str()) {
        Ok(true)
    } else if FALSY.contains(&low.as_str()) {
        Ok(false)
    } else {
        Err(format!("значение для {key} не подходит: {raw:?}"))
    }
}

fn parse_count(key: &str, raw: &str) -> Result<u64, String> {
    raw.parse::<i64>()
        .map(|value| value.max(0) as u64)
        .map_err(|_| format!("значение для {key} не подходит: {raw:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_file_gives_defaults() {
        let tmp = tempfile::tempdir().unwrap();
        let settings = Settings::load(&tmp.path().join("settings.json"));
        assert_eq!(settings, Settings::default());
    }

    #[test]
    fn wrong_types_are_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("settings.json");
        fs::write(
            &path,
            r#"{"backups_keep": "много", "backups_days": -5,
                "telemetry_enabled": "yes", "unknown": 1}"#,
        )
        .unwrap();
        let settings = Settings::load(&path);
        assert_eq!(settings.backups_keep, 20);
        assert_eq!(settings.backups_days, 30);
        assert!(settings.telemetry_enabled);
    }

    #[test]
    fn set_value_parses_and_saves() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("settings.json");
        let mut settings = Settings::default();
        assert_eq!(
            settings.set_value("backups_keep", "1").unwrap(),
            "backups_keep = 3"
        );
        assert_eq!(
            settings.set_value("backups_keep", "7").unwrap(),
            "backups_keep = 7"
        );
        assert_eq!(
            settings.set_value("backups_days", "-4").unwrap(),
            "backups_days = 0"
        );
        assert_eq!(
            settings.set_value("telemetry_enabled", "off").unwrap(),
            "telemetry_enabled = false"
        );
        assert_eq!(
            settings
                .set_value("telemetry_endpoint", " https://x.example ")
                .unwrap(),
            "telemetry_endpoint = https://x.example"
        );
        settings.save(&path).unwrap();
        assert_eq!(Settings::load(&path), settings);
    }

    #[test]
    fn unknown_key_and_bad_value_are_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let mut settings = Settings::default();
        assert!(settings
            .set_value("nope", "1")
            .unwrap_err()
            .contains("нет такой"));
        assert!(settings
            .set_value("backups_enabled", "может быть")
            .unwrap_err()
            .contains("не подходит"));
        let path = tmp.path().join("settings.json");
        settings.save(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.ends_with('\n'));
        assert!(text.contains("\"backups_enabled\": true"));
    }
}
