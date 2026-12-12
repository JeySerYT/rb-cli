//! Выбор основной модели и починка ссылок `model` / `small_model`.
//!
//! Порт `rb_tui/setup.py::primary_model` и `::_fix_model_refs`. Логика живёт
//! отдельно от установки конфигов: её использует и `sync`, и `setup`, и
//! интерактивное меню.

use std::collections::HashSet;

use serde_json::Value;

pub const PRIMARY_PREFS: [&str; 3] = ["deepseek-v4-1-flash", "deepseek-v4-flash", "deepseek-v4-pro"];

/// Идентификатор основной модели: сначала разумные дефолты шлюза.
pub fn primary_model<I, S>(models: I) -> Option<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let ids: Vec<String> = models
        .into_iter()
        .map(|model| model.as_ref().to_string())
        .filter(|model| !model.is_empty())
        .collect();
    if ids.is_empty() {
        return None;
    }
    for wanted in PRIMARY_PREFS {
        if ids.iter().any(|model| model == wanted) {
            return Some(wanted.to_string());
        }
    }
    for needle in ["pro", "flash"] {
        if let Some(found) = ids
            .iter()
            .find(|model| model.to_lowercase().contains(needle))
        {
            return Some(found.clone());
        }
    }
    ids.first().cloned()
}

fn skip_noise(raw: &[u8], mut i: usize) -> usize {
    let n = raw.len();
    loop {
        while i < n && (raw[i] as char).is_ascii_whitespace() {
            i += 1;
        }
        if i + 1 < n && raw[i] == b'/' && raw[i + 1] == b'/' {
            i += 2;
            while i < n && raw[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < n && raw[i] == b'/' && raw[i + 1] == b'*' {
            i += 2;
            while i + 1 < n && !(raw[i] == b'*' && raw[i + 1] == b'/') {
                i += 1;
            }
            i = if i + 1 < n { i + 2 } else { n };
            continue;
        }
        return i;
    }
}

/// Строковый литерал: `(сырое содержимое, индекс после закрывающей кавычки)`.
fn parse_string(raw: &[u8], start: usize) -> Option<(String, usize)> {
    if raw.get(start) != Some(&b'"') {
        return None;
    }
    let mut i = start + 1;
    let mut content = Vec::new();
    while i < raw.len() {
        match raw[i] {
            b'\\' => {
                content.push(raw[i]);
                if i + 1 < raw.len() {
                    content.push(raw[i + 1]);
                    i += 2;
                } else {
                    return None;
                }
            }
            b'"' => {
                return Some((String::from_utf8_lossy(&content).to_string(), i + 1));
            }
            byte => {
                content.push(byte);
                i += 1;
            }
        }
    }
    None
}

/// Границы строкового значения ключа верхнего уровня.
pub fn member_value_span(raw: &str, key: &str) -> Option<(usize, usize)> {
    let bytes = raw.as_bytes();
    let open = bytes.iter().position(|&byte| byte == b'{')?;
    let mut i = open + 1;
    let mut depth = 0usize;
    while i < bytes.len() {
        i = skip_noise(bytes, i);
        if i >= bytes.len() {
            break;
        }
        match bytes[i] {
            b'"' => {
                let (name, after) = parse_string(bytes, i)?;
                if depth == 0 {
                    let colon = skip_noise(bytes, after);
                    if bytes.get(colon) == Some(&b':') {
                        let value_start = skip_noise(bytes, colon + 1);
                        if bytes.get(value_start) == Some(&b'"') {
                            let (_, value_end) = parse_string(bytes, value_start)?;
                            if name == key {
                                return Some((value_start, value_end));
                            }
                        }
                    }
                }
                i = after;
            }
            b'{' | b'[' => {
                depth += 1;
                i += 1;
            }
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

/// Переписать `model`/`small_model`, если они указывают на пропавшую модель.
///
/// Ссылки других провайдеров не трогаем: их моделей нет в нашем каталоге.
pub fn fix_model_refs(text: &str, live: &HashSet<String>, primary: Option<&str>) -> String {
    let Some(primary) = primary.filter(|value| !value.is_empty()) else {
        return text.to_string();
    };
    let mut current = text.to_string();
    for key in ["model", "small_model"] {
        let Some((start, end)) = member_value_span(&current, key) else {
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
        if live.contains(model_id) {
            continue;
        }
        let fixed = if had_provider {
            format!("reformboss/{primary}")
        } else {
            primary.to_string()
        };
        let replacement = serde_json::to_string(&fixed).unwrap_or_else(|_| format!("\"{fixed}\""));
        current.replace_range(start..end, &replacement);
    }
    current
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live(items: &[&str]) -> HashSet<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    #[test]
    fn primary_prefers_known_flash_models() {
        assert_eq!(
            primary_model(["qwen-max", "deepseek-v4-1-flash", "deepseek-v4-flash"]),
            Some("deepseek-v4-1-flash".to_string())
        );
        assert_eq!(
            primary_model(["qwen-max", "deepseek-v4-flash"]),
            Some("deepseek-v4-flash".to_string())
        );
        assert_eq!(
            primary_model(["qwen-max", "custom-pro"]),
            Some("custom-pro".to_string())
        );
        assert_eq!(primary_model(["qwen-max"]), Some("qwen-max".to_string()));
        assert_eq!(primary_model(Vec::<String>::new()), None);
    }

    #[test]
    fn refs_to_missing_reformboss_models_are_replaced() {
        let text = r#"{
            // model: "старый" в комментарии не трогаем
            "model": "reformboss/deepseek-v4-pro",
            "small_model": "minimax-m3",
            "providers": {
                "reformboss": {"models": {"deepseek-v4-flash": {}}},
                "other": {"model": "reformboss/gone"}
            }
        }"#;
        let fixed = fix_model_refs(text, &live(&["deepseek-v4-flash"]), Some("deepseek-v4-flash"));
        assert!(fixed.contains(r#""model": "reformboss/deepseek-v4-flash""#));
        assert!(fixed.contains(r#""small_model": "deepseek-v4-flash""#));
        assert!(fixed.contains("// model: \"старый\""));
        assert!(fixed.contains(r#""other": {"model": "reformboss/gone"}"#));
    }

    #[test]
    fn foreign_provider_refs_are_left_alone() {
        let text = r#"{"model": "openai/gpt-5"}"#;
        let fixed = fix_model_refs(text, &live(&["deepseek-v4-flash"]), Some("deepseek-v4-flash"));
        assert_eq!(fixed, text);
    }

    #[test]
    fn live_refs_and_missing_primary_do_not_change_text() {
        let text = r#"{"model": "reformboss/deepseek-v4-flash"}"#;
        assert_eq!(
            fix_model_refs(text, &live(&["deepseek-v4-flash"]), Some("deepseek-v4-flash")),
            text
        );
        assert_eq!(
            fix_model_refs(text, &live(&["deepseek-v4-flash"]), None),
            text
        );
    }
}
