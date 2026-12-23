//! Кеш каталога ИИШКО IDE: поиск, разбор и нормализация моделей.
//!
//! Порт `rb_tui/ide.py`. IDE кладёт полный каталог в `models-cache.json`;
//! rb-tui читает только его и никогда не трогает ключи и device-токены.
//! Формат кеша менялся, поэтому поддерживаются список, `{"data": [...]}`,
//! `{"models": [...]}` и словарь провайдеров с `models`.

use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::catalog::{CatalogMeta, ModelDetail};
use crate::debug;
use crate::paths;

/// Переменная с корнем данных IDE.
pub const IDE_HOME_ENV: &str = "IISHKO_HOME";
/// Переменная с явным путём к кешу или его каталогу.
pub const IDE_CACHE_ENV: &str = "RB_TUI_IDE_CACHE";
/// Кеш с полным каталогом весит десятки килобайт; потолок защищает от
/// случайного `--ide-cache` на огромный файл.
pub const MAX_CACHE_BYTES: u64 = 32 * 1024 * 1024;
/// Подкаталоги состояния IDE, где встречается кеш.
pub const STATE_DIRS: [&str; 2] = ["userdata", "dev"];

/// Корень данных ИИШКО IDE: `IISHKO_HOME` или `~/.iishko-ide`.
pub fn ide_home(env: &HashMap<String, String>, home: &Path) -> PathBuf {
    match env.get(IDE_HOME_ENV) {
        Some(value) if !value.trim().is_empty() => paths::expand_path(value.trim(), home, env),
        _ => home.join(".iishko-ide"),
    }
}

/// Возможные пути `models-cache.json` в порядке приоритета.
pub fn cache_candidates(env: &HashMap<String, String>, home: &Path) -> Vec<PathBuf> {
    if let Some(explicit) = env.get(IDE_CACHE_ENV) {
        let explicit = explicit.trim();
        if !explicit.is_empty() {
            let path = paths::expand_path(explicit, home, env);
            if path.is_dir() {
                return vec![
                    path.join("iishko").join("models-cache.json"),
                    path.join("models-cache.json"),
                ];
            }
            return vec![path];
        }
    }
    let base = ide_home(env, home);
    STATE_DIRS
        .iter()
        .map(|state| {
            base.join(state)
                .join("iishko")
                .join("models-cache.json")
        })
        .collect()
}

fn mtime(path: &Path) -> Option<f64> {
    fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|delta| delta.as_secs_f64())
}

/// Первый существующий кеш; при нескольких берём самый свежий.
pub fn discover_cache(env: &HashMap<String, String>, home: &Path) -> Option<PathBuf> {
    let mut best: Option<(f64, PathBuf)> = None;
    for path in cache_candidates(env, home) {
        if !path.is_file() {
            continue;
        }
        let stamp = mtime(&path).unwrap_or(-1.0);
        if best.as_ref().map(|(old, _)| stamp > *old).unwrap_or(true) {
            best = Some((stamp, path));
        }
    }
    best.map(|(_, path)| path)
}

fn read_json(path: &Path) -> Result<Value, &'static str> {
    let file = fs::File::open(path).map_err(|_| "OSError")?;
    let mut raw = Vec::new();
    file.take(MAX_CACHE_BYTES + 1)
        .read_to_end(&mut raw)
        .map_err(|_| "OSError")?;
    if raw.len() as u64 > MAX_CACHE_BYTES {
        return Err("ValueError");
    }
    let raw = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&raw);
    serde_json::from_slice(raw).map_err(|_| "JSONDecodeError")
}

fn positive_int(value: Option<&Value>) -> Option<u64> {
    match value {
        Some(Value::Number(number)) => number.as_u64().filter(|value| *value > 0),
        _ => None,
    }
}

/// Python-истинность JSON-значения: пустые строки, нули, `false` и `null` ложны.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().map(|value| value != 0.0).unwrap_or(false),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

fn non_blank(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

/// Одна запись каталога → компактная модель или `None`.
pub fn normalize(item: &Value, fallback_provider: &str) -> Option<ModelDetail> {
    let object = item.as_object()?;
    let id = object.get("id").and_then(Value::as_str)?.trim();
    if id.is_empty() || id.chars().count() > 200 {
        return None;
    }
    let name = non_blank(object.get("name")).unwrap_or(id);
    let provider = non_blank(object.get("provider"))
        .or_else(|| non_blank(object.get("owned_by")))
        .unwrap_or(fallback_provider);

    let mut input = Vec::new();
    let modalities = object
        .get("input")
        .filter(|value| truthy(Some(value)))
        .or_else(|| object.get("input_modalities"));
    if let Some(Value::Array(items)) = modalities {
        for item in items {
            if let Some(text) = item.as_str() {
                if text == "text" || text == "image" {
                    input.push(text.to_string());
                }
            }
        }
    }

    let base_url = object
        .get("baseUrl")
        .filter(|value| truthy(Some(value)))
        .or_else(|| object.get("base_url"))
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_string);

    let context_window = positive_int(
        object
            .get("contextWindow")
            .filter(|value| truthy(Some(value)))
            .or_else(|| object.get("context_length")),
    );
    let max_tokens = positive_int(
        object
            .get("maxTokens")
            .filter(|value| truthy(Some(value)))
            .or_else(|| object.get("max_output_tokens")),
    );

    Some(ModelDetail {
        id: id.to_string(),
        name: name.to_string(),
        provider: provider.to_string(),
        context_window,
        max_tokens,
        input,
        base_url,
        reasoning: truthy(object.get("reasoning")),
    })
}

struct Entry {
    fetched_at: Option<f64>,
    models: Vec<Value>,
}

fn stamp_of(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64)
}

/// Достать записи `{fetchedAt, models}` из любого поддерживаемого формата.
fn cache_entries(payload: &Value) -> Vec<Entry> {
    match payload {
        Value::Array(items) => vec![Entry {
            fetched_at: None,
            models: items.clone(),
        }],
        Value::Object(map) => {
            if let Some(Value::Array(items)) = map.get("data") {
                return vec![Entry {
                    fetched_at: None,
                    models: items.clone(),
                }];
            }
            if let Some(Value::Array(items)) = map.get("models") {
                return vec![Entry {
                    fetched_at: stamp_of(map.get("fetchedAt")),
                    models: items.clone(),
                }];
            }
            let mut entries = Vec::new();
            for value in map.values() {
                let Some(object) = value.as_object() else {
                    continue;
                };
                let Some(Value::Array(items)) = object.get("models") else {
                    continue;
                };
                entries.push(Entry {
                    fetched_at: stamp_of(object.get("fetchedAt")),
                    models: items.clone(),
                });
            }
            entries
        }
        _ => Vec::new(),
    }
}

/// Разобрать JSON кеша IDE или выгрузки API.
///
/// Возвращает `(details, fetched_at)`; при дублях выигрывает запись с более
/// свежим `fetchedAt`, иначе последняя встреченная.
pub fn parse_catalog(payload: &Value) -> (Vec<ModelDetail>, Option<f64>) {
    let mut best: HashMap<String, (f64, ModelDetail)> = HashMap::new();
    let mut fetched_at: Option<f64> = None;
    for entry in cache_entries(payload) {
        if let Some(stamp) = entry.fetched_at {
            if fetched_at.map(|old| stamp > old).unwrap_or(true) {
                fetched_at = Some(stamp);
            }
        }
        let stamp = entry.fetched_at.unwrap_or(0.0);
        for item in &entry.models {
            let Some(model) = normalize(item, "iishko") else {
                continue;
            };
            let replace = match best.get(&model.id) {
                None => true,
                Some((old, _)) => stamp >= *old,
            };
            if replace {
                best.insert(model.id.clone(), (stamp, model));
            }
        }
    }
    let mut details: Vec<ModelDetail> = best.into_iter().map(|(_, (_, model))| model).collect();
    details.sort_by(|a, b| a.id.to_lowercase().cmp(&b.id.to_lowercase()));
    (details, fetched_at)
}

/// Прочитать каталог из кеша IDE.
///
/// Метаданные содержат путь, время правки файла и `fetchedAt` из кеша.
pub fn load_catalog(
    path: Option<&Path>,
    env: &HashMap<String, String>,
    home: &Path,
) -> Result<(Vec<ModelDetail>, CatalogMeta), String> {
    let target = match path {
        Some(path) => paths::expand_path(&path.to_string_lossy(), home, env),
        None => discover_cache(env, home).ok_or_else(|| {
            let searched = cache_candidates(env, home)
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            format!("кеш IDE не найден (искал: {searched})")
        })?,
    };
    if !target.is_file() {
        return Err(format!("кеш IDE не найден: {}", target.display()));
    }

    let payload = read_json(&target).map_err(|kind| {
        debug::warn(
            "ide",
            &format!("не разобрал кеш {}: {kind}", target.display()),
            &[],
        );
        format!("не смог разобрать {}: {kind}", target.display())
    })?;
    let (details, fetched_at) = parse_catalog(&payload);
    if details.is_empty() {
        return Err(format!("в {} нет моделей", target.display()));
    }

    let mtime = mtime(&target);
    let age_seconds = mtime.map(|stamp| {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|delta| delta.as_secs_f64())
            .unwrap_or(0.0);
        (now - stamp).max(0.0) as u64
    });
    let meta = CatalogMeta::ide(Some(target), mtime, age_seconds, fetched_at);
    Ok((details, meta))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::HashMap;

    fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    fn cache_payload(ids: &[&str]) -> Value {
        json!({"key": {
            "fetchedAt": 1000,
            "models": ids.iter().map(|id| json!({
                "id": id,
                "name": id.to_uppercase(),
                "provider": "iishko",
                "contextWindow": 128000,
                "maxTokens": 8192,
                "input": ["text", "image"],
                "reasoning": true,
            })).collect::<Vec<_>>(),
        }})
    }

    #[test]
    fn normalize_requires_string_id() {
        assert!(normalize(&json!({"name": "нет id"}), "iishko").is_none());
        assert!(normalize(&json!({"id": "   "}), "iishko").is_none());
        assert!(normalize(&json!(null), "iishko").is_none());
        let long = "м".repeat(201);
        assert!(normalize(&json!({"id": long}), "iishko").is_none());
    }

    #[test]
    fn normalize_fills_defaults_and_aliases() {
        let model = normalize(
            &json!({
                "id": "a-model",
                "context_length": 64000,
                "max_output_tokens": 4096,
                "input_modalities": ["text", "audio", "image"],
                "base_url": "https://x/v1",
                "reasoning": 1,
            }),
            "iishko",
        )
        .unwrap();
        assert_eq!(model.name, "a-model");
        assert_eq!(model.provider, "iishko");
        assert_eq!(model.context_window, Some(64000));
        assert_eq!(model.max_tokens, Some(4096));
        assert_eq!(model.input, vec!["text".to_string(), "image".to_string()]);
        assert_eq!(model.base_url.as_deref(), Some("https://x/v1"));
        assert!(model.reasoning);
    }

    #[test]
    fn normalize_skips_booleans_and_zero_sizes() {
        let model = normalize(
            &json!({"id": "m", "contextWindow": true, "maxTokens": 0, "reasoning": false}),
            "iishko",
        )
        .unwrap();
        assert_eq!(model.context_window, None);
        assert_eq!(model.max_tokens, None);
        assert!(!model.reasoning);
    }

    #[test]
    fn parse_catalog_sorts_and_keeps_newest_duplicate() {
        let payload = json!({
            "old": {"fetchedAt": 10, "models": [{"id": "b-model", "name": "old"}]},
            "new": {"fetchedAt": 20, "models": [
                {"id": "b-model", "name": "new"},
                {"id": "a-model"},
            ]},
        });
        let (details, fetched_at) = parse_catalog(&payload);
        assert_eq!(fetched_at, Some(20.0));
        assert_eq!(
            details.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec!["a-model", "b-model"]
        );
        assert_eq!(details[1].name, "new");
    }

    #[test]
    fn parse_catalog_reads_api_export_and_plain_list() {
        let (details, fetched_at) =
            parse_catalog(&json!({"data": [{"id": "x", "owned_by": "vendor"}]}));
        assert_eq!(details.len(), 1);
        assert_eq!(details[0].provider, "vendor");
        assert!(fetched_at.is_none());

        let (details, _) = parse_catalog(&json!([{"id": "y"}]));
        assert_eq!(details[0].id, "y");
    }

    #[test]
    fn candidates_use_explicit_file_and_directory() {
        let home = Path::new("/home/me");
        let file = cache_candidates(&env(&[("RB_TUI_IDE_CACHE", "/tmp/cache.json")]), home);
        assert_eq!(file, vec![PathBuf::from("/tmp/cache.json")]);

        let tmp = tempfile::tempdir().unwrap();
        let dir = cache_candidates(
            &env(&[("RB_TUI_IDE_CACHE", tmp.path().to_str().unwrap())]),
            home,
        );
        assert_eq!(dir[0], tmp.path().join("iishko").join("models-cache.json"));
        assert_eq!(dir[1], tmp.path().join("models-cache.json"));
    }

    #[test]
    fn home_defaults_to_iishko_ide() {
        let home = Path::new("/home/me");
        assert_eq!(ide_home(&env(&[]), home), home.join(".iishko-ide"));
        assert_eq!(
            ide_home(&env(&[("IISHKO_HOME", "~/data/ide")]), home),
            home.join("data").join("ide")
        );
    }

    #[test]
    fn discover_cache_prefers_newest() {
        let tmp = tempfile::tempdir().unwrap();
        let nested = tmp.path().join("iishko");
        fs::create_dir_all(&nested).unwrap();
        let older = nested.join("models-cache.json");
        let newer = tmp.path().join("models-cache.json");
        fs::write(&older, "{}").unwrap();
        fs::write(&newer, "{}").unwrap();
        let old_time = SystemTime::now() - std::time::Duration::from_secs(60);
        fs::File::options()
            .write(true)
            .open(&older)
            .unwrap()
            .set_modified(old_time)
            .unwrap();
        let env = env(&[("RB_TUI_IDE_CACHE", tmp.path().to_str().unwrap())]);
        assert_eq!(discover_cache(&env, tmp.path()), Some(newer));
    }

    #[test]
    fn load_catalog_reports_missing_and_empty() {
        let missing = Path::new("/missing/models-cache.json");
        let error =
            load_catalog(Some(missing), &env(&[]), Path::new("/home/me")).unwrap_err();
        assert!(error.contains("не найден"));

        let tmp = tempfile::tempdir().unwrap();
        let empty = tmp.path().join("models-cache.json");
        fs::write(&empty, r#"{"models": []}"#).unwrap();
        let error = load_catalog(Some(&empty), &env(&[]), tmp.path()).unwrap_err();
        assert!(error.contains("нет моделей"));
    }

    #[test]
    fn load_catalog_reports_parse_error() {
        let tmp = tempfile::tempdir().unwrap();
        let broken = tmp.path().join("models-cache.json");
        fs::write(&broken, "{ не json").unwrap();
        let error = load_catalog(Some(&broken), &env(&[]), tmp.path()).unwrap_err();
        assert!(error.contains("не смог разобрать"));
        assert!(error.contains("JSONDecodeError"));
    }

    #[test]
    fn load_catalog_returns_meta_and_details() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("models-cache.json");
        fs::write(&path, cache_payload(&["b-model", "a-model"]).to_string()).unwrap();
        let (details, meta) = load_catalog(Some(&path), &env(&[]), tmp.path()).unwrap();
        assert_eq!(details.len(), 2);
        assert_eq!(details[0].id, "a-model");
        assert_eq!(details[0].context_window, Some(128000));
        assert_eq!(meta.path.as_deref(), Some(path.as_path()));
        assert_eq!(meta.fetched_at, Some(1000.0));
        assert!(meta.age_seconds.is_some());
    }
}
