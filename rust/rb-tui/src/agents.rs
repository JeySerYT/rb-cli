//! Фрагменты конфигов для AI-агентов: OpenCode, Claude Code, Codex, aider.
//!
//! Порт `rb_tui/agents.py`. Один каталог моделей превращается в готовый
//! JSON/YAML/TOML или текстовую инструкцию под конкретного агента. Записи
//! каталога сортируются по `id` и схлопываются по дублю, чтобы вывод был
//! детерминированным и не зависел от порядка ответа шлюза.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::api::DEFAULT_BASE;
use crate::catalog::ModelDetail;
use crate::paths;
use crate::utils::atomic_write;

/// V2-пакет провайдера: без него OpenCode угадывает протокол по имени.
pub const OPENCODE_PACKAGE: &str = "@opencode/ai/providers/openai-compatible";

/// ключ -> (подпись, расширение по умолчанию)
pub const TARGETS: [(&str, &str, &str); 10] = [
    ("opencode", "OpenCode (opencode.json / opencode.jsonc)", ".json"),
    ("claude", "Claude Code (~/.claude/settings.json)", ".json"),
    ("codex", "Codex CLI (~/.codex/config.toml)", ".toml"),
    ("continue", "Continue (~/.continue/config.yaml)", ".yaml"),
    ("cline", "Cline (OpenAI Compatible profile)", ".json"),
    ("roo", "Roo Code (OpenAI Compatible profile)", ".json"),
    ("kilo", "Kilo Code (OpenAI Compatible profile)", ".json"),
    ("cursor", "Cursor (custom OpenAI base URL)", ".txt"),
    ("aider", "aider (.aider.conf.yml)", ".yaml"),
    ("openai", "любой OpenAI-совместимый агент", ".json"),
];

/// Одна модель в том виде, в каком её ждут рендеры агентов.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AgentModel {
    pub id: String,
    pub name: String,
    pub provider: String,
    pub context_window: Option<u64>,
    pub max_tokens: Option<u64>,
    pub input: Vec<String>,
    pub reasoning: bool,
}

pub fn targets() -> Vec<&'static str> {
    TARGETS.iter().map(|(key, _, _)| *key).collect()
}

pub fn label(target: &str) -> String {
    TARGETS
        .iter()
        .find(|(key, _, _)| *key == target)
        .map(|(_, label, _)| (*label).to_string())
        .unwrap_or_else(|| target.to_string())
}

pub fn extension(target: &str) -> String {
    TARGETS
        .iter()
        .find(|(key, _, _)| *key == target)
        .map(|(_, _, extension)| (*extension).to_string())
        .unwrap_or_else(|| ".txt".to_string())
}

fn sort_unique(mut result: Vec<AgentModel>) -> Vec<AgentModel> {
    result.sort_by_key(|model| model.id.to_lowercase());
    let mut seen = HashSet::new();
    let mut unique = Vec::new();
    for model in result {
        if seen.insert(model.id.clone()) {
            unique.push(model);
        }
    }
    unique
}

/// Нормализовать детали каталога: отсортировать по `id` и убрать дубли.
pub fn normalize(details: &[ModelDetail]) -> Vec<AgentModel> {
    let result = details
        .iter()
        .filter_map(|item| {
            let mid = item.id.trim();
            if mid.is_empty() {
                return None;
            }
            Some(AgentModel {
                id: mid.to_string(),
                name: if item.name.is_empty() {
                    mid.to_string()
                } else {
                    item.name.clone()
                },
                provider: if item.provider.is_empty() {
                    "iishko".to_string()
                } else {
                    item.provider.clone()
                },
                context_window: item.context_window,
                max_tokens: item.max_tokens,
                input: item.input.clone(),
                reasoning: item.reasoning,
            })
        })
        .collect();
    sort_unique(result)
}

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

fn value_string(value: Option<&Value>) -> Option<String> {
    match value {
        None | Some(Value::Null) => None,
        Some(Value::Bool(false)) => None,
        Some(Value::String(text)) => Some(text.clone()),
        Some(Value::Number(number)) if number.as_f64() == Some(0.0) => None,
        Some(other) => Some(match other {
            Value::String(text) => text.clone(),
            Value::Bool(flag) => flag.to_string(),
            Value::Number(number) => number.to_string(),
            _ => other.to_string(),
        }),
    }
}

/// Вариант `normalize` для сырых JSON-записей каталога: строки, словари,
/// битые элементы. Нужен для сверки с Python-версией и импорта чужого кеша.
pub fn normalize_json(details: &[Value]) -> Vec<AgentModel> {
    let mut result = Vec::new();
    for item in details {
        if let Some(text) = item.as_str() {
            result.push(AgentModel {
                id: text.to_string(),
                name: text.to_string(),
                provider: "iishko".to_string(),
                ..AgentModel::default()
            });
            continue;
        }
        let Some(object) = item.as_object() else {
            continue;
        };
        let id_value = object.get("id");
        let Some(raw_id) = value_string(id_value) else {
            continue;
        };
        let mid = raw_id.trim();
        if mid.is_empty() {
            continue;
        }
        let name = value_string(object.get("name"))
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| mid.to_string());
        let provider = value_string(object.get("provider"))
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "iishko".to_string());
        let input = object
            .get("input")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        result.push(AgentModel {
            id: mid.to_string(),
            name,
            provider,
            context_window: object.get("context_window").and_then(Value::as_u64),
            max_tokens: object.get("max_tokens").and_then(Value::as_u64),
            input,
            reasoning: truthy(object.get("reasoning")),
        });
    }
    sort_unique(result)
}

fn pick<'a>(models: &'a [AgentModel], primary: Option<&str>) -> Option<&'a AgentModel> {
    if models.is_empty() {
        return None;
    }
    if let Some(primary) = primary.filter(|value| !value.is_empty()) {
        if let Some(found) = models.iter().find(|model| model.id == primary) {
            return Some(found);
        }
    }
    models.first()
}

fn json_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| format!("{value:?}"))
}

fn json_text(payload: &Value) -> String {
    serde_json::to_string_pretty(payload).unwrap_or_else(|_| "{}".to_string()) + "\n"
}

fn render_opencode(models: &[AgentModel], base_url: &str, api_key: &str) -> String {
    let mut settings = Map::new();
    settings.insert("baseURL".to_string(), Value::String(base_url.to_string()));
    settings.insert("apiKey".to_string(), Value::String(api_key.to_string()));
    let mut model_map = Map::new();
    for model in models {
        let mut entry = Map::new();
        entry.insert("name".to_string(), Value::String(model.name.clone()));
        model_map.insert(model.id.clone(), Value::Object(entry));
    }
    let mut provider = Map::new();
    provider.insert("name".to_string(), Value::String("ReformBoss".to_string()));
    provider.insert(
        "package".to_string(),
        Value::String(OPENCODE_PACKAGE.to_string()),
    );
    provider.insert("settings".to_string(), Value::Object(settings));
    provider.insert("models".to_string(), Value::Object(model_map));
    let mut reformboss = Map::new();
    reformboss.insert("reformboss".to_string(), Value::Object(provider));
    let mut providers = Map::new();
    providers.insert("providers".to_string(), Value::Object(reformboss));
    json_text(&Value::Object(providers))
}

fn flash_model<'a>(models: &'a [AgentModel], main: Option<&AgentModel>) -> Option<&'a AgentModel> {
    let main = main?;
    models
        .iter()
        .find(|model| model.id != main.id && model.id.to_lowercase().contains("flash"))
}

fn render_claude(
    models: &[AgentModel],
    base_url: &str,
    api_key: &str,
    primary: Option<&str>,
) -> String {
    let main = pick(models, primary);
    let small = flash_model(models, main);
    let mut env = Map::new();
    env.insert(
        "ANTHROPIC_BASE_URL".to_string(),
        Value::String(base_url.to_string()),
    );
    env.insert(
        "ANTHROPIC_AUTH_TOKEN".to_string(),
        Value::String(api_key.to_string()),
    );
    if let Some(main) = main {
        env.insert(
            "ANTHROPIC_MODEL".to_string(),
            Value::String(main.id.clone()),
        );
    }
    if let Some(small) = small {
        env.insert(
            "ANTHROPIC_SMALL_FAST_MODEL".to_string(),
            Value::String(small.id.clone()),
        );
    }
    let mut payload = Map::new();
    payload.insert("env".to_string(), Value::Object(env));
    json_text(&Value::Object(payload))
}

/// Только таблицы провайдера и профилей: для дозаписи в config.toml.
///
/// Верхние ключи `model_provider` и `model` сюда не входят: если дописать их
/// после таблиц, они попадут внутрь последней таблицы и станут невалидны.
pub fn codex_tables(models: &[AgentModel], base_url: &str) -> String {
    let mut lines = vec![
        "[model_providers.reformboss]".to_string(),
        "name = \"ReformBoss\"".to_string(),
        format!("base_url = {}", json_string(base_url)),
        "env_key = \"REFORMBOSS_API_KEY\"".to_string(),
        "wire_api = \"chat\"".to_string(),
    ];
    for model in models {
        lines.push(String::new());
        lines.push(format!("[profiles.{}]", json_string(&model.id)));
        lines.push(format!("model = {}", json_string(&model.id)));
        lines.push("model_provider = \"reformboss\"".to_string());
    }
    lines.join("\n") + "\n"
}

fn render_codex(models: &[AgentModel], base_url: &str, primary: Option<&str>) -> String {
    let main = pick(models, primary);
    let main_id = main
        .map(|model| json_string(&model.id))
        .unwrap_or_else(|| "\"\"".to_string());
    let header = [
        "model_provider = \"reformboss\"".to_string(),
        format!("model = {main_id}"),
        String::new(),
    ];
    header.join("\n") + "\n" + &codex_tables(models, base_url)
}

fn render_continue(
    models: &[AgentModel],
    base_url: &str,
    api_key: &str,
    primary: Option<&str>,
) -> String {
    let main = pick(models, primary);
    // Continue берёт первую модель из списка как основную.
    let mut ordered: Vec<&AgentModel> = Vec::new();
    if let Some(main) = main {
        ordered.push(main);
    }
    for model in models {
        if !matches!(main, Some(main) if std::ptr::eq(main, model)) {
            ordered.push(model);
        }
    }
    let mut lines = vec![
        "name: ReformBoss".to_string(),
        "version: 0.0.1".to_string(),
        "schema: v1".to_string(),
        "models:".to_string(),
    ];
    for model in ordered {
        lines.push(format!("  - name: {}", json_string(&model.name)));
        lines.push("    provider: openai".to_string());
        lines.push(format!("    model: {}", json_string(&model.id)));
        lines.push(format!("    apiBase: {}", json_string(base_url)));
        lines.push(format!("    apiKey: {}", json_string(api_key)));
        lines.push("    roles: [chat, edit, apply]".to_string());
    }
    lines.join("\n") + "\n"
}

fn render_openai_profile(
    models: &[AgentModel],
    base_url: &str,
    api_key: &str,
    primary: Option<&str>,
) -> String {
    let main = pick(models, primary);
    let mut payload = Map::new();
    payload.insert("apiProvider".to_string(), Value::String("openai".to_string()));
    payload.insert(
        "openAiBaseUrl".to_string(),
        Value::String(base_url.to_string()),
    );
    payload.insert(
        "openAiApiKey".to_string(),
        Value::String(api_key.to_string()),
    );
    payload.insert(
        "openAiModelId".to_string(),
        Value::String(main.map(|model| model.id.clone()).unwrap_or_default()),
    );
    payload.insert(
        "openAiModelIds".to_string(),
        Value::Array(
            models
                .iter()
                .map(|model| Value::String(model.id.clone()))
                .collect(),
        ),
    );
    if let Some(main) = main {
        let mut info = Map::new();
        if let Some(max_tokens) = main.max_tokens {
            info.insert("maxTokens".to_string(), Value::from(max_tokens));
        }
        if let Some(context_window) = main.context_window {
            info.insert("contextWindow".to_string(), Value::from(context_window));
        }
        info.insert(
            "supportsImages".to_string(),
            Value::Bool(main.input.iter().any(|item| item == "image")),
        );
        info.insert("supportsPromptCache".to_string(), Value::Bool(false));
        payload.insert("openAiModelInfo".to_string(), Value::Object(info));
    }
    json_text(&Value::Object(payload))
}

fn render_cursor(
    models: &[AgentModel],
    base_url: &str,
    api_key: &str,
    primary: Option<&str>,
) -> String {
    let main = pick(models, primary);
    let ids = models
        .iter()
        .map(|model| model.id.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    [
        "Cursor -> Settings -> Models -> OpenAI API:".to_string(),
        format!("  Override OpenAI Base URL: {base_url}"),
        format!("  OpenAI API Key: {api_key}"),
        format!("  Model: {}", main.map(|model| model.id.as_str()).unwrap_or("")),
        format!("  Add custom models: {ids}"),
        String::new(),
    ]
    .join("\n")
}

fn render_aider(
    models: &[AgentModel],
    base_url: &str,
    api_key: &str,
    primary: Option<&str>,
) -> String {
    let main = pick(models, primary);
    let weak = if main.is_some() {
        flash_model(models, main)
    } else {
        None
    };
    let mut lines = vec![
        format!("openai-api-base: {}", json_string(base_url)),
        format!("openai-api-key: {}", json_string(api_key)),
    ];
    if let Some(main) = main {
        lines.push(format!(
            "model: {}",
            json_string(&format!("openai/{}", main.id))
        ));
    }
    if let Some(weak) = weak {
        lines.push(format!(
            "weak-model: {}",
            json_string(&format!("openai/{}", weak.id))
        ));
    }
    lines.join("\n") + "\n"
}

fn render_openai(
    models: &[AgentModel],
    base_url: &str,
    api_key: &str,
    primary: Option<&str>,
) -> String {
    let main = pick(models, primary);
    let mut payload = Map::new();
    payload.insert("baseURL".to_string(), Value::String(base_url.to_string()));
    payload.insert("apiKey".to_string(), Value::String(api_key.to_string()));
    payload.insert(
        "model".to_string(),
        Value::String(main.map(|model| model.id.clone()).unwrap_or_default()),
    );
    payload.insert(
        "models".to_string(),
        Value::Array(
            models
                .iter()
                .map(|model| Value::String(model.id.clone()))
                .collect(),
        ),
    );
    let mut model_info = Map::new();
    for model in models {
        let mut info = Map::new();
        info.insert("name".to_string(), Value::String(model.name.clone()));
        info.insert(
            "contextWindow".to_string(),
            model
                .context_window
                .map(Value::from)
                .unwrap_or(Value::Null),
        );
        info.insert(
            "maxTokens".to_string(),
            model.max_tokens.map(Value::from).unwrap_or(Value::Null),
        );
        model_info.insert(model.id.clone(), Value::Object(info));
    }
    payload.insert("modelInfo".to_string(), Value::Object(model_info));
    json_text(&Value::Object(payload))
}

fn render_models(
    target: &str,
    models: &[AgentModel],
    base_url: &str,
    api_key: Option<&str>,
    primary: Option<&str>,
) -> Result<String, String> {
    let target = target.trim().to_lowercase();
    if !TARGETS.iter().any(|(key, _, _)| *key == target) {
        return Err(format!("неизвестный агент: {target}"));
    }
    if models.is_empty() {
        return Err("каталог пуст".to_string());
    }
    if let Some(primary) = primary.filter(|value| !value.is_empty()) {
        if !models.iter().any(|model| model.id == primary) {
            return Err(format!("модели {primary} нет в каталоге"));
        }
    }
    let base_url = if base_url.is_empty() {
        DEFAULT_BASE
    } else {
        base_url
    };
    let base_url = base_url.trim_end_matches('/');
    let key = match api_key {
        Some(raw) if !raw.is_empty() => raw.trim().to_string(),
        _ if target == "opencode" => "{env:REFORMBOSS_API_KEY}".to_string(),
        _ => "${REFORMBOSS_API_KEY}".to_string(),
    };
    let result = match target.as_str() {
        "opencode" => render_opencode(models, base_url, &key),
        "claude" => render_claude(models, base_url, &key, primary),
        "codex" => render_codex(models, base_url, primary),
        "continue" => render_continue(models, base_url, &key, primary),
        "cursor" => render_cursor(models, base_url, &key, primary),
        "cline" | "roo" | "kilo" => render_openai_profile(models, base_url, &key, primary),
        "aider" => render_aider(models, base_url, &key, primary),
        _ => render_openai(models, base_url, &key, primary),
    };
    Ok(result)
}

/// Собрать фрагмент конфига для одного агента.
pub fn render(
    target: &str,
    details: &[ModelDetail],
    base_url: &str,
    api_key: Option<&str>,
    primary: Option<&str>,
) -> Result<String, String> {
    let models = normalize(details);
    render_models(target, &models, base_url, api_key, primary)
}

/// Вариант `render` для сырых JSON-записей каталога.
pub fn render_json(
    target: &str,
    details: &[Value],
    base_url: &str,
    api_key: Option<&str>,
    primary: Option<&str>,
) -> Result<String, String> {
    let models = normalize_json(details);
    render_models(target, &models, base_url, api_key, primary)
}

/// Собрать фрагменты для всех агентов в порядке `TARGETS`.
pub fn render_all(
    details: &[ModelDetail],
    base_url: &str,
    api_key: Option<&str>,
    primary: Option<&str>,
) -> Result<Vec<(String, String)>, String> {
    let models = normalize(details);
    let mut rendered = Vec::new();
    for (target, _, _) in TARGETS {
        let text = render_models(target, &models, base_url, api_key, primary)?;
        rendered.push((target.to_string(), text));
    }
    Ok(rendered)
}

fn expand_user(path: &Path) -> PathBuf {
    let env = paths::env_map();
    let home = paths::home_dir(&env);
    let text = path.to_string_lossy();
    if text == "~" {
        return home;
    }
    if let Some(rest) = text.strip_prefix("~/").or_else(|| text.strip_prefix("~\\")) {
        return home.join(rest);
    }
    path.to_path_buf()
}

fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Записать фрагмент в файл (атомарно) или вернуть его для stdout.
pub fn write_output(text: &str, path: Option<&Path>) -> Result<String, String> {
    let Some(path) = path else {
        return Ok(text.to_string());
    };
    let resolved = absolute(&expand_user(path));
    atomic_write(&resolved, text).map_err(|error| error.to_string())?;
    Ok(path.display().to_string())
}

/// Записать несколько фрагментов: либо в каталог, либо в один файл.
pub fn write_many(
    rendered: &[(String, String)],
    path: Option<&Path>,
) -> Result<String, String> {
    let Some(path) = path else {
        let chunks: Vec<String> = rendered
            .iter()
            .map(|(target, text)| format!("# === {target} ({}) ===\n{text}", label(target)))
            .collect();
        return Ok(chunks.join("\n"));
    };
    let resolved = absolute(&expand_user(path));
    if rendered.len() == 1 && !resolved.is_dir() {
        return write_output(&rendered[0].1, Some(&resolved));
    }
    if resolved.is_file() {
        return Err(format!(
            "{} - файл, а для нескольких агентов нужен каталог",
            resolved.display()
        ));
    }
    fs::create_dir_all(&resolved).map_err(|error| error.to_string())?;
    let mut written = Vec::new();
    for (target, text) in rendered {
        let destination = resolved.join(format!(
            "reformboss.{target}{}",
            extension(target)
        ));
        atomic_write(&destination, text).map_err(|error| error.to_string())?;
        written.push(destination.display().to_string());
    }
    Ok(written.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const BASE: &str = "https://api.reformboss.com/v1";

    fn details() -> Vec<ModelDetail> {
        vec![
            ModelDetail {
                id: "claude-sonnet-5".to_string(),
                name: "Claude Sonnet 5".to_string(),
                provider: "anthropic".to_string(),
                context_window: Some(200_000),
                max_tokens: Some(32_000),
                input: vec!["text".to_string(), "image".to_string()],
                base_url: None,
                reasoning: true,
            },
            ModelDetail {
                id: "deepseek-v4.1-flash".to_string(),
                name: "DeepSeek V4.1 Flash".to_string(),
                provider: "deepseek".to_string(),
                context_window: Some(128_000),
                max_tokens: Some(8192),
                input: vec!["text".to_string()],
                base_url: None,
                reasoning: false,
            },
        ]
    }

    fn parse(text: &str) -> Value {
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn all_targets_render() {
        let rendered = render_all(&details(), BASE, None, None).unwrap();
        let keys: Vec<String> = rendered.iter().map(|(target, _)| target.clone()).collect();
        let expected: Vec<String> = targets().into_iter().map(str::to_string).collect();
        assert_eq!(keys, expected);
        for (target, text) in rendered {
            assert!(!text.trim().is_empty(), "{target}");
        }
    }

    #[test]
    fn render_rejects_bad_input() {
        assert!(render("nope", &details(), BASE, None, None).is_err());
        assert!(render("opencode", &[], BASE, None, None).is_err());
        let err = render("opencode", &details(), BASE, None, Some("nope")).unwrap_err();
        assert!(err.contains("nope"));
    }

    #[test]
    fn trailing_slash_is_removed() {
        let text = render("openai", &details(), &format!("{BASE}/"), None, None).unwrap();
        assert_eq!(parse(&text)["baseURL"], BASE);
    }

    #[test]
    fn string_details_are_accepted() {
        let details = vec![json!("m1"), json!("m2")];
        let text = render_json("opencode", &details, BASE, None, None).unwrap();
        let payload = parse(&text);
        let models = payload["providers"]["reformboss"]["models"]
            .as_object()
            .unwrap();
        let keys: Vec<&str> = models.keys().map(String::as_str).collect();
        assert_eq!(keys, vec!["m1", "m2"]);
    }

    #[test]
    fn broken_entries_are_skipped() {
        let details = vec![
            Value::Null,
            json!({"name": "no id"}),
            json!({"id": " "}),
            json!({"id": "ok"}),
        ];
        let text = render_json("openai", &details, BASE, None, None).unwrap();
        assert_eq!(parse(&text)["models"], json!(["ok"]));
    }

    #[test]
    fn duplicate_ids_are_collapsed() {
        let details = vec![
            json!({"id": "dup", "name": "first"}),
            json!({"id": "dup", "name": "second"}),
        ];
        let payload = parse(
            &render_json("opencode", &details, BASE, None, None).unwrap(),
        );
        let models = payload["providers"]["reformboss"]["models"]
            .as_object()
            .unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models["dup"]["name"], "first");
        let codex = render_json("codex", &details, BASE, None, None).unwrap();
        assert_eq!(codex.matches("[profiles.\"dup\"]").count(), 1);
    }

    #[test]
    fn opencode_fragment_matches_config_shape() {
        let payload = parse(&render("opencode", &details(), BASE, None, None).unwrap());
        let provider = &payload["providers"]["reformboss"];
        assert_eq!(provider["package"], OPENCODE_PACKAGE);
        assert_eq!(provider["name"], "ReformBoss");
        assert_eq!(provider["settings"]["baseURL"], BASE);
        assert_eq!(provider["settings"]["apiKey"], "{env:REFORMBOSS_API_KEY}");
        let models = provider["models"].as_object().unwrap();
        let keys: Vec<&str> = models.keys().map(String::as_str).collect();
        assert_eq!(keys, vec!["claude-sonnet-5", "deepseek-v4.1-flash"]);
        assert_eq!(models["claude-sonnet-5"]["name"], "Claude Sonnet 5");
    }

    #[test]
    fn explicit_key_is_embedded() {
        let payload = parse(
            &render("opencode", &details(), BASE, Some("key"), None).unwrap(),
        );
        assert_eq!(payload["providers"]["reformboss"]["settings"]["apiKey"], "key");
    }

    #[test]
    fn claude_env_uses_primary_model() {
        let payload = parse(
            &render(
                "claude",
                &details(),
                BASE,
                Some("key"),
                Some("claude-sonnet-5"),
            )
            .unwrap(),
        );
        let env = &payload["env"];
        assert_eq!(env["ANTHROPIC_BASE_URL"], BASE);
        assert_eq!(env["ANTHROPIC_AUTH_TOKEN"], "key");
        assert_eq!(env["ANTHROPIC_MODEL"], "claude-sonnet-5");
        assert_eq!(env["ANTHROPIC_SMALL_FAST_MODEL"], "deepseek-v4.1-flash");
    }

    #[test]
    fn claude_uses_placeholder_key_when_missing() {
        let payload = parse(&render("claude", &details(), BASE, None, None).unwrap());
        assert_eq!(
            payload["env"]["ANTHROPIC_AUTH_TOKEN"],
            "${REFORMBOSS_API_KEY}"
        );
    }

    #[test]
    fn codex_toml_has_provider_and_profiles() {
        let text = render(
            "codex",
            &details(),
            BASE,
            None,
            Some("deepseek-v4.1-flash"),
        )
        .unwrap();
        assert!(text.contains("model = \"deepseek-v4.1-flash\""));
        assert!(text.contains("[model_providers.reformboss]"));
        assert!(text.contains(&format!("base_url = \"{BASE}\"")));
        assert!(text.contains("env_key = \"REFORMBOSS_API_KEY\""));
        assert!(text.contains("[profiles.\"claude-sonnet-5\"]"));
        assert!(text.contains("[profiles.\"deepseek-v4.1-flash\"]"));
    }

    #[test]
    fn continue_puts_primary_first() {
        let text = render(
            "continue",
            &details(),
            BASE,
            Some("key"),
            Some("deepseek-v4.1-flash"),
        )
        .unwrap();
        let first = text
            .split_once("models:")
            .unwrap()
            .1
            .trim_start()
            .lines()
            .next()
            .unwrap();
        assert!(first.contains("DeepSeek V4.1 Flash"));
        assert!(!text.contains("default:"));
    }

    #[test]
    fn continue_without_primary_keeps_catalog_order() {
        let text = render("continue", &details(), BASE, Some("key"), None).unwrap();
        let first = text
            .split_once("models:")
            .unwrap()
            .1
            .trim_start()
            .lines()
            .next()
            .unwrap();
        assert!(first.contains("Claude Sonnet 5"));
    }

    #[test]
    fn cline_profile_fields() {
        let payload = parse(
            &render("cline", &details(), BASE, Some("key"), None).unwrap(),
        );
        assert_eq!(payload["apiProvider"], "openai");
        assert_eq!(payload["openAiBaseUrl"], BASE);
        assert_eq!(payload["openAiApiKey"], "key");
        assert_eq!(payload["openAiModelId"], "claude-sonnet-5");
        assert_eq!(payload["openAiModelInfo"]["contextWindow"], 200_000);
        assert_eq!(payload["openAiModelInfo"]["supportsImages"], true);
    }

    #[test]
    fn roo_profile_respects_primary_model() {
        let payload = parse(
            &render(
                "roo",
                &details(),
                BASE,
                Some("key"),
                Some("deepseek-v4.1-flash"),
            )
            .unwrap(),
        );
        assert_eq!(payload["openAiModelId"], "deepseek-v4.1-flash");
        assert_eq!(payload["openAiModelInfo"]["supportsImages"], false);
    }

    #[test]
    fn cursor_is_instruction_text() {
        let text = render(
            "cursor",
            &details(),
            BASE,
            Some("key"),
            Some("deepseek-v4.1-flash"),
        )
        .unwrap();
        assert!(text.contains(BASE));
        assert!(text.contains("deepseek-v4.1-flash"));
        assert!(text.contains("claude-sonnet-5"));
    }

    #[test]
    fn aider_yaml_fields() {
        let text = render("aider", &details(), BASE, Some("key"), None).unwrap();
        assert!(text.contains(&format!("openai-api-base: \"{BASE}\"")));
        assert!(text.contains("openai-api-key: \"key\""));
        assert!(text.contains("model: \"openai/claude-sonnet-5\""));
        assert!(text.contains("weak-model: \"openai/deepseek-v4.1-flash\""));
    }

    #[test]
    fn write_output_handles_single_file_and_stdout() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("nested").join("reformboss.toml");
        let out = write_output("text\n", Some(&path)).unwrap();
        assert_eq!(out, path.display().to_string());
        assert_eq!(fs::read_to_string(&path).unwrap(), "text\n");
        assert_eq!(write_output("text\n", None).unwrap(), "text\n");
    }

    #[test]
    fn write_many_into_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let rendered = vec![
            ("opencode".to_string(), "{}\n".to_string()),
            ("codex".to_string(), "a = 1\n".to_string()),
        ];
        let out = write_many(&rendered, Some(tmp.path())).unwrap();
        assert!(out.contains("reformboss.opencode.json"));
        assert!(out.contains("reformboss.codex.toml"));
        assert!(tmp.path().join("reformboss.opencode.json").is_file());
        assert!(tmp.path().join("reformboss.codex.toml").is_file());
    }

    #[test]
    fn write_many_handles_file_and_stdout_cases() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("bundle.txt");
        fs::write(&path, "x").unwrap();
        let many = vec![
            ("opencode".to_string(), "{}\n".to_string()),
            ("codex".to_string(), "a = 1\n".to_string()),
        ];
        let err = write_many(&many, Some(&path)).unwrap_err();
        assert!(err.contains("нужен каталог"));

        let single = vec![("opencode".to_string(), "{}\n".to_string())];
        let file = tmp.path().join("bundle.json");
        write_many(&single, Some(&file)).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "{}\n");

        let text = write_many(&many, None).unwrap();
        assert!(text.contains("# === opencode"));
        assert!(text.contains("# === codex"));
    }
}
