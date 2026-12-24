//! Конфиг OpenCode: разбор JSONC, границы блока models, правки и проверки.
//!
//! Порт `rb_tui/config.py`. Все правки построчные, комментарии и порядок
//! моделей сохраняются, а сломанный JSON никогда не записывается на диск.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use regex::Regex;
use serde_json::{Map, Value};

use crate::app::AppPaths;
use crate::settings::Settings;
use crate::utils::{atomic_write, backup_config, pretty_name, prune_backups, strip_jsonc};

#[derive(Debug)]
pub enum ConfigError {
    Io(io::Error),
    Json(String),
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConfigError::Io(error) => write!(f, "{error}"),
            ConfigError::Json(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for ConfigError {}

impl From<io::Error> for ConfigError {
    fn from(error: io::Error) -> Self {
        ConfigError::Io(error)
    }
}

#[derive(Debug, Clone)]
pub struct ConfigData {
    pub raw: String,
    pub settings: Map<String, Value>,
    pub models: Vec<String>,
}

pub fn read_raw(path: &Path) -> io::Result<String> {
    let text = fs::read_to_string(path)?;
    Ok(text.trim_start_matches('\u{feff}').to_string())
}

pub fn load_config(path: &Path) -> Result<ConfigData, ConfigError> {
    let raw = read_raw(path)?;
    let value: Value = serde_json::from_str(&strip_jsonc(&raw))
        .map_err(|error| ConfigError::Json(error.to_string()))?;
    let container = value
        .get("providers")
        .filter(|candidate| truthy(candidate))
        .or_else(|| value.get("provider").filter(|candidate| truthy(candidate)));
    let provider = container.and_then(|container| container.get("reformboss"));
    let settings = provider
        .and_then(|provider| provider.get("settings"))
        .and_then(|settings| settings.as_object())
        .cloned()
        .unwrap_or_default();
    let models = provider
        .and_then(|provider| provider.get("models"))
        .and_then(|models| models.as_object())
        .map(|models| models.keys().cloned().collect())
        .unwrap_or_default();
    Ok(ConfigData {
        raw,
        settings,
        models,
    })
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().map(|value| value != 0.0).unwrap_or(true),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(items) => !items.is_empty(),
    }
}

fn skip_noise(raw: &[u8], i: usize) -> Option<usize> {
    let n = raw.len();
    if i + 1 < n && raw[i] == b'/' && raw[i + 1] == b'/' {
        return Some(match raw[i..].iter().position(|&byte| byte == b'\n') {
            Some(offset) => i + offset,
            None => n,
        });
    }
    if i + 1 < n && raw[i] == b'/' && raw[i + 1] == b'*' {
        let mut j = i + 2;
        while j + 1 < n {
            if raw[j] == b'*' && raw[j + 1] == b'/' {
                return Some(j + 2);
            }
            j += 1;
        }
        return Some(n);
    }
    None
}

/// Индекс закрывающей скобки для `{` или `[` с учётом строк и комментариев.
pub fn scan_balanced(raw: &[u8], open: usize) -> Option<usize> {
    match raw.get(open).copied() {
        Some(b'{') | Some(b'[') => {}
        _ => return None,
    }
    let mut stack: Vec<u8> = Vec::new();
    let mut i = open;
    let mut in_string = false;
    let n = raw.len();
    while i < n {
        let ch = raw[i];
        if in_string {
            if ch == b'\\' && i + 1 < n {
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
        if let Some(skipped) = skip_noise(raw, i) {
            i = skipped;
            continue;
        }
        if ch == b'{' {
            stack.push(b'}');
        } else if ch == b'[' {
            stack.push(b']');
        } else if ch == b'}' || ch == b']' {
            stack.pop()?;
            if stack.is_empty() {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

/// Позиция `{` после ключа, игнорируя строки и комментарии.
pub fn find_key_open(raw: &[u8], key: &str) -> Option<usize> {
    let needle = format!("\"{key}\"").into_bytes();
    let n = raw.len();
    let mut i = 0;
    while i < n {
        if let Some(skipped) = skip_noise(raw, i) {
            i = skipped;
            continue;
        }
        if raw[i] != b'"' {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        while j < n {
            if raw[j] == b'\\' {
                j += 2;
                continue;
            }
            if raw[j] == b'"' {
                break;
            }
            j += 1;
        }
        if j < n && raw[i..=j] == needle[..] {
            let mut k = j + 1;
            while k < n && matches!(raw[k], b' ' | b'\t' | b'\r' | b'\n') {
                k += 1;
            }
            if k < n && raw[k] == b':' {
                k += 1;
                while k < n && matches!(raw[k], b' ' | b'\t' | b'\r' | b'\n') {
                    k += 1;
                }
                if k < n && raw[k] == b'{' {
                    return Some(k);
                }
            }
        }
        i = j + 1;
    }
    None
}

/// Границы блока `providers.reformboss.models` в JSONC.
pub fn find_models_span(raw: &str) -> Option<(usize, usize)> {
    let bytes = raw.as_bytes();
    for container in ["providers", "provider"] {
        let Some(top_open) = find_key_open(bytes, container) else {
            continue;
        };
        let Some(top_end) = scan_balanced(bytes, top_open) else {
            continue;
        };
        let section = &bytes[top_open..=top_end];
        let Some(provider_rel) = find_key_open(section, "reformboss") else {
            continue;
        };
        let provider_open = top_open + provider_rel;
        let Some(provider_end) = scan_balanced(bytes, provider_open) else {
            continue;
        };
        let Some(models_rel) = find_key_open(&bytes[provider_open..=provider_end], "models") else {
            continue;
        };
        let models_open = provider_open + models_rel;
        if let Some(models_end) = scan_balanced(bytes, models_open) {
            return Some((models_open, models_end));
        }
    }
    let open = find_key_open(bytes, "models")?;
    scan_balanced(bytes, open).map(|end| (open, end))
}

/// Позиция `{` или `[` после ключа модели в блоке models.
fn entry_span(block: &str, mid: &str) -> Option<(usize, usize)> {
    let bytes = block.as_bytes();
    let mut line_start = 0;
    while line_start <= bytes.len() {
        let line_end = bytes[line_start..]
            .iter()
            .position(|&byte| byte == b'\n')
            .map(|offset| line_start + offset)
            .unwrap_or(bytes.len());
        let line = &block[line_start..line_end];
        if let Some(after_colon) = match_entry_line(line, line_start, mid) {
            let mut i = after_colon;
            while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'{' || bytes[i] == b'[') {
                let end = scan_balanced(bytes, i)?;
                return Some((line_start, end + 1));
            }
            let mut in_string = false;
            while i < bytes.len() {
                let ch = bytes[i];
                if ch == b'\\' && in_string {
                    i += 2;
                    continue;
                }
                if ch == b'"' {
                    in_string = !in_string;
                }
                if !in_string && (ch == b',' || ch == b'\n') {
                    break;
                }
                i += 1;
            }
            return Some((line_start, i));
        }
        if line_end == bytes.len() {
            break;
        }
        line_start = line_end + 1;
    }
    None
}

fn match_entry_line(line: &str, base: usize, mid: &str) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    if i >= bytes.len() || bytes[i] != b'"' {
        return None;
    }
    i += 1;
    if !bytes[i..].starts_with(mid.as_bytes()) {
        return None;
    }
    i += mid.len();
    if i >= bytes.len() || bytes[i] != b'"' {
        return None;
    }
    i += 1;
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    if i >= bytes.len() || bytes[i] != b':' {
        return None;
    }
    Some(base + i + 1)
}

pub fn indent_of_entry(raw: &str, open: usize) -> String {
    let bytes = raw.as_bytes();
    let mut i = open + 1;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            let mut j = i + 1;
            while j < bytes.len() && (bytes[j] as char).is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'"' {
                return raw[i + 1..j].to_string();
            }
        }
        i += 1;
    }
    " ".repeat(8)
}

fn json_string(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_else(|_| format!("\"{text}\""))
}

/// Переписать имена моделей reformboss на человеческие.
pub fn normalize_names(config: &Path, settings: &Settings) -> Result<(bool, String), String> {
    let raw = read_raw(config).map_err(|error| error.to_string())?;
    let Some((open, close)) = find_models_span(&raw) else {
        return Ok((false, "не нашёл блок models в конфиге".to_string()));
    };
    let before = &raw[..=open];
    let mut block = raw[open + 1..close].to_string();
    let after = &raw[close..];

    let data = load_config(config).map_err(|error| error.to_string())?;
    let name_re = Regex::new(r#""name"\s*:\s*"[^"]*""#).expect("шаблон name");
    let mut changed = 0;
    for mid in &data.models {
        let pretty = pretty_name(mid);
        let Some((start, end)) = entry_span(&block, mid) else {
            continue;
        };
        let entry = &block[start..end];
        let Some(found) = name_re.find(entry) else {
            continue;
        };
        let replacement = format!("\"name\": {}", json_string(&pretty));
        let new_entry = format!(
            "{}{}{}",
            &entry[..found.start()],
            replacement,
            &entry[found.end()..]
        );
        if new_entry != entry {
            block.replace_range(start..end, &new_entry);
            changed += 1;
        }
    }

    if changed == 0 {
        return Ok((true, "имена уже в порядке".to_string()));
    }
    let new_raw = format!("{before}{block}{after}");
    if !crate::utils::parse_ok(&new_raw) {
        return Ok((
            false,
            "правка сломала JSON, откат (файл не тронут)".to_string(),
        ));
    }
    let backup =
        backup_config(config, settings.backups_enabled).map_err(|error| error.to_string())?;
    if backup.is_some() {
        let _ = prune_backups(config, settings.backups_days, settings.backups_keep);
    }
    atomic_write(config, &new_raw).map_err(|error| error.to_string())?;
    let name = backup
        .as_ref()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "выключены".to_string());
    Ok((true, format!("обновлено имён: {changed}, бэкап: {name}")))
}

fn expand_home(text: &str) -> PathBuf {
    let env = crate::paths::env_map();
    let home = crate::paths::home_dir(&env);
    crate::paths::expand_path(text, &home, &env)
}

/// Проверить конфиг на проблемы: структуру, ключ, права, битые модели.
pub fn config_check(config: &Path, state_path: &Path) -> Vec<String> {
    let mut issues = Vec::new();
    let raw = match read_raw(config) {
        Ok(raw) => raw,
        Err(error) => return vec![format!("❌ Не читается конфиг: {error}")],
    };
    let value: Value = match serde_json::from_str(&strip_jsonc(&raw)) {
        Ok(value) => value,
        Err(error) => return vec![format!("❌ JSON сломан: {error}")],
    };

    if find_models_span(&raw).is_none() {
        issues.push("❌ Не найден блок providers.reformboss.models".to_string());
    }

    let container = value
        .get("providers")
        .filter(|candidate| truthy(candidate))
        .or_else(|| value.get("provider").filter(|candidate| truthy(candidate)));
    let provider = container
        .and_then(|container| container.get("reformboss"))
        .filter(|candidate| truthy(candidate));
    if provider.is_none() {
        issues.push("❌ Нет провайдера reformboss".to_string());
    }

    let empty_models = Map::new();
    let models = match provider.and_then(|provider| provider.get("models")) {
        Some(Value::Object(models)) => models,
        Some(_) => {
            issues.push("❌ reformboss.models должен быть объектом".to_string());
            &empty_models
        }
        None => &empty_models,
    };

    let mut seen: HashMap<String, String> = HashMap::new();
    for mid in models.keys() {
        let normal = mid.to_lowercase().trim().to_string();
        if let Some(previous) = seen.get(&normal) {
            issues.push(format!("⚠ Дубликат: '{mid}' – уже есть как '{previous}'"));
        }
        seen.insert(normal, mid.clone());
        if mid.trim().is_empty() {
            issues.push("⚠ Пустой идентификатор модели".to_string());
        } else if mid != mid.trim() {
            issues.push(format!("⚠ Пробелы по краям в имени модели: '{mid}'"));
        }
    }

    let empty_settings = Map::new();
    let settings = match provider.and_then(|provider| provider.get("settings")) {
        Some(Value::Object(settings)) => settings,
        Some(_) => {
            issues.push("❌ reformboss.settings должен быть объектом".to_string());
            &empty_settings
        }
        None => &empty_settings,
    };

    let api_key = settings.get("apiKey").filter(|value| truthy(value));
    if api_key.is_none() {
        issues.push("❌ Нет apiKey в настройках reformboss".to_string());
    } else if let Some(Value::String(key)) = api_key {
        if let Some(rest) = key.strip_prefix("{file:") {
            if let Some(end) = rest.find('}') {
                let key_path = expand_home(&rest[..end]);
                if !key_path.is_file() {
                    issues.push(format!(
                        "❌ Файл с ключом не найден: {}",
                        key_path.display()
                    ));
                } else {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        if let Ok(meta) = fs::metadata(&key_path) {
                            let mode = meta.permissions().mode();
                            if mode & 0o077 != 0 {
                                issues.push(format!(
                                    "⚠ Файл с ключом доступен группе/остальным \
                                     (0o{:o}): chmod 600 {}",
                                    mode & 0o777,
                                    key_path.display()
                                ));
                            }
                        }
                    }
                }
            }
        } else {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Ok(meta) = fs::metadata(config) {
                    let mode = meta.permissions().mode();
                    if mode & 0o004 != 0 {
                        issues.push(format!(
                            "⚠ apiKey лежит прямо в конфиге, а файл читают все \
                             (0o{:o}): chmod 600 {}",
                            mode & 0o777,
                            config.display()
                        ));
                    }
                }
            }
        }
    }

    match settings.get("baseURL") {
        None => issues.push("❌ Нет baseURL в настройках reformboss".to_string()),
        Some(value) => {
            let base = match value {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            if !(base.starts_with("http://") || base.starts_with("https://")) {
                issues.push(format!("⚠ baseURL не похож на URL: {base}"));
            }
        }
    }

    for (mid, model) in models {
        let Value::Object(model) = model else {
            issues.push(format!("⚠ Модель '{mid}' должна быть объектом"));
            continue;
        };
        match model.get("name") {
            None => issues.push(format!("⚠ Модель '{mid}' без поля name")),
            Some(Value::String(name)) if name.trim().is_empty() => {
                issues.push(format!("⚠ Модель '{mid}' с пустым name"));
            }
            Some(_) => {}
        }
    }

    if let Ok(text) = fs::read_to_string(state_path) {
        if let Ok(state) = serde_json::from_str::<Value>(&text) {
            let catalog: Vec<String> = state
                .get("models")
                .and_then(|models| models.as_array())
                .map(|models| {
                    models
                        .iter()
                        .filter_map(|model| model.as_str().map(|name| name.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            if !catalog.is_empty() {
                let absent: Vec<&String> =
                    models.keys().filter(|mid| !catalog.contains(mid)).collect();
                if !absent.is_empty() {
                    let preview: Vec<String> = absent
                        .iter()
                        .take(5)
                        .map(|mid| (*mid).to_string())
                        .collect();
                    issues.push(format!(
                        "⚠ {} моделей из конфига нет в последнем каталоге \
                         (мог устареть): {}{}",
                        absent.len(),
                        preview.join(", "),
                        if absent.len() > 5 { " …" } else { "" }
                    ));
                }
            }
        }
    }

    if issues.is_empty() {
        issues.push("✅ Конфиг в порядке".to_string());
    }
    issues
}

/// Записать строки в лог комментариями в конец блока models.
///
/// Бэкап делается до записи и откатывается, если JSON перестал разбираться.
pub fn append_log(paths: &AppPaths, lines: &[String]) -> (bool, String) {
    let settings = Settings::load(&paths.settings());
    let raw = match read_raw(&paths.config) {
        Ok(raw) => raw,
        Err(error) => return (false, error.to_string()),
    };
    let Some((open, close)) = find_models_span(&raw) else {
        return (false, "не нашёл блок models".to_string());
    };
    let indent = indent_of_entry(&raw, open);
    let tail = match raw[..close].rfind('\n') {
        Some(index) => &raw[index + 1..close],
        None => &raw[..close],
    };
    let mut insert = String::new();
    for line in lines {
        insert.push_str(&format!("\n{indent}// {line}"));
    }
    insert.push('\n');
    insert.push_str(tail);
    let new_raw = format!("{}{}{}", &raw[..close], insert, &raw[close..]);
    if !crate::utils::parse_ok(&new_raw) {
        return (false, "лог ломает JSON, откат".to_string());
    }
    let backup = match backup_config(&paths.config, settings.backups_enabled) {
        Ok(backup) => backup,
        Err(error) => return (false, error.to_string()),
    };
    if backup.is_some() {
        let _ = prune_backups(&paths.config, settings.backups_days, settings.backups_keep);
    }
    if let Err(error) = atomic_write(&paths.config, &new_raw) {
        return (false, error.to_string());
    }
    let name = backup
        .as_ref()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "бэкапы выключены".to_string());
    (true, name)
}

/// Диапазон в формате унифицированного diff, как `difflib._format_range_unified`.
fn format_range(start: usize, stop: usize) -> String {
    let mut beginning = start + 1;
    let length = stop - start;
    if length == 1 {
        return beginning.to_string();
    }
    if length == 0 {
        beginning -= 1;
    }
    format!("{beginning},{length}")
}

/// Унифицированный diff двух списков строк с контекстом в три строки.
///
/// Аналог `difflib.unified_diff` без внешних зависимостей: LCS по строкам,
/// затем группировка изменений с контекстом. Пустой результат означает, что
/// файлы совпадают.
fn unified_diff(old: &[&str], new: &[&str], fromfile: &str, tofile: &str) -> String {
    let n = old.len();
    let m = new.len();
    let mut lcs = vec![vec![0usize; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i][j] = if old[i] == new[j] {
                lcs[i + 1][j + 1] + 1
            } else {
                lcs[i + 1][j].max(lcs[i][j + 1])
            };
        }
    }
    let mut ops: Vec<(char, &str)> = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if old[i] == new[j] {
            ops.push((' ', old[i]));
            i += 1;
            j += 1;
        } else if lcs[i + 1][j] >= lcs[i][j + 1] {
            ops.push(('-', old[i]));
            i += 1;
        } else {
            ops.push(('+', new[j]));
            j += 1;
        }
    }
    while i < n {
        ops.push(('-', old[i]));
        i += 1;
    }
    while j < m {
        ops.push(('+', new[j]));
        j += 1;
    }

    let changes: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter(|(_, (kind, _))| *kind != ' ')
        .map(|(index, _)| index)
        .collect();
    if changes.is_empty() {
        return String::new();
    }
    let context = 3usize;
    let mut groups: Vec<(usize, usize)> = Vec::new();
    let mut first = changes[0];
    let mut last = changes[0];
    for &index in &changes[1..] {
        if index - last <= context * 2 {
            last = index;
        } else {
            groups.push((first, last));
            first = index;
            last = index;
        }
    }
    groups.push((first, last));

    let mut out = vec![format!("--- {fromfile}"), format!("+++ {tofile}")];
    for (start_change, end_change) in groups {
        let start = start_change.saturating_sub(context);
        let end = (end_change + context + 1).min(ops.len());
        let old_before = ops[..start]
            .iter()
            .filter(|(kind, _)| *kind != '+')
            .count();
        let new_before = ops[..start]
            .iter()
            .filter(|(kind, _)| *kind != '-')
            .count();
        let old_len = ops[start..end]
            .iter()
            .filter(|(kind, _)| *kind != '+')
            .count();
        let new_len = ops[start..end]
            .iter()
            .filter(|(kind, _)| *kind != '-')
            .count();
        out.push(format!(
            "@@ -{} +{} @@",
            format_range(old_before, old_before + old_len),
            format_range(new_before, new_before + new_len)
        ));
        for (kind, line) in &ops[start..end] {
            out.push(format!("{kind}{line}"));
        }
    }
    out.join("\n")
}

/// Показать diff между последним бэкапом и текущим конфигом.
pub fn diff_with_last_backup(paths: &AppPaths) -> String {
    let directory = match paths.config.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let prefix = crate::utils::backup_prefix(&paths.config);
    let mut backups: Vec<String> = match fs::read_dir(directory) {
        Ok(entries) => entries
            .filter_map(|entry| entry.ok())
            .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
            .filter(|name| name.starts_with(&prefix))
            .collect(),
        Err(_) => Vec::new(),
    };
    backups.sort();
    let Some(last_name) = backups.last() else {
        return "нет бэкапов для сравнения".to_string();
    };
    let old_raw = match fs::read_to_string(directory.join(last_name)) {
        Ok(text) => text.trim_start_matches('\u{feff}').to_string(),
        Err(error) => return error.to_string(),
    };
    let new_raw = match read_raw(&paths.config) {
        Ok(raw) => raw,
        Err(error) => return error.to_string(),
    };
    let old_clean = strip_jsonc(&old_raw);
    let new_clean = strip_jsonc(&new_raw);
    let old_lines: Vec<&str> = old_clean.lines().collect();
    let new_lines: Vec<&str> = new_clean.lines().collect();
    let config_name = paths
        .config
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "opencode.json".to_string());
    unified_diff(
        &old_lines,
        &new_lines,
        &format!("backup/{last_name}"),
        &format!("current/{config_name}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> String {
        r#"{
  // чужой провайдер идёт первым: правки не должны уйти в него
  "providers": {
    "other": {
      "models": {
        "wrong-model": { "name": "Wrong" }
      }
    },
    "reformboss": {
      "settings": {
        "apiKey": "{file:~/.config/opencode/key.txt}",
        "baseURL": "https://api.reformboss.com/v1"
      },
      "models": {
        "atr-glm5.3": { "name": "Atr Glm 5 3" },
        "atr-kimi-k3": {
          "name": "Atr Kimi K3",
          "limit": { "context": 200000 }
        }
      }
    }
  }
}"#
        .to_string()
    }

    fn write_sample() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("opencode.json");
        fs::write(&path, sample()).unwrap();
        (tmp, path)
    }

    fn parse(path: &Path) -> Value {
        let raw = read_raw(path).unwrap();
        serde_json::from_str(&strip_jsonc(&raw)).unwrap()
    }

    #[test]
    fn models_span_points_at_reformboss_not_first_models() {
        let raw = sample();
        let (open, close) = find_models_span(&raw).unwrap();
        let block = &raw[open + 1..close];
        assert!(block.contains("atr-glm5.3"));
        assert!(!block.contains("wrong-model"));
    }

    #[test]
    fn entry_span_handles_multiline_values() {
        let raw = sample();
        let (open, close) = find_models_span(&raw).unwrap();
        let block = &raw[open + 1..close];
        let (start, end) = entry_span(block, "atr-kimi-k3").unwrap();
        let entry = &block[start..end];
        assert!(entry.contains("\"limit\""));
        assert!(!entry.contains("atr-glm5.3"));
    }

    #[test]
    fn normalize_rewrites_only_reformboss_names() {
        let settings = Settings::default();
        let (_tmp, path) = write_sample();
        let (ok, message) = normalize_names(&path, &settings).unwrap();
        assert!(ok, "{message}");
        assert!(message.contains("обновлено имён: 2"), "{message}");
        let data = parse(&path);
        assert_eq!(
            data["providers"]["reformboss"]["models"]["atr-glm5.3"]["name"],
            "GLM 5.3"
        );
        assert_eq!(
            data["providers"]["reformboss"]["models"]["atr-kimi-k3"]["name"],
            "Kimi K3"
        );
        assert_eq!(
            data["providers"]["other"]["models"]["wrong-model"]["name"],
            "Wrong"
        );
        // комментарий и структура на месте
        assert!(read_raw(&path).unwrap().contains("// чужой провайдер"));
    }

    #[test]
    fn normalize_is_noop_when_names_are_pretty() {
        let settings = Settings::default();
        let (_tmp, path) = write_sample();
        normalize_names(&path, &settings).unwrap();
        let (ok, message) = normalize_names(&path, &settings).unwrap();
        assert!(ok);
        assert_eq!(message, "имена уже в порядке");
    }

    #[test]
    fn check_reports_missing_key_and_stale_models() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("opencode.json");
        fs::write(
            &path,
            r#"{"providers": {"reformboss": {"settings": {},
                "models": {"gpt-5": {"name": ""}}}}}"#,
        )
        .unwrap();
        let state = tmp.path().join("catalog-state.json");
        fs::write(&state, r#"{"models": ["other"]}"#).unwrap();
        let issues = config_check(&path, &state);
        assert!(issues.iter().any(|line| line.contains("Нет apiKey")));
        assert!(issues.iter().any(|line| line.contains("Нет baseURL")));
        assert!(issues.iter().any(|line| line.contains("пустым name")));
        assert!(issues
            .iter()
            .any(|line| line.contains("нет в последнем каталоге")));
    }

    #[test]
    fn check_accepts_healthy_config() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("opencode.json");
        fs::write(
            &path,
            r#"{"providers": {"reformboss": {
                "settings": {"apiKey": "test-key", "baseURL": "https://x"},
                "models": {"gpt-5": {"name": "GPT 5"}}}}}"#,
        )
        .unwrap();
        // На posix права конфига проверяются: без 600 появится предупреждение.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        let issues = config_check(&path, &tmp.path().join("none.json"));
        assert_eq!(issues, vec!["✅ Конфиг в порядке"]);
    }
}
