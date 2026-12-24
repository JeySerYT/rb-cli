//! Настройка AI-агентов под ReformBoss: ключ, каталог и конфиги.
//!
//! Порт `rb_tui/setup.py`. Модуль правит JSON/JSONC-конфиг OpenCode точечно,
//! сохраняя комментарии и чужие ключи, дописывает блок `env` Claude Code,
//! таблицы Codex, создаёт конфиги Continue/aider и фрагменты для остальных
//! агентов. Пути и окружение передаются через [`Context`], чтобы тесты не
//! писали в домашний каталог и не ходили в сеть.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};

use chrono::Local;
use serde_json::{Map, Value};

use crate::agents;
use crate::api;
use crate::app;
use crate::catalog::{self, Catalog, ModelDetail};
use crate::config;
use crate::paths::{self, Platform};
use crate::picker;
use crate::utils::{self, Paint};

/// Переменные окружения, откуда берётся ключ, в порядке приоритета.
pub const KEY_ENVS: [&str; 3] = [
    "REFORMBOSS_API_KEY",
    "IISHKO_API_KEY",
    "REFORMBOSS_DIRECT_API_KEY",
];

/// Предпочтительный порядок основной модели без статуса: сначала разумные
/// дефолты шлюза. С живым статусом модель выбирает [`picker`] по uptime,
/// скорости и классу, а этот список остаётся запасным вариантом.
pub const PRIMARY_PREFS: [&str; 5] = [
    "deepseek-v4.1-flash-1017",
    "deepseek-v4.1-flash",
    "deepseek-v4-1-flash",
    "deepseek-v4-flash",
    "deepseek-v4-pro",
];

/// V2-пакет провайдера живёт рядом с рендером агентов.
pub const OPENCODE_PACKAGE: &str = agents::OPENCODE_PACKAGE;

/// Пути, окружение и цвета одного запуска `setup`/`doctor`.
#[derive(Clone)]
pub struct Context {
    pub env: HashMap<String, String>,
    pub home: PathBuf,
    pub cache: PathBuf,
    pub config: PathBuf,
    pub paint: Paint,
}

impl Context {
    pub fn new(
        env: HashMap<String, String>,
        home: PathBuf,
        cache: PathBuf,
        config: PathBuf,
        paint: Paint,
    ) -> Self {
        Self {
            env,
            home,
            cache,
            config,
            paint,
        }
    }

    /// Собрать контекст из найденных [`app::AppPaths`].
    pub fn from_paths(
        paths: &app::AppPaths,
        env: HashMap<String, String>,
        home: PathBuf,
        paint: Paint,
    ) -> Self {
        Self {
            env,
            home,
            cache: paths.cache.clone(),
            config: paths.config.clone(),
            paint,
        }
    }

    fn ok(&self, target: &str, message: &str) -> String {
        format!(
            "  {}  {:<9} {}",
            self.paint.green("OK"),
            target,
            message
        )
    }

    fn warn(&self, target: &str, message: &str) -> String {
        format!(
            "  {}  {:<9} {}",
            self.paint.yellow(".."),
            target,
            message
        )
    }
}

/// Аргументы `run`: ключ, шлюз, агенты, dry-run и интерактивность.
#[derive(Clone, Debug, Default)]
pub struct RunOptions {
    pub key: Option<String>,
    pub base_url: Option<String>,
    pub agents: Option<Vec<String>>,
    pub dry_run: bool,
    /// `None` - определить по терминалу; тесты выставляют `Some(false)`.
    pub interactive: Option<bool>,
}

fn starts_comment(bytes: &[u8], i: usize) -> bool {
    i + 1 < bytes.len() && bytes[i] == b'/' && (bytes[i + 1] == b'/' || bytes[i + 1] == b'*')
}

/// Конец комментария, начинающегося в `i`: позиция перевода строки для `//`
/// или сразу после `*/`. Как `_skip_comment` в Python.
pub fn skip_comment(text: &str, i: usize) -> usize {
    let bytes = text.as_bytes();
    if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
        return text[i..]
            .find('\n')
            .map(|offset| i + offset)
            .unwrap_or(text.len());
    }
    let mut j = (i + 2).min(bytes.len());
    while j + 1 < bytes.len() {
        if bytes[j] == b'*' && bytes[j + 1] == b'/' {
            return j + 2;
        }
        j += 1;
    }
    text.len()
}

/// Индекс закрывающей кавычки строки, начинающейся в `i`.
pub fn string_end(text: &str, i: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    if bytes.get(i).copied() != Some(b'"') {
        return None;
    }
    let n = bytes.len();
    let mut j = i + 1;
    while j < n {
        if bytes[j] == b'\\' {
            j += 2;
            continue;
        }
        if bytes[j] == b'"' {
            return Some(j);
        }
        j += 1;
    }
    None
}

/// Индекс сразу после значения, начинающегося в `start`.
pub fn value_end(text: &str, start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let n = bytes.len();
    if start >= n {
        return None;
    }
    match bytes[start] {
        b'{' | b'[' => config::scan_balanced(bytes, start).map(|end| end + 1),
        b'"' => string_end(text, start).map(|end| end + 1),
        _ => {
            let mut i = start;
            while i < n {
                let c = bytes[i];
                if matches!(c, b' ' | b'\t' | b'\r' | b'\n') {
                    i += 1;
                    continue;
                }
                if matches!(c, b',' | b'}' | b']') {
                    return Some(i);
                }
                if starts_comment(bytes, i) {
                    i = skip_comment(text, i);
                    continue;
                }
                i += 1;
            }
            Some(n)
        }
    }
}

/// Результат [`scan_jsonc`]: скобки корня, члены верхнего уровня и комментарии.
#[derive(Clone, Debug, Default)]
pub struct JsoncScan {
    pub open: usize,
    pub close: Option<usize>,
    pub members: BTreeMap<String, (usize, usize)>,
    pub comments: Vec<(usize, usize)>,
}

/// `(открывающая, закрывающая, ключи верхнего уровня, комментарии)`.
///
/// Ключи верхнего уровня - `имя -> (начало, конец значения)`. `None`, если
/// текст не похож на JSON-объект.
pub fn scan_jsonc(text: &str) -> Option<JsoncScan> {
    let bytes = text.as_bytes();
    let n = bytes.len();
    let mut i = 0usize;
    let mut depth = 0usize;
    let mut root_open = None;
    let mut root_close = None;
    let mut members = BTreeMap::new();
    let mut comments = Vec::new();

    while i < n {
        let ch = bytes[i];
        if matches!(ch, b' ' | b'\t' | b'\r' | b'\n') {
            i += 1;
            continue;
        }
        if starts_comment(bytes, i) {
            let end = skip_comment(text, i);
            comments.push((i, end));
            i = end;
            continue;
        }
        if ch == b'"' {
            let end = string_end(text, i)?;
            let mut k = end + 1;
            loop {
                while k < n && matches!(bytes[k], b' ' | b'\t' | b'\r' | b'\n') {
                    k += 1;
                }
                if k < n && starts_comment(bytes, k) {
                    k = skip_comment(text, k);
                    continue;
                }
                break;
            }
            if depth == 1 && k < n && bytes[k] == b':' {
                let mut v = k + 1;
                loop {
                    while v < n && matches!(bytes[v], b' ' | b'\t' | b'\r' | b'\n') {
                        v += 1;
                    }
                    if v < n && starts_comment(bytes, v) {
                        v = skip_comment(text, v);
                        continue;
                    }
                    break;
                }
                if let Some(v_end) = value_end(text, v) {
                    members.insert(text[i + 1..end].to_string(), (v, v_end));
                }
            }
            i = end + 1;
            continue;
        }
        if ch == b'{' || ch == b'[' {
            if depth == 0 {
                root_open = Some(i);
            }
            depth += 1;
            i += 1;
            continue;
        }
        if ch == b'}' || ch == b']' {
            if depth == 1 {
                root_close = Some(i);
            }
            depth = depth.saturating_sub(1);
            i += 1;
            continue;
        }
        i += 1;
    }

    root_open.map(|open| JsoncScan {
        open,
        close: root_close,
        members,
        comments,
    })
}

/// Все комментарии текста вне строк.
pub fn comment_spans(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let n = bytes.len();
    let mut spans = Vec::new();
    let mut i = 0usize;
    let mut in_string = false;
    while i < n {
        let ch = bytes[i];
        if in_string {
            if ch == b'\\' {
                i += 2;
                continue;
            }
            if ch == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if ch == b'"' {
            in_string = true;
            i += 1;
            continue;
        }
        if starts_comment(bytes, i) {
            let end = skip_comment(text, i);
            spans.push((i, end));
            i = end;
            continue;
        }
        i += 1;
    }
    spans
}

/// Последний значимый байт текста без пробелов и комментариев.
pub fn last_significant(text: &str, comments: &[(usize, usize)]) -> Option<usize> {
    let bytes = text.as_bytes();
    let by_end: HashMap<usize, usize> = comments
        .iter()
        .map(|&(start, end)| (end, start))
        .collect();
    let mut i = bytes.len();
    while i > 0 {
        let j = i - 1;
        if matches!(bytes[j], b' ' | b'\t' | b'\r' | b'\n') {
            i = j;
            continue;
        }
        if let Some(&start) = by_end.get(&i) {
            i = start;
            continue;
        }
        return Some(j);
    }
    None
}

/// Вставить `member_text` последним членом объекта `text[open_idx:close_idx]`.
pub fn insert_member(text: &str, open_idx: usize, close_idx: usize, member_text: &str) -> String {
    let inner = &text[open_idx + 1..close_idx];
    let sig = last_significant(inner, &comment_spans(inner));
    let body = match sig {
        None => inner.to_string(),
        Some(sig) if inner.as_bytes()[sig] == b',' => inner.to_string(),
        Some(sig) => format!("{},{}", &inner[..sig + 1], &inner[sig + 1..]),
    };
    let body = body
        .trim_end_matches([' ', '\t', '\r', '\n'])
        .to_string();
    let line_start = text[open_idx..close_idx]
        .rfind('\n')
        .map(|offset| open_idx + offset);
    let close_ind = match line_start {
        Some(line_start) => {
            let tail = &text[line_start + 1..close_idx];
            let trimmed = tail.trim_start_matches([' ', '\t']);
            tail[..tail.len() - trimmed.len()].to_string()
        }
        None => String::new(),
    };
    let ind = format!("{close_ind}  ");
    let block = format!("{body}\n{ind}{member_text}\n{close_ind}");
    format!("{}{}{}", &text[..open_idx + 1], block, &text[close_idx..])
}

/// Контейнер провайдеров в конфиге OpenCode: V2 `providers` или `provider`.
pub fn container_key(members: &BTreeMap<String, (usize, usize)>) -> Option<&'static str> {
    if members.contains_key("providers") {
        return Some("providers");
    }
    if members.contains_key("provider") {
        return Some("provider");
    }
    None
}

/// Переписать `model`/`small_model`, если они указывают на пропавшую модель.
///
/// `force = true` ставит выбранные модели даже поверх живых: так работает
/// автоматический выбор лучшей модели. Чужого провайдера не трогаем.
pub fn fix_model_refs(
    text: &str,
    live: &HashSet<String>,
    primary: Option<&str>,
    small: Option<&str>,
    force: bool,
) -> String {
    let mut current = text.to_string();
    for key in ["model", "small_model"] {
        let Some(scan) = scan_jsonc(&current) else {
            return current;
        };
        let Some(&(start, end)) = scan.members.get(key) else {
            continue;
        };
        let Ok(Value::String(value)) = serde_json::from_str::<Value>(&current[start..end]) else {
            continue;
        };
        let (has_slash, model_id) = match value.split_once('/') {
            Some((provider_id, model_id)) => {
                if provider_id != "reformboss" {
                    continue;
                }
                (true, model_id.to_string())
            }
            None => (false, value.clone()),
        };
        let target = if key == "small_model" {
            small.or(primary)
        } else {
            primary
        };
        let Some(target) = target.filter(|value| !value.is_empty()) else {
            continue;
        };
        if !force && live.contains(&model_id) {
            continue;
        }
        if model_id == target {
            continue;
        }
        let fixed = if has_slash {
            format!("reformboss/{target}")
        } else {
            target.to_string()
        };
        let encoded = serde_json::to_string(&fixed).unwrap_or_else(|_| format!("\"{fixed}\""));
        current = format!("{}{}{}", &current[..start], encoded, &current[end..]);
    }
    current
}

/// Идентификатор основной модели: по статусу, затем по названию.
///
/// С живым отчётом статуса выбор делает [`picker`]: DeepSeek в приоритете,
/// но мёртвые модели и записи с запретом пробы отбрасываются. Без отчёта
/// остаётся старый порядок предпочтений, чтобы `setup` и экспорт не
/// зависели от сети.
pub fn primary_model(models: &[String], report: Option<&picker::Report>) -> Option<String> {
    if models.is_empty() {
        return None;
    }
    if let Some(report) = report.filter(|report| report.ok) {
        let (chosen, _small) =
            picker::choose_refs(models.iter().map(String::as_str), Some(report));
        if let Some(chosen) = chosen {
            return Some(chosen);
        }
    }
    for wanted in PRIMARY_PREFS {
        if models.iter().any(|model| model == wanted) {
            return Some(wanted.to_string());
        }
    }
    for needle in ["pro", "flash"] {
        for mid in models {
            if mid.to_lowercase().contains(needle) {
                return Some(mid.clone());
            }
        }
    }
    models.first().cloned()
}

fn settings_and_models(details: &[ModelDetail], base: &str, key: &str) -> (Value, Value) {
    let mut settings = Map::new();
    settings.insert("baseURL".to_string(), Value::String(base.to_string()));
    settings.insert("apiKey".to_string(), Value::String(key.to_string()));
    let mut models = Map::new();
    for model in details {
        let mut entry = Map::new();
        entry.insert("name".to_string(), Value::String(model.name.clone()));
        models.insert(model.id.clone(), Value::Object(entry));
    }
    (Value::Object(settings), Value::Object(models))
}

fn provider_object(details: &[ModelDetail], base: &str, key: &str, v2: bool) -> Value {
    let (settings, models) = settings_and_models(details, base, key);
    let mut provider = Map::new();
    if v2 {
        provider.insert("name".to_string(), Value::String("ReformBoss".to_string()));
        provider.insert(
            "package".to_string(),
            Value::String(OPENCODE_PACKAGE.to_string()),
        );
    }
    provider.insert("settings".to_string(), settings);
    provider.insert("models".to_string(), models);
    Value::Object(provider)
}

/// Содержимое объекта из pretty-JSON без внешних скобок, как `block[1:-1].strip()`.
fn object_inner(pretty: &str) -> String {
    let trimmed = pretty.trim();
    trimmed
        .strip_prefix('{')
        .and_then(|rest| rest.strip_suffix('}'))
        .unwrap_or(trimmed)
        .trim()
        .to_string()
}

/// Вернуть `(новый_текст, основная_модель)` для конфига OpenCode.
///
/// Существующий провайдер заменяется на месте (без дубля ключа), чужие
/// ключи и комментарии сохраняются. Новый конфиг сразу получает V2-формат:
/// контейнер `providers`, `name` и `package`.
pub fn merge_provider(
    raw: &str,
    base: &str,
    key: &str,
    details: &[ModelDetail],
) -> Result<(String, String), String> {
    let live: Vec<String> = details.iter().map(|model| model.id.clone()).collect();
    if live.is_empty() {
        return Err("каталог пуст".to_string());
    }
    let primary = primary_model(&live, None).ok_or_else(|| "каталог пуст".to_string())?;
    let live_set: HashSet<String> = live.iter().cloned().collect();
    let text = fix_model_refs(raw, &live_set, Some(&primary), None, false);

    let scan = scan_jsonc(&text).ok_or_else(|| "конфиг не похож на JSON-объект".to_string())?;
    let root_open = scan.open;
    let root_close = scan
        .close
        .ok_or_else(|| "конфиг не похож на JSON-объект".to_string())?;
    let container = container_key(&scan.members);
    let exists = container.is_some();
    let container = container.unwrap_or("providers");
    let provider_obj = provider_object(details, base, key, container == "providers");

    let new_text = if !exists {
        let mut reformboss = Map::new();
        reformboss.insert("reformboss".to_string(), provider_obj);
        let mut root = Map::new();
        root.insert(container.to_string(), Value::Object(reformboss));
        let pretty = serde_json::to_string_pretty(&Value::Object(root))
            .map_err(|error| error.to_string())?;
        let block = object_inner(&pretty);
        insert_member(&text, root_open, root_close, &block)
    } else {
        let &(open_idx, _) = scan
            .members
            .get(container)
            .ok_or_else(|| format!("{container} в конфиге - не объект"))?;
        if text.as_bytes().get(open_idx).copied() != Some(b'{') {
            return Err(format!("{container} в конфиге - не объект"));
        }
        let close_idx = config::scan_balanced(text.as_bytes(), open_idx)
            .ok_or_else(|| format!("не нашёл конец блока {container}"))?;
        let inner = &text[open_idx..=close_idx];
        let inner_members = scan_jsonc(inner)
            .map(|scan| scan.members)
            .unwrap_or_default();
        if let Some(&(m_start, m_end)) = inner_members.get("reformboss") {
            let start = m_start + open_idx;
            let end = m_end + open_idx;
            let stripped = utils::strip_jsonc(&text[start..end]);
            let mut existing = match serde_json::from_str::<Value>(&stripped) {
                Ok(Value::Object(map)) => map,
                _ => Map::new(),
            };
            if container == "providers" {
                if !existing.contains_key("name") {
                    existing.insert(
                        "name".to_string(),
                        Value::String("ReformBoss".to_string()),
                    );
                }
                if !existing.contains_key("package") {
                    existing.insert(
                        "package".to_string(),
                        Value::String(OPENCODE_PACKAGE.to_string()),
                    );
                }
            }
            let (settings, models) = settings_and_models(details, base, key);
            existing.insert("settings".to_string(), settings);
            existing.insert("models".to_string(), models);
            if let Some(Value::Object(options)) = existing.get_mut("options") {
                options.insert("baseURL".to_string(), Value::String(base.to_string()));
                options.insert("apiKey".to_string(), Value::String(key.to_string()));
            }
            let pretty = serde_json::to_string_pretty(&Value::Object(existing))
                .map_err(|error| error.to_string())?;
            let line_start = text[..start].rfind('\n').map(|pos| pos + 1).unwrap_or(0);
            let prefix = &text[line_start..start];
            let trimmed = prefix.trim_start_matches([' ', '\t']);
            let ind = &prefix[..prefix.len() - trimmed.len()];
            let block = pretty.replace('\n', &format!("\n{ind}"));
            format!("{}{}{}", &text[..start], block, &text[end..])
        } else {
            let mut wrapper = Map::new();
            wrapper.insert("reformboss".to_string(), provider_obj);
            let pretty = serde_json::to_string_pretty(&Value::Object(wrapper))
                .map_err(|error| error.to_string())?;
            let member = object_inner(&pretty);
            insert_member(&text, open_idx, close_idx, &member)
        }
    };

    if !utils::parse_ok(&new_text) {
        return Err("правка сломала JSON, файл не тронут".to_string());
    }
    Ok((new_text, primary))
}

/// Добавить переменные в блок `env` настроек Claude Code.
pub fn merge_env(raw: &str, env_block: &Map<String, Value>) -> Result<String, String> {
    let scan = scan_jsonc(raw).ok_or_else(|| "файл не похож на JSON-объект".to_string())?;
    let root_open = scan.open;
    let root_close = scan
        .close
        .ok_or_else(|| "файл не похож на JSON-объект".to_string())?;
    if let Some(&(env_start, _)) = scan.members.get("env") {
        if raw.as_bytes().get(env_start).copied() == Some(b'{') {
            let open_idx = env_start;
            let close_idx = config::scan_balanced(raw.as_bytes(), open_idx)
                .ok_or_else(|| "не нашёл конец блока env".to_string())?;
            let mut parts = Vec::new();
            for (key, value) in env_block {
                let key_text = serde_json::to_string(key).map_err(|error| error.to_string())?;
                let value_text = serde_json::to_string(value).map_err(|error| error.to_string())?;
                parts.push(format!("{key_text}: {value_text}"));
            }
            let pairs = parts.join(",\n");
            return Ok(insert_member(raw, open_idx, close_idx, &pairs));
        }
    }
    let pretty = serde_json::to_string_pretty(&Value::Object(env_block.clone()))
        .map_err(|error| error.to_string())?;
    let block = format!("\"env\": {pretty}");
    Ok(insert_member(raw, root_open, root_close, &block))
}

/// Вернуть `(ключ, откуда)`; первый найденный источник выигрывает.
pub fn resolve_key(
    ctx: &Context,
    explicit: Option<&str>,
    settings: &Map<String, Value>,
) -> (Option<String>, Option<String>) {
    if let Some(value) = explicit.map(str::trim).filter(|value| !value.is_empty()) {
        return (Some(value.to_string()), Some("--key".to_string()));
    }
    if !settings.is_empty() {
        if let Some(found) = api::api_key_with(settings, &ctx.env, &ctx.home) {
            if !found.is_empty() {
                return (Some(found), Some("конфиг OpenCode".to_string()));
            }
        }
    }
    for name in KEY_ENVS {
        if let Some(value) = ctx
            .env
            .get(name)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
        {
            return (
                Some(value.to_string()),
                Some(format!("переменная {name}")),
            );
        }
    }
    if let Some(stored) = utils::load_stored_key(&ctx.cache) {
        return (Some(stored), Some("сохранённый ключ rb-tui".to_string()));
    }
    (None, None)
}

/// Базовый URL шлюза из флага, настроек, окружения или значения по умолчанию.
pub fn resolve_base(
    explicit: Option<&str>,
    settings: &Map<String, Value>,
    env: &HashMap<String, String>,
) -> String {
    let base = explicit
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| {
            settings
                .get("baseURL")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        })
        .or_else(|| {
            env.get("REFORMBOSS_API_BASE_URL")
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
        })
        .unwrap_or_else(|| api::DEFAULT_BASE.to_string());
    base.trim_end_matches('/').to_string()
}

/// Прочитать текст UTF-8 без BOM (как `encoding="utf-8-sig"`).
pub fn read_text(path: &Path) -> io::Result<String> {
    let text = fs::read_to_string(path)?;
    Ok(text.trim_start_matches('\u{feff}').to_string())
}

/// Копия конфига перед правкой с суффиксом `%Y%m%d-%H%M%S`.
pub fn backup(path: &Path) -> io::Result<PathBuf> {
    let stamp = Local::now().format("%Y%m%d-%H%M%S");
    let target = PathBuf::from(format!("{}.bak-{stamp}", path.display()));
    fs::copy(path, &target)?;
    Ok(target)
}

/// Каталог фрагментов конфигов в кеше rb-tui.
pub fn snippet_dir(ctx: &Context) -> PathBuf {
    ctx.cache.join("agent-configs")
}

fn which(name: &str, env: &HashMap<String, String>) -> bool {
    let Some(path) = env.get("PATH") else {
        return false;
    };
    let extensions: Vec<String> = if cfg!(windows) {
        let raw = env
            .get("PATHEXT")
            .cloned()
            .unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".to_string());
        let exts: Vec<String> = raw
            .split(';')
            .map(|item| item.trim().to_lowercase())
            .filter(|item| !item.is_empty())
            .collect();
        if exts.is_empty() {
            vec![String::new()]
        } else {
            exts
        }
    } else {
        vec![String::new()]
    };
    for dir in std::env::split_paths(path) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        for ext in &extensions {
            let candidate = if ext.is_empty() {
                dir.join(name)
            } else {
                dir.join(format!("{name}{ext}"))
            };
            if candidate.is_file() {
                return true;
            }
        }
    }
    false
}

/// Множество агентов, которые похожи на установленные на машине.
///
/// `PATH` и `PATHEXT` берутся из `env`, а не из процесса: тесты передают
/// пустое окружение и не зависят от установленных у пользователя программ.
pub fn detect_agents(env: &HashMap<String, String>, home: &Path) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let candidate = paths::candidate_files(env, home, Platform::current());
    if candidate.iter().any(|path| path.is_file()) || which("opencode", env) {
        found.insert("opencode".to_string());
    }
    if home.join(".claude").is_dir() || which("claude", env) {
        found.insert("claude".to_string());
    }
    if home.join(".codex").is_dir() || which("codex", env) {
        found.insert("codex".to_string());
    }
    if home.join(".continue").is_dir() {
        found.insert("continue".to_string());
    }
    if home.join(".aider.conf.yml").is_file() || which("aider", env) {
        found.insert("aider".to_string());
    }

    let local = env
        .get("LOCALAPPDATA")
        .map(|value| value.trim())
        .unwrap_or("");
    let cursor_paths = [
        Path::new(local).join("Programs").join("cursor").join("Cursor.exe"),
        Path::new(local).join("Programs").join("Cursor").join("Cursor.exe"),
        home.join(".cursor"),
    ];
    if cursor_paths.iter().any(|path| path.exists()) || which("cursor", env) {
        found.insert("cursor".to_string());
    }

    let ext_roots = [
        home.join(".vscode").join("extensions"),
        home.join(".vscode-insiders").join("extensions"),
        home.join(".cursor").join("extensions"),
        home.join(".vscode-oss").join("extensions"),
    ];
    let markers: [(&str, [&str; 2]); 3] = [
        ("cline", ["saoudrizwan.claude-dev", "cline"]),
        ("roo", ["rooveterinaryinc.roo-cline", "roo-code"]),
        ("kilo", ["kilocode.kilo-code", "kilo-code"]),
    ];
    for root in ext_roots {
        let Ok(entries) = fs::read_dir(&root) else {
            continue;
        };
        let lowered: Vec<String> = entries
            .filter_map(|entry| entry.ok())
            .filter_map(|entry| entry.file_name().to_str().map(str::to_lowercase))
            .collect();
        for (target, needles) in markers {
            if lowered
                .iter()
                .any(|name| needles.iter().any(|needle| name.contains(needle)))
            {
                found.insert(target.to_string());
            }
        }
    }
    found
}

fn detail_ids(details: &[ModelDetail]) -> Vec<String> {
    details.iter().map(|model| model.id.clone()).collect()
}

fn claude_env_block(base: &str, key: &str, primary: Option<&str>) -> Map<String, Value> {
    let mut block = Map::new();
    block.insert(
        "ANTHROPIC_BASE_URL".to_string(),
        Value::String(base.to_string()),
    );
    block.insert(
        "ANTHROPIC_AUTH_TOKEN".to_string(),
        Value::String(key.to_string()),
    );
    if let Some(primary) = primary.filter(|value| !value.is_empty()) {
        block.insert(
            "ANTHROPIC_MODEL".to_string(),
            Value::String(primary.to_string()),
        );
    }
    block
}

/// Создать или обновить конфиг OpenCode.
pub fn install_opencode(
    details: &[ModelDetail],
    base: &str,
    key: &str,
    dry_run: bool,
    ctx: &Context,
) -> (Vec<String>, PathBuf) {
    let path = ctx.config.clone();
    if !path.is_file() {
        let (settings, models) = settings_and_models(details, base, key);
        let mut provider = Map::new();
        provider.insert("name".to_string(), Value::String("ReformBoss".to_string()));
        provider.insert(
            "package".to_string(),
            Value::String(OPENCODE_PACKAGE.to_string()),
        );
        provider.insert("settings".to_string(), settings);
        provider.insert("models".to_string(), models);
        let mut reformboss = Map::new();
        reformboss.insert("reformboss".to_string(), Value::Object(provider));
        let mut root = Map::new();
        root.insert(
            "$schema".to_string(),
            Value::String("https://opencode.ai/config.json".to_string()),
        );
        root.insert("providers".to_string(), Value::Object(reformboss));
        let primary = primary_model(&detail_ids(details), None).unwrap_or_default();
        root.insert(
            "model".to_string(),
            Value::String(format!("reformboss/{primary}")),
        );
        let text = serde_json::to_string_pretty(&Value::Object(root))
            .unwrap_or_else(|_| "{}".to_string())
            + "\n";
        if dry_run {
            return (
                vec![ctx.ok("opencode", &format!("создать {} (dry-run)", path.display()))],
                path,
            );
        }
        if let Err(error) = utils::atomic_write(&path, &text) {
            return (
                vec![ctx.warn("opencode", &format!("{}: {error}", path.display()))],
                path,
            );
        }
        return (
            vec![ctx.ok("opencode", &format!("создан {}", path.display()))],
            path,
        );
    }

    let raw = match read_text(&path) {
        Ok(raw) => raw,
        Err(error) => {
            return (
                vec![ctx.warn("opencode", &format!("{}: {error}", path.display()))],
                path,
            )
        }
    };
    let (merged, primary) = match merge_provider(&raw, base, key, details) {
        Ok(pair) => pair,
        Err(error) => {
            return (
                vec![ctx.warn("opencode", &format!("{}: {error}", path.display()))],
                path,
            )
        }
    };
    if dry_run {
        return (
            vec![ctx.ok(
                "opencode",
                &format!("{}: обновить провайдера (dry-run)", path.display()),
            )],
            path,
        );
    }
    let bak = match backup(&path) {
        Ok(bak) => bak,
        Err(error) => {
            return (
                vec![ctx.warn("opencode", &format!("{}: {error}", path.display()))],
                path,
            )
        }
    };
    if let Err(error) = utils::atomic_write(&path, &merged) {
        return (
            vec![ctx.warn("opencode", &format!("{}: {error}", path.display()))],
            path,
        );
    }
    let name = bak
        .file_name()
        .map(|value| value.to_string_lossy().to_string())
        .unwrap_or_default();
    let lines = vec![
        ctx.ok("opencode", &path.display().to_string()),
        ctx.paint.dim(&format!(
            "        модель: reformboss/{primary}, бэкап: {name}"
        )),
    ];
    (lines, path)
}

/// Создать или дополнить `~/.claude/settings.json` блоком `env`.
pub fn install_claude(
    details: &[ModelDetail],
    base: &str,
    key: &str,
    dry_run: bool,
    ctx: &Context,
) -> (Vec<String>, PathBuf) {
    let path = ctx.home.join(".claude").join("settings.json");
    let primary = primary_model(&detail_ids(details), None);
    let env_block = claude_env_block(base, key, primary.as_deref());
    if path.is_file() {
        let result = (|| -> Result<(), String> {
            let raw = read_text(&path).map_err(|error| error.to_string())?;
            let merged = merge_env(&raw, &env_block)?;
            if !utils::parse_ok(&merged) {
                return Err("правка сломала JSON".to_string());
            }
            if !dry_run {
                backup(&path).map_err(|error| error.to_string())?;
                utils::atomic_write(&path, &merged).map_err(|error| error.to_string())?;
            }
            Ok(())
        })();
        if let Err(error) = result {
            return (
                vec![ctx.warn("claude", &format!("{}: {error}", path.display()))],
                path,
            );
        }
    } else if !dry_run {
        let mut payload = Map::new();
        payload.insert("env".to_string(), Value::Object(env_block));
        let text = serde_json::to_string_pretty(&Value::Object(payload))
            .unwrap_or_else(|_| "{}".to_string())
            + "\n";
        if let Err(error) = utils::atomic_write(&path, &text) {
            return (
                vec![ctx.warn("claude", &format!("{}: {error}", path.display()))],
                path,
            );
        }
    }
    let message = if dry_run {
        format!("{} (dry-run)", path.display())
    } else {
        path.display().to_string()
    };
    let lines = vec![
        ctx.ok("claude", &message),
        ctx.paint.dim(
            "        Claude Code ждёт Anthropic-совместимый шлюз; для OpenAI-совместимого нужен прокси вроде claude-code-router",
        ),
    ];
    (lines, path)
}

/// Создать `~/.codex/config.toml` или дописать таблицы провайдера.
///
/// В Python перед записью кандидат проверяется `tomllib`. В Rust нет
/// TOML-зависимости, поэтому здесь структурная проверка: если провайдер уже
/// настроен, файл не трогаем, а хвост дописывается после последней строки.
pub fn install_codex(
    details: &[ModelDetail],
    base: &str,
    dry_run: bool,
    ctx: &Context,
) -> (Vec<String>, PathBuf) {
    let path = ctx.home.join(".codex").join("config.toml");
    let primary = primary_model(&detail_ids(details), None);
    if !path.is_file() {
        let text = match agents::render("codex", details, base, None, primary.as_deref()) {
            Ok(text) => text,
            Err(error) => {
                return (
                    vec![ctx.warn("codex", &format!("{}: {error}", path.display()))],
                    path,
                )
            }
        };
        if !dry_run {
            if let Err(error) = utils::atomic_write(&path, &text) {
                return (
                    vec![ctx.warn("codex", &format!("{}: {error}", path.display()))],
                    path,
                );
            }
        }
        let message = if dry_run {
            format!("{} (dry-run)", path.display())
        } else {
            format!("создан {}", path.display())
        };
        return (vec![ctx.ok("codex", &message)], path);
    }

    let existing = match read_text(&path) {
        Ok(text) => text,
        Err(error) => {
            return (
                vec![ctx.warn("codex", &format!("{}: {error}", path.display()))],
                path,
            )
        }
    };
    if existing.contains("model_providers.reformboss") {
        return (
            vec![ctx.ok(
                "codex",
                &format!("{}: провайдер уже настроен", path.display()),
            )],
            path,
        );
    }
    let models = agents::normalize(details);
    let tail = format!(
        "\n{}",
        agents::codex_tables(&models, base.trim_end_matches('/'))
    );
    let candidate = format!("{}\n{tail}", existing.trim_end_matches('\n'));
    if !dry_run {
        if let Err(error) = backup(&path) {
            return (
                vec![ctx.warn("codex", &format!("{}: {error}", path.display()))],
                path,
            );
        }
        if let Err(error) = utils::atomic_write(&path, &candidate) {
            return (
                vec![ctx.warn("codex", &format!("{}: {error}", path.display()))],
                path,
            );
        }
    }
    let message = if dry_run {
        format!("{} (dry-run)", path.display())
    } else {
        format!("{}: добавлены таблицы", path.display())
    };
    let lines = vec![
        ctx.ok("codex", &message),
        ctx.paint.dim("        ключ берётся из REFORMBOSS_API_KEY"),
    ];
    (lines, path)
}

fn write_new_config(
    target: &str,
    details: &[ModelDetail],
    base: &str,
    key: &str,
    dry_run: bool,
    path: &Path,
    ctx: &Context,
) -> (Vec<String>, PathBuf) {
    let primary = primary_model(&detail_ids(details), None);
    let text = match agents::render(target, details, base, Some(key), primary.as_deref()) {
        Ok(text) => text,
        Err(error) => {
            return (
                vec![ctx.warn(target, &format!("{}: {error}", path.display()))],
                path.to_path_buf(),
            )
        }
    };
    if !dry_run {
        if let Err(error) = utils::atomic_write(path, &text) {
            return (
                vec![ctx.warn(target, &format!("{}: {error}", path.display()))],
                path.to_path_buf(),
            );
        }
    }
    let message = if dry_run {
        format!("{} (dry-run)", path.display())
    } else {
        format!("создан {}", path.display())
    };
    (vec![ctx.ok(target, &message)], path.to_path_buf())
}

/// Создать `~/.continue/config.yaml` или сохранить фрагмент в кеш.
pub fn install_continue(
    details: &[ModelDetail],
    base: &str,
    key: &str,
    dry_run: bool,
    ctx: &Context,
) -> (Vec<String>, PathBuf) {
    let path = ctx.home.join(".continue").join("config.yaml");
    if !path.is_file() {
        return write_new_config("continue", details, base, key, dry_run, &path, ctx);
    }
    write_snippet(
        "continue",
        details,
        base,
        key,
        dry_run,
        &format!("допиши блок models в {}", path.display()),
        ctx,
    )
}

/// Создать `~/.aider.conf.yml` или сохранить фрагмент в кеш.
pub fn install_aider(
    details: &[ModelDetail],
    base: &str,
    key: &str,
    dry_run: bool,
    ctx: &Context,
) -> (Vec<String>, PathBuf) {
    let path = ctx.home.join(".aider.conf.yml");
    if !path.is_file() {
        return write_new_config("aider", details, base, key, dry_run, &path, ctx);
    }
    write_snippet(
        "aider",
        details,
        base,
        key,
        dry_run,
        &format!("перенеси строки из фрагмента в {}", path.display()),
        ctx,
    )
}

/// Записать фрагмент конфига в `agent-configs` кеша rb-tui.
pub fn write_snippet(
    target: &str,
    details: &[ModelDetail],
    base: &str,
    key: &str,
    dry_run: bool,
    instruction: &str,
    ctx: &Context,
) -> (Vec<String>, PathBuf) {
    let primary = primary_model(&detail_ids(details), None);
    let path = snippet_dir(ctx).join(format!(
        "reformboss.{target}{}",
        agents::extension(target)
    ));
    let text = match agents::render(target, details, base, Some(key), primary.as_deref()) {
        Ok(text) => text,
        Err(error) => {
            return (
                vec![ctx.warn(target, &format!("{}: {error}", path.display()))],
                path,
            )
        }
    };
    if !dry_run {
        if let Err(error) = utils::atomic_write(&path, &text) {
            return (
                vec![ctx.warn(target, &format!("{}: {error}", path.display()))],
                path,
            );
        }
    }
    let message = if dry_run {
        format!("{} (dry-run)", path.display())
    } else {
        format!("фрагмент: {}", path.display())
    };
    let lines = vec![
        ctx.ok(target, &message),
        ctx.paint.dim(&format!("        {instruction}")),
    ];
    (lines, path)
}

/// Фрагмент для агента, который не умеет писать конфиг сам (Cline, Roo, Cursor).
pub fn install_snippet(
    target: &str,
    details: &[ModelDetail],
    base: &str,
    key: &str,
    dry_run: bool,
    ctx: &Context,
) -> (Vec<String>, PathBuf) {
    let hint = match target {
        "cline" => "Cline -> Settings -> API Provider: OpenAI Compatible, поля из фрагмента",
        "roo" => "Roo Code -> Providers -> OpenAI Compatible, поля из фрагмента",
        "kilo" => "Kilo Code -> Providers -> OpenAI Compatible, поля из фрагмента",
        "cursor" => "Cursor -> Settings -> Models -> OpenAI API (значения из фрагмента)",
        "openai" => "любой OpenAI-совместимый агент: baseURL, apiKey, model",
        _ => "перенеси значения в настройки агента",
    };
    write_snippet(target, details, base, key, dry_run, hint, ctx)
}

fn install_target(
    target: &str,
    details: &[ModelDetail],
    base: &str,
    key: &str,
    dry_run: bool,
    ctx: &Context,
) -> (Vec<String>, PathBuf) {
    match target {
        "opencode" => install_opencode(details, base, key, dry_run, ctx),
        "claude" => install_claude(details, base, key, dry_run, ctx),
        "codex" => install_codex(details, base, dry_run, ctx),
        "continue" => install_continue(details, base, key, dry_run, ctx),
        "aider" => install_aider(details, base, key, dry_run, ctx),
        _ => install_snippet(target, details, base, key, dry_run, ctx),
    }
}

/// Выбрать агентов для настройки: запрошенные, найденные или OpenCode.
pub fn select_targets(
    requested: Option<&[String]>,
    env: &HashMap<String, String>,
    home: &Path,
) -> Vec<String> {
    let all: Vec<String> = agents::targets()
        .into_iter()
        .map(str::to_string)
        .collect();
    if let Some(requested) = requested.filter(|list| !list.is_empty()) {
        let names: Vec<String> = requested
            .iter()
            .filter(|name| all.contains(name))
            .cloned()
            .collect();
        if requested.iter().any(|name| name == "all") || names.is_empty() {
            return all;
        }
        return names;
    }
    let detected = detect_agents(env, home);
    let ordered: Vec<String> = all
        .into_iter()
        .filter(|name| detected.contains(name))
        .collect();
    if ordered.is_empty() {
        vec!["opencode".to_string()]
    } else {
        ordered
    }
}

fn say(out: &mut dyn Write, lines: &mut Vec<String>, line: impl Into<String>) {
    let text = line.into();
    let _ = writeln!(out, "{text}");
    lines.push(text);
}

/// Выполнить настройку с сетевым каталогом через [`catalog::fetch_with`].
pub fn run(
    options: RunOptions,
    ctx: &Context,
    settings: &Map<String, Value>,
    out: &mut dyn Write,
) -> (Vec<String>, i32) {
    run_with(options, ctx, settings, out, |source, base, key| {
        catalog::fetch_with(source, base, key, None, &ctx.env, &ctx.home)
    })
}

/// Выполнить настройку с переданным загрузчиком каталога.
///
/// Возвращает `(строки вывода, код возврата)`; `fetch` зовётся как
/// `(источник, шлюз, ключ)` и в тестах подменяется без сети.
pub fn run_with<F>(
    options: RunOptions,
    ctx: &Context,
    settings: &Map<String, Value>,
    out: &mut dyn Write,
    fetch: F,
) -> (Vec<String>, i32)
where
    F: Fn(&str, Option<&str>, Option<&str>) -> Result<Catalog, String>,
{
    let paint = ctx.paint;
    let mut lines = Vec::new();
    say(out, &mut lines, paint.bold("  НАСТРОЙКА rb-tui"));
    say(out, &mut lines, "");

    let (mut resolved, mut source) = resolve_key(ctx, options.key.as_deref(), settings);
    if resolved.is_none() {
        let interactive = options
            .interactive
            .unwrap_or_else(|| io::stdin().is_terminal());
        if interactive {
            let _ = write!(out, "  Вставь API-ключ ReformBoss: ");
            let _ = out.flush();
            let mut line = String::new();
            if io::stdin().read_line(&mut line).is_ok() {
                let value = line.trim().to_string();
                if !value.is_empty() {
                    resolved = Some(value);
                    source = Some("ввод вручную".to_string());
                }
            }
        }
        if resolved.is_none() {
            say(
                out,
                &mut lines,
                paint.red(
                    "  ключ не найден: укажи --key, переменную REFORMBOSS_API_KEY или запусти из терминала",
                ),
            );
            return (lines, 1);
        }
    }
    let resolved_key = resolved.unwrap_or_default();
    let source = source.unwrap_or_default();
    let base = resolve_base(options.base_url.as_deref(), settings, &ctx.env);
    say(
        out,
        &mut lines,
        paint.dim(&format!("  ключ: {source}   шлюз: {base}")),
    );

    let catalog_data = match fetch("api", Some(&base), Some(&resolved_key)) {
        Ok(data) => data,
        Err(error) => {
            say(
                out,
                &mut lines,
                paint.red(&format!("  ключ не принят: {error}")),
            );
            return (lines, 1);
        }
    };
    if catalog_data.models.is_empty() {
        say(
            out,
            &mut lines,
            paint.red("  каталог пуст: шлюз вернул 0 моделей"),
        );
        return (lines, 1);
    }
    say(
        out,
        &mut lines,
        paint.green(&format!(
            "  ключ рабочий, каталог: {} моделей",
            catalog_data.models.len()
        )),
    );
    say(out, &mut lines, "");

    if !options.dry_run {
        if let Err(error) = utils::save_stored_key(&ctx.cache, &resolved_key) {
            say(
                out,
                &mut lines,
                paint.red(&format!("  не удалось сохранить ключ: {error}")),
            );
            return (lines, 1);
        }
        say(
            out,
            &mut lines,
            paint.dim("  ключ сохранён в кеш rb-tui (rb-tui будет брать его автоматически)"),
        );
        say(out, &mut lines, "");
    }

    let targets = select_targets(options.agents.as_deref(), &ctx.env, &ctx.home);
    let detected = detect_agents(&ctx.env, &ctx.home);
    say(
        out,
        &mut lines,
        paint.bold(&format!("  АГЕНТЫ ({})", targets.len())),
    );
    for target in &targets {
        let note = if detected.contains(target) {
            String::new()
        } else {
            paint.dim("  [не найден, поставлен по запросу]")
        };
        let (chunk, _path) = install_target(
            target,
            &catalog_data.details,
            &base,
            &resolved_key,
            options.dry_run,
            ctx,
        );
        for line in chunk {
            say(out, &mut lines, line);
        }
        if !note.is_empty() {
            say(out, &mut lines, format!("       {note}"));
        }
    }
    say(out, &mut lines, "");
    say(
        out,
        &mut lines,
        paint.dim("  проверка после настройки: rb-tui doctor"),
    );
    if !options.dry_run {
        say(
            out,
            &mut lines,
            paint.dim("  вернуть бэкапы: удалить файлы рядом с конфигом с суффиксом .bak-*"),
        );
    }
    (lines, 0)
}

fn check_config(
    config_path: &Path,
    live: &HashSet<String>,
    paint: Paint,
    out: &mut dyn Write,
) -> i32 {
    if !config_path.is_file() {
        let _ = writeln!(
            out,
            "  {}  {} нет: rb-tui setup создаст его",
            paint.yellow("!!"),
            config_path.display()
        );
        return 0;
    }
    let raw = match read_text(config_path) {
        Ok(raw) => raw,
        Err(error) => {
            let _ = writeln!(
                out,
                "  {}  {}: {error}",
                paint.red("!!"),
                config_path.display()
            );
            return 1;
        }
    };
    let Some(scan) = scan_jsonc(&raw) else {
        let _ = writeln!(
            out,
            "  {}  {}: не JSON-объект",
            paint.red("!!"),
            config_path.display()
        );
        return 1;
    };
    let Some(container) = container_key(&scan.members) else {
        let _ = writeln!(
            out,
            "  {}  {}: нет провайдера reformboss",
            paint.yellow("!!"),
            config_path.display()
        );
        return 1;
    };
    let data = match serde_json::from_str::<Value>(&utils::strip_jsonc(&raw)) {
        Ok(value) => value,
        Err(error) => {
            let _ = writeln!(
                out,
                "  {}  {}: {error}",
                paint.red("!!"),
                config_path.display()
            );
            return 1;
        }
    };
    let provider = data
        .get(container)
        .and_then(Value::as_object)
        .and_then(|object| object.get("reformboss"))
        .and_then(Value::as_object);
    let models = provider
        .and_then(|object| object.get("models"))
        .and_then(Value::as_object);
    let count = models.map(Map::len).unwrap_or(0);
    let _ = writeln!(
        out,
        "{}",
        format!(
            "  {}  {container}.reformboss: {count} моделей",
            paint.green("OK")
        )
    );

    let mut problems = 0;
    if !live.is_empty() {
        if let Some(models) = models {
            let stale: Vec<&String> = models
                .keys()
                .filter(|model| !live.contains(model.as_str()))
                .collect();
            if !stale.is_empty() {
                let names: Vec<&str> = stale.iter().take(5).map(|name| name.as_str()).collect();
                let suffix = if stale.len() > 5 { " ..." } else { "" };
                let _ = writeln!(
                    out,
                    "  {}  {} моделей нет в каталоге: {}{suffix}",
                    paint.yellow("!!"),
                    stale.len(),
                    names.join(", ")
                );
                problems += 1;
            }
        }
        if let Some(object) = data.as_object() {
            for key_name in ["model", "small_model"] {
                let Some(Value::String(value)) = object.get(key_name) else {
                    continue;
                };
                let model_id = value
                    .split_once('/')
                    .map(|(_, rest)| rest)
                    .unwrap_or(value.as_str());
                if !live.contains(model_id) {
                    let _ = writeln!(
                        out,
                        "  {}  {key_name} = {value} - модели нет в каталоге",
                        paint.yellow("!!")
                    );
                    problems += 1;
                }
            }
        }
    }
    problems
}

/// Проверить ключ, каталог и конфиги агентов через [`catalog::fetch_with`].
pub fn doctor(settings: &Map<String, Value>, ctx: &Context, out: &mut dyn Write) -> i32 {
    doctor_with(settings, ctx, out, |source, base, key| {
        catalog::fetch_with(source, base, key, None, &ctx.env, &ctx.home)
    })
}

/// Проверить ключ, каталог и конфиги агентов с переданным загрузчиком.
pub fn doctor_with<F>(
    settings: &Map<String, Value>,
    ctx: &Context,
    out: &mut dyn Write,
    fetch: F,
) -> i32
where
    F: Fn(&str, Option<&str>, Option<&str>) -> Result<Catalog, String>,
{
    let paint = ctx.paint;
    let mut problems = 0i32;
    let _ = writeln!(out, "{}", paint.bold("  ДИАГНОСТИКА rb-tui"));
    let _ = writeln!(out);

    let (resolved, source) = resolve_key(ctx, None, settings);
    if resolved.is_some() {
        let _ = writeln!(
            out,
            "  {}  ключ: {}",
            paint.green("OK"),
            source.unwrap_or_default()
        );
    } else {
        let _ = writeln!(out, "  {}  ключ не найден (rb-tui setup)", paint.red("!!"));
        problems += 1;
    }

    let base = resolve_base(None, settings, &ctx.env);
    let _ = writeln!(out, "  ..  шлюз: {base}");
    let mut live: HashSet<String> = HashSet::new();
    if let Some(resolved) = resolved.as_deref() {
        match fetch("api", Some(&base), Some(resolved)) {
            Err(error) => {
                let _ = writeln!(out, "  {}  каталог: {error}", paint.red("!!"));
                problems += 1;
            }
            Ok(data) if data.models.is_empty() => {
                let _ = writeln!(
                    out,
                    "  {}  каталог пуст: шлюз вернул 0 моделей",
                    paint.red("!!")
                );
                problems += 1;
            }
            Ok(data) => {
                let _ = writeln!(
                    out,
                    "  {}  каталог: {} моделей",
                    paint.green("OK"),
                    data.models.len()
                );
                live = data.models.into_iter().collect();
            }
        }
    }

    let stored = utils::load_stored_key(&ctx.cache);
    let stored_path = ctx.cache.join(app::KEY_FILE);
    let _ = writeln!(
        out,
        "  {}  сохранённый ключ: {}",
        if stored.is_some() { "OK" } else { ".." },
        if stored.is_some() {
            stored_path.display().to_string()
        } else {
            "нет".to_string()
        }
    );
    let _ = writeln!(out);

    let _ = writeln!(out, "{}", paint.bold("  OPENCODE"));
    problems += check_config(&ctx.config, &live, paint, out);

    let _ = writeln!(out);
    let _ = writeln!(out, "{}", paint.bold("  ДРУГИЕ АГЕНТЫ"));
    let checks = [
        ("claude", ctx.home.join(".claude").join("settings.json")),
        ("codex", ctx.home.join(".codex").join("config.toml")),
        ("continue", ctx.home.join(".continue").join("config.yaml")),
        ("aider", ctx.home.join(".aider.conf.yml")),
    ];
    let detected = detect_agents(&ctx.env, &ctx.home);
    for target in agents::targets() {
        if target == "opencode" {
            continue;
        }
        let snippet = snippet_dir(ctx).join(format!(
            "reformboss.{target}{}",
            agents::extension(target)
        ));
        let configured = checks
            .iter()
            .find(|(name, _)| *name == target)
            .map(|(_, path)| path)
            .filter(|path| path.is_file());
        if let Some(path) = configured {
            let _ = writeln!(
                out,
                "  {}  {target:<9} {}",
                paint.green("OK"),
                path.display()
            );
        } else if snippet.is_file() {
            let _ = writeln!(
                out,
                "  {}  {target:<9} фрагмент: {}",
                paint.green("OK"),
                snippet.display()
            );
        } else if detected.contains(target) {
            let _ = writeln!(
                out,
                "  {}  {target:<9} найден, но не настроен (rb-tui setup --agent {target})",
                paint.yellow("..")
            );
        } else {
            let _ = writeln!(
                out,
                "  {}  {target:<9} не найден",
                paint.dim("--")
            );
        }
    }
    let _ = writeln!(out);
    if problems > 0 {
        let _ = writeln!(
            out,
            "{}",
            paint.red(&format!(
                "  проблем: {problems}. Исправление: rb-tui setup"
            ))
        );
        1
    } else {
        let _ = writeln!(out, "{}", paint.green("  всё настроено"));
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::CatalogMeta;
    use crate::picker;
    use serde_json::json;

    fn details() -> Vec<ModelDetail> {
        vec![
            ModelDetail {
                id: "deepseek-v4-pro".to_string(),
                name: "DeepSeek V4 Pro".to_string(),
                provider: "iishko".to_string(),
                ..ModelDetail::default()
            },
            ModelDetail {
                id: "deepseek-v4-flash".to_string(),
                name: "DeepSeek V4 Flash".to_string(),
                provider: "iishko".to_string(),
                ..ModelDetail::default()
            },
        ]
    }

    fn json_value(text: &str) -> Value {
        serde_json::from_str(&utils::strip_jsonc(text)).unwrap()
    }

    fn env_map(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    fn settings(pairs: &[(&str, &str)]) -> Map<String, Value> {
        let mut result = Map::new();
        for (key, value) in pairs {
            result.insert(key.to_string(), Value::String(value.to_string()));
        }
        result
    }

    fn context(root: &Path, env: HashMap<String, String>, config: PathBuf) -> Context {
        Context::new(
            env,
            root.to_path_buf(),
            root.join("cache"),
            config,
            Paint::new(false),
        )
    }

    fn live_catalog() -> Catalog {
        Catalog {
            models: vec![
                "deepseek-v4-pro".to_string(),
                "deepseek-v4-flash".to_string(),
            ],
            owned: BTreeMap::new(),
            meta: CatalogMeta::api(),
            details: details(),
        }
    }

    fn ok_fetch(
        _source: &str,
        _base: Option<&str>,
        _key: Option<&str>,
    ) -> Result<Catalog, String> {
        Ok(live_catalog())
    }

    #[test]
    fn insert_into_empty_object() {
        let out = insert_member("{}", 0, 1, "\"a\": 1");
        assert_eq!(json_value(&out), json!({"a": 1}));
    }

    #[test]
    fn insert_after_last_member() {
        let text = "{\n  \"a\": 1\n}";
        let close = text.rfind('}').unwrap();
        let out = insert_member(text, 0, close, "\"b\": 2");
        assert_eq!(json_value(&out), json!({"a": 1, "b": 2}));
    }

    #[test]
    fn insert_with_trailing_comma() {
        let text = "{\n  \"a\": 1,\n}";
        let close = text.rfind('}').unwrap();
        let out = insert_member(text, 0, close, "\"b\": 2");
        assert_eq!(json_value(&out), json!({"a": 1, "b": 2}));
    }

    #[test]
    fn insert_keeps_comments() {
        let text = "{\n  // верх\n  \"a\": 1 // хвост\n}";
        let close = text.rfind('}').unwrap();
        let out = insert_member(text, 0, close, "\"b\": 2");
        assert_eq!(json_value(&out), json!({"a": 1, "b": 2}));
        assert!(out.contains("// верх"));
        assert!(out.contains("// хвост"));
    }

    #[test]
    fn new_config_gets_v2_provider() {
        let (out, primary) = merge_provider("{}", "https://x/v1", "k", &details()).unwrap();
        let data = json_value(&out);
        assert_eq!(primary, "deepseek-v4-flash");
        let prov = &data["providers"]["reformboss"];
        let mut keys: Vec<String> = prov["models"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        keys.sort();
        assert_eq!(keys, vec!["deepseek-v4-flash", "deepseek-v4-pro"]);
        assert_eq!(prov["settings"]["apiKey"], "k");
        assert_eq!(prov["package"], OPENCODE_PACKAGE);
        assert_eq!(prov["name"], "ReformBoss");
    }

    #[test]
    fn existing_provider_is_replaced_not_duplicated() {
        let raw = json!({
            "provider": {"reformboss": {"models": {"old": {}}, "settings": {}}},
        })
        .to_string();
        let (out, _primary) = merge_provider(&raw, "https://x/v1", "k", &details()).unwrap();
        let data = json_value(&out);
        assert_eq!(out.matches("\"reformboss\"").count(), 1);
        let mut keys: Vec<String> = data["provider"]["reformboss"]["models"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        keys.sort();
        assert_eq!(keys, vec!["deepseek-v4-flash", "deepseek-v4-pro"]);
    }

    #[test]
    fn unknown_provider_keys_survive() {
        let raw = json!({
            "provider": {"reformboss": {
                "npm": "@ai-sdk/openai-compatible",
                "name": "ReformBoss",
                "options": {"baseURL": "old", "apiKey": "old-key"},
                "models": {},
            }},
        })
        .to_string();
        let (out, _primary) = merge_provider(&raw, "https://x/v1", "k", &details()).unwrap();
        let prov = &json_value(&out)["provider"]["reformboss"];
        assert_eq!(prov["npm"], "@ai-sdk/openai-compatible");
        assert_eq!(prov["name"], "ReformBoss");
        assert_eq!(prov["options"]["apiKey"], "k");
        assert_eq!(prov["options"]["baseURL"], "https://x/v1");
    }

    #[test]
    fn stale_model_ref_is_fixed() {
        let raw = json!({
            "provider": {},
            "model": "reformboss/gone",
            "small_model": "reformboss/gone",
        })
        .to_string();
        let (out, primary) = merge_provider(&raw, "https://x/v1", "k", &details()).unwrap();
        let data = json_value(&out);
        assert_eq!(data["model"], format!("reformboss/{primary}"));
        assert_eq!(data["small_model"], format!("reformboss/{primary}"));
    }

    #[test]
    fn live_model_ref_is_kept() {
        let raw = json!({
            "provider": {},
            "model": "reformboss/deepseek-v4-flash",
        })
        .to_string();
        let (out, _primary) = merge_provider(&raw, "https://x/v1", "k", &details()).unwrap();
        assert_eq!(
            json_value(&out)["model"],
            "reformboss/deepseek-v4-flash"
        );
    }

    #[test]
    fn foreign_provider_ref_is_kept() {
        let raw = json!({"provider": {}, "model": "other/some-model"}).to_string();
        let (out, _primary) = merge_provider(&raw, "https://x/v1", "k", &details()).unwrap();
        assert_eq!(json_value(&out)["model"], "other/some-model");
    }

    #[test]
    fn existing_v2_provider_gains_package() {
        let raw = json!({"providers": {"reformboss": {"models": {}}}}).to_string();
        let (out, _primary) = merge_provider(&raw, "https://x/v1", "k", &details()).unwrap();
        let prov = &json_value(&out)["providers"]["reformboss"];
        assert_eq!(prov["package"], OPENCODE_PACKAGE);
        assert_eq!(prov["name"], "ReformBoss");
    }

    #[test]
    fn existing_legacy_provider_stays_legacy() {
        let raw = json!({"provider": {"reformboss": {"models": {}}}}).to_string();
        let (out, _primary) = merge_provider(&raw, "https://x/v1", "k", &details()).unwrap();
        let data = json_value(&out);
        assert!(data["provider"]["reformboss"].get("package").is_none());
        assert!(data.get("providers").is_none());
    }

    #[test]
    fn broken_json_is_an_error() {
        assert!(merge_provider("{", "https://x/v1", "k", &details()).is_err());
    }

    #[test]
    fn merge_env_creates_env_block() {
        let mut block = Map::new();
        block.insert("A".to_string(), Value::String("1".to_string()));
        block.insert("B".to_string(), Value::String("2".to_string()));
        let out = merge_env("{}", &block).unwrap();
        assert_eq!(json_value(&out), json!({"env": {"A": "1", "B": "2"}}));
    }

    #[test]
    fn merge_env_adds_to_existing_env() {
        let raw = "{\n  \"env\": {\n    \"KEEP\": \"1\"\n  }\n}";
        let mut block = Map::new();
        block.insert("A".to_string(), Value::String("2".to_string()));
        let out = merge_env(raw, &block).unwrap();
        assert_eq!(
            json_value(&out),
            json!({"env": {"KEEP": "1", "A": "2"}})
        );
    }

    #[test]
    fn explicit_key_wins() {
        let tmp = tempfile::tempdir().unwrap();
        let ctx = context(
            tmp.path(),
            env_map(&[("REFORMBOSS_API_KEY", "env")]),
            tmp.path().join("opencode.json"),
        );
        let (key, source) = resolve_key(&ctx, Some("explicit"), &Map::new());
        assert_eq!(key.as_deref(), Some("explicit"));
        assert_eq!(source.as_deref(), Some("--key"));
    }

    #[test]
    fn known_env_names_are_checked() {
        for name in KEY_ENVS {
            let tmp = tempfile::tempdir().unwrap();
            let value = format!("v-{name}");
            let ctx = context(
                tmp.path(),
                env_map(&[(name, value.as_str())]),
                tmp.path().join("opencode.json"),
            );
            let (key, source) = resolve_key(&ctx, None, &Map::new());
            assert_eq!(key.as_deref(), Some(value.as_str()));
            assert!(source.unwrap().contains(name));
        }
    }

    #[test]
    fn config_key_is_resolved() {
        let tmp = tempfile::tempdir().unwrap();
        let ctx = context(tmp.path(), HashMap::new(), tmp.path().join("opencode.json"));
        let (key, source) = resolve_key(&ctx, None, &settings(&[("apiKey", "cfg")]));
        assert_eq!(key.as_deref(), Some("cfg"));
        assert!(source.unwrap().contains("конфиг"));
    }

    #[test]
    fn stored_key_is_resolved() {
        let tmp = tempfile::tempdir().unwrap();
        let ctx = context(tmp.path(), HashMap::new(), tmp.path().join("opencode.json"));
        utils::save_stored_key(&ctx.cache, "stored").unwrap();
        let (key, _source) = resolve_key(&ctx, None, &Map::new());
        assert_eq!(key.as_deref(), Some("stored"));
    }

    #[test]
    fn missing_key_is_none() {
        let tmp = tempfile::tempdir().unwrap();
        let ctx = context(tmp.path(), HashMap::new(), tmp.path().join("opencode.json"));
        assert_eq!(resolve_key(&ctx, None, &Map::new()), (None, None));
    }

    #[test]
    fn base_default_and_trailing_slash() {
        assert_eq!(
            resolve_base(None, &Map::new(), &HashMap::new()),
            "https://api.reformboss.com/v1"
        );
        assert_eq!(
            resolve_base(
                Some("https://a/v1/"),
                &Map::new(),
                &HashMap::new()
            ),
            "https://a/v1"
        );
    }

    #[test]
    fn primary_model_falls_back_to_prefs() {
        let models = detail_ids(&details());
        assert_eq!(
            primary_model(&models, None).as_deref(),
            Some("deepseek-v4-flash")
        );
    }

    #[test]
    fn primary_model_uses_live_report() {
        let models = vec![
            "deepseek-v4-pro".to_string(),
            "kimi-k3".to_string(),
        ];
        let mut report = picker::Report::default();
        report.ok = true;
        report.models.insert(
            "deepseek-v4-pro".to_string(),
            picker::ModelInfo {
                state: "down".to_string(),
                uptime: Some(0.0),
                ..picker::ModelInfo::default()
            },
        );
        report.models.insert(
            "kimi-k3".to_string(),
            picker::ModelInfo {
                state: "up".to_string(),
                uptime: Some(99.0),
                ..picker::ModelInfo::default()
            },
        );
        assert_eq!(
            primary_model(&models, Some(&report)).as_deref(),
            Some("kimi-k3")
        );
    }

    #[test]
    fn detects_by_dirs_and_extensions() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join(".claude")).unwrap();
        fs::create_dir_all(root.join(".codex")).unwrap();
        fs::create_dir_all(root.join(".continue")).unwrap();
        fs::create_dir_all(
            root.join(".vscode")
                .join("extensions")
                .join("saoudrizwan.claude-dev-1.0"),
        )
        .unwrap();
        fs::create_dir_all(
            root.join(".vscode")
                .join("extensions")
                .join("rooveterinaryinc.roo-cline-1"),
        )
        .unwrap();
        let found = detect_agents(&HashMap::new(), root);
        for target in ["claude", "codex", "continue", "cline", "roo"] {
            assert!(found.contains(target), "{target}");
        }
        assert!(!found.contains("kilo"));
    }

    #[test]
    fn empty_machine_detects_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(detect_agents(&HashMap::new(), tmp.path()).is_empty());
    }

    fn bad_fetch(
        _source: &str,
        _base: Option<&str>,
        _key: Option<&str>,
    ) -> Result<Catalog, String> {
        Err("HTTP 401".to_string())
    }

    fn forbidden_fetch(
        _source: &str,
        _base: Option<&str>,
        _key: Option<&str>,
    ) -> Result<Catalog, String> {
        Err("HTTP 403".to_string())
    }

    fn empty_fetch(
        _source: &str,
        _base: Option<&str>,
        _key: Option<&str>,
    ) -> Result<Catalog, String> {
        Ok(Catalog {
            models: Vec::new(),
            owned: BTreeMap::new(),
            meta: CatalogMeta::api(),
            details: Vec::new(),
        })
    }

    fn base_options() -> RunOptions {
        RunOptions {
            key: Some("k".to_string()),
            base_url: None,
            agents: Some(vec!["opencode".to_string()]),
            dry_run: false,
            interactive: Some(false),
        }
    }

    fn write_configured(path: &Path, models: &[&str], model: &str) {
        let mut models_map = Map::new();
        for mid in models {
            models_map.insert((*mid).to_string(), json!({}));
        }
        let payload = json!({
            "provider": {"reformboss": {
                "settings": {"baseURL": "https://x/v1", "apiKey": "k"},
                "models": models_map,
            }},
            "model": model,
        });
        fs::write(path, serde_json::to_string(&payload).unwrap()).unwrap();
    }

    #[test]
    fn opencode_creates_config() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let path = root.join("opencode.json");
        let ctx = context(root, HashMap::new(), path.clone());
        let (lines, returned) = install_opencode(&details(), "https://x/v1", "k", false, &ctx);
        assert!(returned.is_file());
        assert!(lines.join("\n").contains("OK"));
        let data = json_value(&read_text(&returned).unwrap());
        assert_eq!(data["model"], "reformboss/deepseek-v4-flash");
    }

    #[test]
    fn opencode_updates_existing_with_backup() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let path = root.join("opencode.json");
        let raw = json!({
            "provider": {"reformboss": {"models": {"old": {}}}},
        })
        .to_string();
        fs::write(&path, raw).unwrap();
        let ctx = context(root, HashMap::new(), path.clone());
        install_opencode(&details(), "https://x/v1", "k", false, &ctx);
        let data = json_value(&read_text(&path).unwrap());
        let mut keys: Vec<String> = data["provider"]["reformboss"]["models"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        keys.sort();
        assert_eq!(keys, vec!["deepseek-v4-flash", "deepseek-v4-pro"]);
        let backups = fs::read_dir(root)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
            .filter(|name| name.starts_with("opencode.json.bak-"))
            .count();
        assert_eq!(backups, 1);
    }

    #[test]
    fn codex_creates_config() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let ctx = context(root, HashMap::new(), root.join("opencode.json"));
        let (lines, path) = install_codex(&details(), "https://x/v1", false, &ctx);
        assert!(lines.join("\n").contains("OK"));
        let text = read_text(&path).unwrap();
        assert!(text.contains("model_provider = \"reformboss\""));
        assert!(text.contains("[model_providers.reformboss]"));
        assert!(text.contains("deepseek-v4-flash"));
    }

    #[test]
    fn codex_appends_to_existing() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let path = root.join(".codex").join("config.toml");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "model = \"gpt-5\"\n").unwrap();
        let ctx = context(root, HashMap::new(), root.join("opencode.json"));
        install_codex(&details(), "https://x/v1", false, &ctx);
        let text = read_text(&path).unwrap();
        assert!(text.contains("[model_providers.reformboss]"));
        assert!(text.contains("model = \"gpt-5\""));
        assert_eq!(text.matches("[model_providers.reformboss]").count(), 1);
        let (lines, _) = install_codex(&details(), "https://x/v1", false, &ctx);
        assert!(lines.join("\n").contains("уже настроен"));
        let again = read_text(&path).unwrap();
        assert_eq!(again, text);
    }

    #[test]
    fn claude_merges_env() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let path = root.join(".claude").join("settings.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, json!({"env": {"KEEP": "1"}}).to_string()).unwrap();
        let ctx = context(root, HashMap::new(), root.join("opencode.json"));
        install_claude(&details(), "https://x/v1", "k", false, &ctx);
        let data = json_value(&read_text(&path).unwrap());
        assert_eq!(data["env"]["KEEP"], "1");
        assert_eq!(data["env"]["ANTHROPIC_AUTH_TOKEN"], "k");
        assert_eq!(data["env"]["ANTHROPIC_BASE_URL"], "https://x/v1");
        assert_eq!(data["env"]["ANTHROPIC_MODEL"], "deepseek-v4-flash");
    }

    #[test]
    fn snippet_is_written_to_cache() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let ctx = context(root, HashMap::new(), root.join("opencode.json"));
        let (_lines, path) =
            install_snippet("cline", &details(), "https://x/v1", "k", false, &ctx);
        assert!(path.is_file());
        assert!(path.to_string_lossy().contains("cline"));
        assert!(path.starts_with(root.join("cache").join("agent-configs")));
    }

    #[test]
    fn run_dry_run_writes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let config = root.join("opencode.json");
        let ctx = context(root, HashMap::new(), config.clone());
        let mut options = base_options();
        options.dry_run = true;
        let mut out = Vec::new();
        let (lines, code) = run_with(options, &ctx, &Map::new(), &mut out, ok_fetch);
        assert_eq!(code, 0);
        assert!(!config.exists());
        assert!(!ctx.cache.join("key.txt").exists());
        assert!(lines.join("\n").contains("dry-run"));
        assert_eq!(String::from_utf8(out).unwrap().lines().count(), lines.len());
    }

    #[test]
    fn run_bad_key_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let ctx = context(root, HashMap::new(), root.join("opencode.json"));
        let mut out = Vec::new();
        let (_lines, code) = run_with(base_options(), &ctx, &Map::new(), &mut out, bad_fetch);
        assert_eq!(code, 1);
    }

    #[test]
    fn run_empty_catalog_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let ctx = context(root, HashMap::new(), root.join("opencode.json"));
        let mut out = Vec::new();
        let (lines, code) = run_with(base_options(), &ctx, &Map::new(), &mut out, empty_fetch);
        assert_eq!(code, 1);
        assert!(lines.join("\n").contains("каталог пуст"));
    }

    #[test]
    fn run_saves_key() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let config = root.join("opencode.json");
        let ctx = context(root, HashMap::new(), config.clone());
        let mut out = Vec::new();
        let (_lines, code) = run_with(base_options(), &ctx, &Map::new(), &mut out, ok_fetch);
        assert_eq!(code, 0);
        assert_eq!(utils::load_stored_key(&ctx.cache).as_deref(), Some("k"));
        assert!(config.is_file());
    }

    #[test]
    fn doctor_reports_configured_config() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let config = root.join("opencode.json");
        write_configured(
            &config,
            &["deepseek-v4-pro", "deepseek-v4-flash"],
            "reformboss/deepseek-v4-pro",
        );
        let ctx = context(root, HashMap::new(), config);
        let cfg = settings(&[("apiKey", "k"), ("baseURL", "https://x/v1")]);
        let mut out = Vec::new();
        let code = doctor_with(&cfg, &ctx, &mut out, ok_fetch);
        assert_eq!(code, 0, "{}", String::from_utf8_lossy(&out));
    }

    #[test]
    fn doctor_catalog_error_does_not_crash() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let config = root.join("opencode.json");
        write_configured(&config, &["deepseek-v4-pro"], "reformboss/deepseek-v4-pro");
        let ctx = context(root, HashMap::new(), config);
        let cfg = settings(&[("apiKey", "k"), ("baseURL", "https://x/v1")]);
        let mut out = Vec::new();
        let code = doctor_with(&cfg, &ctx, &mut out, forbidden_fetch);
        assert_eq!(code, 1);
        assert!(String::from_utf8(out).unwrap().contains("HTTP 403"));
    }

    #[test]
    fn doctor_flags_stale_model() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let config = root.join("opencode.json");
        write_configured(
            &config,
            &["gone", "deepseek-v4-pro"],
            "reformboss/gone",
        );
        let ctx = context(root, HashMap::new(), config);
        let cfg = settings(&[("apiKey", "k"), ("baseURL", "https://x/v1")]);
        let mut out = Vec::new();
        let code = doctor_with(&cfg, &ctx, &mut out, ok_fetch);
        assert_eq!(code, 1);
        assert!(String::from_utf8(out).unwrap().contains("gone"));
    }
}
