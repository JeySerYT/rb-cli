//! Маскирование секретов в журналах, отчётах и ссылках на Issue.
//!
//! Порт `rb_tui/debug.py::_redact` и `rb_tui/crash.py::sanitize`. Один набор
//! правил на оба модуля: иначе отчёт о падении и `errors.jsonl` скрывали бы
//! разные вещи.

use std::sync::OnceLock;

use regex::Regex;

use crate::paths;

fn ansi() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\x1b\[[0-9;?]*[A-Za-z]").expect("ANSI-шаблон"))
}

struct Rule {
    pattern: Regex,
    replacement: &'static str,
}

fn rules() -> &'static [Rule] {
    static RULES: OnceLock<Vec<Rule>> = OnceLock::new();
    RULES.get_or_init(|| {
        vec![
            Rule {
                pattern: Regex::new(r#"(?i)(api[_-]?key"?\s*[:=]\s*"?)([^\s"',}]+)"#)
                    .expect("шаблон api key"),
                replacement: "${1}<скрыто>",
            },
            Rule {
                pattern: Regex::new(r"(?i)(bearer\s+)([A-Za-z0-9._\-]{8,})")
                    .expect("шаблон bearer"),
                replacement: "${1}<скрыто>",
            },
            Rule {
                pattern: Regex::new(r"\bsk-[A-Za-z0-9_\-]{8,}").expect("шаблон sk"),
                replacement: "sk-<скрыто>",
            },
            Rule {
                pattern: Regex::new(
                    r#"(?i)https?://[^\s"'<>]*(?:token|secret|webhook|hooks\.slack\.com|api\.telegram\.org/bot)[^\s"'<>]*"#,
                )
                .expect("шаблон ссылки с секретом"),
                replacement: "<ссылка с секретом скрыта>",
            },
            Rule {
                pattern: Regex::new(r#"(?i)(https?://)[^\s/@\"'<>]+:[^\s/@\"'<>]+@"#)
                    .expect("шаблон логина в URL"),
                replacement: "${1}***:***@",
            },
        ]
    })
}

fn home() -> String {
    let env = paths::env_map();
    paths::home_dir(&env).display().to_string()
}

/// Убрать ANSI-цвета, секреты и домашний каталог.
pub fn sanitize(value: &str) -> String {
    let mut text = ansi().replace_all(value, "").into_owned();
    for rule in rules() {
        text = rule
            .pattern
            .replace_all(&text, rule.replacement)
            .into_owned();
    }
    let home = home();
    if !home.is_empty() && home != "/" && home != "\\" {
        text = text.replace(&home, "~");
    }
    text
}

/// Санитайз + обрезка: журналы не должны расти из-за одного поля.
pub fn short(value: &str, limit: usize) -> String {
    let text = sanitize(value);
    if text.chars().count() <= limit {
        text
    } else {
        text.chars().take(limit).collect::<String>() + "…"
    }
}

const SENSITIVE_FLAGS: [&str; 5] = [
    "--webhook",
    "--key",
    "--api-key",
    "--token",
    "--telemetry-url",
];
const URL_FLAGS: [&str; 1] = ["--base-url"];

/// Схема + хост + путь, без логина, пароля и query.
pub fn safe_url(raw: &str) -> String {
    let text = raw.trim();
    let (scheme, rest) = match text.split_once("://") {
        Some((scheme, rest)) => (scheme, rest),
        None => ("https", text),
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let tail = &rest[authority_end..];
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    if host_port.is_empty() || host_port.contains(char::is_whitespace) {
        return "<адрес не разобран>".to_string();
    }
    let path = tail
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim_end_matches('/');
    format!("{scheme}://{host_port}{path}")
}

/// Не сохранять в отчёте значения флагов, где может быть секрет.
pub fn masked_argv(argv: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut index = 0;
    while index < argv.len() {
        let arg = &argv[index];
        let (name, sep, value) = match arg.split_once('=') {
            Some((name, value)) => (name, true, value),
            None => (arg.as_str(), false, ""),
        };
        let sensitive = SENSITIVE_FLAGS.contains(&name);
        let url_flag = URL_FLAGS.contains(&name);
        if !sensitive && !url_flag {
            out.push(arg.clone());
            index += 1;
            continue;
        }
        let render = |raw: &str| {
            if sensitive {
                "<скрыто>".to_string()
            } else {
                safe_url(raw)
            }
        };
        if sep {
            out.push(format!("{name}={}", render(value)));
        } else {
            out.push(name.to_string());
            if index + 1 < argv.len() {
                index += 1;
                out.push(render(&argv[index]));
            }
        }
        index += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_replaced() {
        let text = "apiKey: sk-abcdefgh12345678\nAuthorization: Bearer abcdefgh123\n\
                    https://hooks.slack.com/services/T000/B000/secret";
        let clean = sanitize(text);
        assert!(!clean.contains("sk-abcdefgh12345678"));
        assert!(!clean.contains("abcdefgh123"));
        assert!(!clean.contains("hooks.slack.com"));
        assert!(clean.contains("<скрыто>"));
    }

    #[test]
    fn url_credentials_are_masked() {
        let clean = sanitize("GET https://user:pass@gw.example/v1 failed");
        assert!(clean.contains("https://***:***@gw.example/v1"));
        assert!(!clean.contains("user:pass"));
    }

    #[test]
    fn ansi_is_stripped() {
        assert_eq!(sanitize("\x1b[31mкрасный\x1b[0m"), "красный");
    }

    #[test]
    fn safe_url_drops_query_and_credentials() {
        assert_eq!(
            safe_url("https://user:pass@gw.example/v1/?token=abcd"),
            "https://gw.example/v1"
        );
        assert_eq!(safe_url("gw.example/v1/"), "https://gw.example/v1");
    }

    #[test]
    fn masked_argv_hides_values() {
        let argv: Vec<String> = [
            "rb-tui",
            "sync",
            "--key",
            "secret-value",
            "--webhook=https://hooks.example/x",
            "--base-url",
            "https://u:p@gw.example/v1?token=x",
            "--json",
        ]
        .iter()
        .map(|item| item.to_string())
        .collect();
        let masked = masked_argv(&argv);
        assert_eq!(masked[2], "--key");
        assert_eq!(masked[3], "<скрыто>");
        assert_eq!(masked[4], "--webhook=<скрыто>");
        assert_eq!(masked[6], "https://gw.example/v1");
        assert_eq!(masked[7], "--json");
    }
}
