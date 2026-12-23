//! Доступ к API ReformBoss: ключ, базовый адрес и каталог моделей.
//!
//! Порт `rb_tui/api.py`. Ключ читается из трёх мест по порядку: значение в
//! конфиге OpenCode (`apiKey`, включая `{file:...}` и `{env:VAR}`), переменная
//! окружения `REFORMBOSS_API_KEY` и сохранённый ключ в кеше rb-tui. Сетевые
//! ошибки возвращаются строкой в формате `HTTP <код>`, как в Python-версии,
//! чтобы CLI показывал тот же текст.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;
use std::time::Duration;

use serde_json::{Map, Value};

use crate::debug;
use crate::http;
use crate::utils;

/// Адрес API по умолчанию.
pub const DEFAULT_BASE: &str = "https://api.reformboss.com/v1";
/// Таймаут обычного JSON-запроса, секунды.
pub const HTTP_TIMEOUT: Duration = Duration::from_secs(25);
/// Таймаут запроса каталога, секунды: список моделей большой.
pub const CATALOG_TIMEOUT: Duration = Duration::from_secs(20);

const FILE_PREFIX: &str = "{file:";
const ENV_PREFIX: &str = "{env:";

/// Каталог API: идентификаторы и владельцы моделей.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ApiCatalog {
    pub models: Vec<String>,
    pub owned: BTreeMap<String, String>,
}

/// `baseURL` и ключ: конфиг → переменные окружения → сохранённый ключ.
///
/// Одна точка правды для CLI и фонового агента. `cache` - каталог кеша
/// rb-tui, где лежит сохранённый ключ (`utils::load_stored_key`).
pub fn base_and_key(settings: &Map<String, Value>, cache: &Path) -> (String, Option<String>) {
    let env = crate::paths::env_map();
    base_and_key_with(settings, cache, &env)
}

/// Вариант `base_and_key` с явным окружением: нужен тестам.
pub fn base_and_key_with(
    settings: &Map<String, Value>,
    cache: &Path,
    env: &HashMap<String, String>,
) -> (String, Option<String>) {
    let base = settings
        .get("baseURL")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_string)
        .or_else(|| {
            env.get("REFORMBOSS_API_BASE_URL")
                .map(String::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_else(|| DEFAULT_BASE.to_string());
    let key = api_key_with(settings, env, &crate::paths::home_dir(env))
        .or_else(|| {
            env.get("REFORMBOSS_API_KEY")
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
        })
        .or_else(|| utils::load_stored_key(cache))
        .filter(|value| !value.trim().is_empty());
    (base.trim_end_matches('/').to_string(), key)
}

/// Ключ из `apiKey` конфига. Поддерживаются выгрузка в файл и `{env:VAR}`.
pub fn api_key(settings: &Map<String, Value>) -> Option<String> {
    let env = crate::paths::env_map();
    let home = crate::paths::home_dir(&env);
    api_key_with(settings, &env, &home)
}

/// Вариант `api_key` с явным окружением и домашним каталогом.
pub fn api_key_with(
    settings: &Map<String, Value>,
    env: &HashMap<String, String>,
    home: &Path,
) -> Option<String> {
    let key = settings.get("apiKey").and_then(Value::as_str)?.trim();
    if key.is_empty() {
        return None;
    }
    if let Some(path) = parse_file_ref(key) {
        let expanded = crate::paths::expand_path(&path, home, env);
        return read_key_file(&expanded);
    }
    if let Some(name) = parse_env_ref(key) {
        return env
            .get(&name)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
    }
    Some(key.to_string())
}

/// Значение `{file:...}` как путь (без разворота `~` и переменных).
pub fn parse_file_ref(key: &str) -> Option<String> {
    let rest = key.strip_prefix(FILE_PREFIX)?;
    let end = rest.rfind('}')?;
    let path = rest[..end].trim();
    if path.is_empty() {
        return None;
    }
    Some(path.to_string())
}

/// Имя переменной из `{env:VAR}`, если ссылка корректна.
pub fn parse_env_ref(key: &str) -> Option<String> {
    let rest = key.strip_prefix(ENV_PREFIX)?;
    let mut name = String::new();
    for ch in rest.chars() {
        if ch == '}' {
            return if name.is_empty() { None } else { Some(name) };
        }
        let valid = ch.is_ascii_alphabetic() || ch == '_' || (!name.is_empty() && ch.is_ascii_digit());
        if !valid {
            return None;
        }
        name.push(ch);
    }
    None
}

fn read_key_file(path: &Path) -> Option<String> {
    // Блокнот сохраняет UTF-8 с BOM: без его снятия BOM уедет в заголовок.
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) => {
            debug::warn(
                "api",
                &format!("не прочитал файл ключа {}: {error}", path.display()),
                &[],
            );
            return None;
        }
    };
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => {
            debug::warn(
                "api",
                &format!("файл ключа {} не UTF-8: {error}", path.display()),
                &[],
            );
            return None;
        }
    };
    let key = text.trim();
    if key.is_empty() {
        None
    } else {
        Some(key.to_string())
    }
}

/// GET (или POST при `data`) и разбор JSON с таймаутом по умолчанию.
pub fn http_json(url: &str, key: Option<&str>, data: Option<&Value>) -> Result<Value, String> {
    http_json_with_timeout(url, key, data, HTTP_TIMEOUT)
}

/// Вариант `http_json` с явным таймаутом.
pub fn http_json_with_timeout(
    url: &str,
    key: Option<&str>,
    data: Option<&Value>,
    timeout: Duration,
) -> Result<Value, String> {
    http::check_url(url).map_err(|error| error.to_string())?;
    let mut headers: Vec<(&str, &str)> = vec![("Content-Type", "application/json")];
    let auth = http::bearer(key);
    if let Some(auth) = auth.as_deref() {
        headers.push(("Authorization", auth));
    }
    match data {
        Some(body) => {
            let (_, text) =
                http::post_json(url, &headers, body, timeout).map_err(|error| describe(&error))?;
            serde_json::from_str(&text)
                .map_err(|_| "JSONDecodeError".to_string())
        }
        None => http::get_json(url, &headers, timeout).map_err(|error| describe(&error)),
    }
}

fn describe(error: &http::HttpError) -> String {
    match error.status {
        Some(code) => format!("HTTP {code}"),
        None => error.message.clone(),
    }
}

/// Получить каталог моделей из API.
pub fn fetch_catalog(base: &str, key: &str) -> Result<ApiCatalog, String> {
    let base = base.trim_end_matches('/');
    fetch_catalog_with(base, key, |url, key| {
        http_json_with_timeout(url, key, None, CATALOG_TIMEOUT)
    })
}

/// Разбор ответа `GET /models` без сети: загрузчик задаёт вызывающий код.
pub fn fetch_catalog_with(
    base: &str,
    key: &str,
    load: impl FnOnce(&str, Option<&str>) -> Result<Value, String>,
) -> Result<ApiCatalog, String> {
    let url = format!("{}/models", base.trim_end_matches('/'));
    let payload = load(&url, Some(key))?;
    let data = payload
        .get("data")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut models = Vec::new();
    let mut owned = BTreeMap::new();
    for item in data {
        let Some(id) = item.get("id").and_then(Value::as_str) else {
            continue;
        };
        if id.is_empty() {
            continue;
        }
        models.push(id.to_string());
        let owner = item
            .get("owned_by")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        owned.insert(id.to_string(), owner);
    }
    models.sort();
    Ok(ApiCatalog { models, owned })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn settings(pairs: Value) -> Map<String, Value> {
        pairs.as_object().cloned().unwrap_or_default()
    }

    fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    #[test]
    fn base_and_key_follows_priority() {
        let tmp = tempfile::tempdir().unwrap();
        let config = settings(json!({"baseURL": "https://config.test/v1/"}));
        let env = env(&[
            ("REFORMBOSS_API_BASE_URL", "https://env.test/v1"),
            ("REFORMBOSS_API_KEY", " env-key "),
        ]);
        let (base, key) = base_and_key_with(&config, tmp.path(), &env);
        assert_eq!(base, "https://config.test/v1");
        assert_eq!(key.as_deref(), Some("env-key"));

        let empty = Map::new();
        let (base, key) = base_and_key_with(&empty, tmp.path(), &env);
        assert_eq!(base, "https://env.test/v1");
        assert_eq!(key.as_deref(), Some("env-key"));
    }

    #[test]
    fn base_falls_back_to_default() {
        let tmp = tempfile::tempdir().unwrap();
        let (base, key) = base_and_key_with(&Map::new(), tmp.path(), &env(&[]));
        assert_eq!(base, DEFAULT_BASE);
        assert!(key.is_none());
    }

    #[test]
    fn file_key_strips_bom_and_whitespace() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("key.txt");
        fs::write(&path, b"\xEF\xBB\xBFsk-test\r\n").unwrap();
        let config = settings(json!({"apiKey": format!("{{file:{}}}", path.display())}));
        let key = api_key_with(&config, &env(&[]), tmp.path());
        assert_eq!(key.as_deref(), Some("sk-test"));
    }

    #[test]
    fn missing_file_key_gives_none() {
        let missing = settings(json!({"apiKey": "{file:/nope/key.txt}"}));
        let tmp = tempfile::tempdir().unwrap();
        assert!(api_key_with(&missing, &env(&[]), tmp.path()).is_none());
    }

    #[test]
    fn env_reference_is_resolved() {
        let config = settings(json!({"apiKey": "{env:MY_KEY}"}));
        let env_map = env(&[("MY_KEY", " secret ")]);
        let home = Path::new("/home/me");
        assert_eq!(
            api_key_with(&config, &env_map, home).as_deref(),
            Some("secret")
        );
        assert!(api_key_with(&config, &env(&[]), home).is_none());
        assert_eq!(parse_env_ref("{env:9BAD}"), None);
        assert_eq!(parse_env_ref("{env:A_1}"), Some("A_1".to_string()));
    }

    #[test]
    fn plain_key_is_returned_as_is() {
        let config = settings(json!({"apiKey": " sk-plain "}));
        assert_eq!(
            api_key_with(&config, &env(&[]), Path::new("/home/me")).as_deref(),
            Some("sk-plain")
        );
        let blank = settings(json!({"apiKey": "  "}));
        assert!(api_key_with(&blank, &env(&[]), Path::new("/home/me")).is_none());
    }

    #[test]
    fn file_reference_parsing() {
        assert_eq!(
            parse_file_ref("{file:~/keys/rb.txt}"),
            Some("~/keys/rb.txt".to_string())
        );
        assert_eq!(parse_file_ref("{file:}"), None);
        assert_eq!(parse_file_ref("sk-plain"), None);
    }

    #[test]
    fn fetch_catalog_ignores_malformed_entries() {
        let payload = json!({"data": [
            {"id": "a", "owned_by": "x"},
            {"name": "no id"},
            null,
            {"id": ""},
            {"id": "b"},
        ]});
        let catalog = fetch_catalog_with("https://x/v1/", "k", |url, key| {
            assert_eq!(url, "https://x/v1/models");
            assert_eq!(key, Some("k"));
            Ok(payload.clone())
        })
        .unwrap();
        assert_eq!(catalog.models, vec!["a".to_string(), "b".to_string()]);
        assert_eq!(catalog.owned.get("a").map(String::as_str), Some("x"));
        assert_eq!(catalog.owned.get("b").map(String::as_str), Some("unknown"));
    }

    #[test]
    fn fetch_catalog_reports_http_status() {
        let error = fetch_catalog_with("https://x/v1", "k", |_, _| {
            Err("HTTP 403".to_string())
        })
        .unwrap_err();
        assert_eq!(error, "HTTP 403");
    }
}
