//! Отчёты о падениях и диагностика для Issue на GitHub.
//!
//! Порт `rb_tui/crash.py`. Секреты, ANSI-коды и домашний каталог вычищает
//! общий [`crate::redact`], чтобы отчёт о падении и журналы скрывали одно и то
//! же. Пути к конфигу и кешу передаются через [`AppPaths`].

use std::env;
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Once;

use chrono::Local;

use crate::app::AppPaths;
use crate::debug;
use crate::redact;
use crate::telemetry;
use crate::update;

pub const TEMPLATE: &str = "bug_report.md";
pub const KEEP_REPORTS: usize = 3;
pub const MAX_URL: usize = 7000;
pub const REPORT_PREFIX: &str = "crash-";

static INSTALLED: Once = Once::new();

fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Репозиторий для ссылки на Issue: тот же, что у обновлений.
pub fn repo() -> String {
    update::repo()
}

/// Убрать ANSI-коды, ключи, токены и домашний путь из отчёта.
pub fn sanitize(text: &str) -> String {
    redact::sanitize(text)
}

/// Санитайз и жёсткая обрезка по символам, без многоточия (`_short`).
pub fn short(value: &str, limit: usize) -> String {
    let text = sanitize(value);
    text.chars().take(limit).collect()
}

/// Схема + хост + путь, без логина, пароля и query.
pub fn safe_url(raw: &str) -> String {
    redact::safe_url(raw)
}

/// Не сохранять в отчёте значения флагов, где может быть секрет.
pub fn masked_argv(argv: &[String]) -> Vec<String> {
    redact::masked_argv(argv)
}

fn system_name() -> &'static str {
    match env::consts::OS {
        "windows" => "Windows",
        "macos" => "Darwin",
        "linux" => "Linux",
        other => other,
    }
}

fn os_platform() -> String {
    format!("{} {}", system_name(), env::consts::ARCH)
}

fn locale_name() -> String {
    env::var("LC_ALL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            env::var("LC_MESSAGES")
                .ok()
                .filter(|value| !value.trim().is_empty())
        })
        .or_else(|| {
            env::var("LANG")
                .ok()
                .filter(|value| !value.trim().is_empty())
        })
        .unwrap_or_else(|| "?".to_string())
}

/// Текстовая диагностика для отчёта и команды `--diag`.
///
/// Аргументы командной строки можно передать явно через
/// [`diag_block_with_argv`]; эта обёртка берёт текущие `std::env::args()`.
pub fn diag_block(
    paths: &AppPaths,
    exc_type: Option<&str>,
    exc: Option<&str>,
    traceback: Option<&str>,
) -> String {
    let argv: Vec<String> = env::args().collect();
    diag_block_with_argv(paths, exc_type, exc, traceback, &argv)
}

/// То же, но с заданным `argv` - удобно для тестов и хуков.
pub fn diag_block_with_argv(
    paths: &AppPaths,
    exc_type: Option<&str>,
    exc: Option<&str>,
    traceback: Option<&str>,
    argv: &[String],
) -> String {
    let tty = io::stdout().is_terminal();
    let config_found = if paths.config.is_file() {
        "да"
    } else {
        "нет"
    };
    let mut lines = vec![
        format!("версия: {}", version()),
        "запуск: бинарник".to_string(),
        format!("ОС: {} ({})", os_platform(), env::consts::ARCH),
        format!("Python: Rust {}", env!("CARGO_PKG_VERSION")),
        format!("конфиг: {}", paths.config.display()),
        format!("конфиг найден: {config_found}"),
        format!("кеш: {}", paths.cache.display()),
        format!("stdout: utf-8, tty={tty}"),
        format!("локаль: {}", locale_name()),
        format!("команда: {}", masked_argv(argv).join(" ")),
    ];
    let telemetry_enabled = if telemetry::enabled(paths, false) {
        "включена"
    } else {
        "выключена"
    };
    let endpoint_set = if telemetry::endpoint(paths).is_empty() {
        "не настроена"
    } else {
        "настроена"
    };
    lines.push(format!(
        "телеметрия: {telemetry_enabled}, в очереди {}, отправка {endpoint_set}",
        telemetry::pending(paths)
    ));
    if let Some(exc_type) = exc_type {
        lines.push(format!(
            "исключение: {exc_type}: {}",
            exc.unwrap_or_default()
        ));
        if let Some(traceback) = traceback {
            let all: Vec<&str> = traceback.trim().lines().collect();
            let start = all.len().saturating_sub(30);
            lines.push("traceback:".to_string());
            for line in &all[start..] {
                lines.push((*line).to_string());
            }
        }
    }
    sanitize(&lines.join("\n"))
}

/// Вывод `--diag`: без сети и без разбора конфига.
pub fn diagnostics_text(paths: &AppPaths) -> String {
    diag_block(paths, None, None, None)
}

/// Заголовок Issue: ОС и текст исключения.
pub fn issue_title(exc_type: Option<&str>, exc: Option<&str>) -> String {
    let Some(exc_type) = exc_type else {
        return "Отчёт об ошибке rb-tui".to_string();
    };
    short(
        &format!(
            "[{}] {exc_type}: {}",
            system_name(),
            exc.unwrap_or_default()
        ),
        120,
    )
}

/// Тело Issue по шаблону `bug_report.md`.
pub fn format_body(paths: &AppPaths, exc_type: &str, exc: &str, traceback: Option<&str>) -> String {
    let error = short(&format!("{exc_type}: {exc}"), 300);
    let diagnostic = diag_block(paths, Some(exc_type), Some(exc), traceback);
    [
        "### Что случилось".to_string(),
        String::new(),
        format!("`{error}`"),
        String::new(),
        "### Как повторить".to_string(),
        String::new(),
        "1. _(добавь шаги, если знаешь)_".to_string(),
        String::new(),
        "### Ожидалось".to_string(),
        String::new(),
        "_(что должно было произойти)_".to_string(),
        String::new(),
        "### Диагностика".to_string(),
        String::new(),
        "```text".to_string(),
        diagnostic,
        "```".to_string(),
    ]
    .join("\n")
}

/// Процентное кодирование как `urllib.parse.quote(..., safe="/")`.
pub fn quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        let ch = *byte as char;
        if byte.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '~' | '/') {
            out.push(ch);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn truncate_chars(value: &str, count: usize) -> String {
    value.chars().take(count).collect()
}

/// Ссылка на форму нового Issue с заполненными полями.
///
/// GitHub отклоняет слишком длинные URL, поэтому тело аккуратно укорачиваем.
pub fn build_url(title: &str, body: &str) -> String {
    let mut body = body.to_string();
    loop {
        let query = format!(
            "template={}&title={}&body={}",
            quote(TEMPLATE),
            quote(title),
            quote(&body)
        );
        let url = format!("https://github.com/{}/issues/new?{query}", repo());
        if url.chars().count() <= MAX_URL || body.chars().count() <= 400 {
            return url;
        }
        let count = body.chars().count();
        let keep = (count as f64 * 0.8) as usize;
        body = format!("{}\n\n…отчёт обрезан", truncate_chars(&body, keep));
    }
}

/// Путь к файлу отчёта с меткой времени или заданным штампом.
pub fn report_path(cache: &Path, stamp: Option<&str>) -> PathBuf {
    let stamp = match stamp {
        Some(stamp) if !stamp.is_empty() => stamp.to_string(),
        _ => Local::now().format("%Y%m%d-%H%M%S-%6f").to_string(),
    };
    cache.join(format!("{REPORT_PREFIX}{stamp}.log"))
}

fn report_names(cache: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(cache) else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            name.starts_with(REPORT_PREFIX).then_some(name)
        })
        .collect()
}

/// Оставить `keep` самых свежих отчётов; вернуть число удалённых.
pub fn prune_reports(cache: &Path, keep: usize) -> usize {
    let mut names = report_names(cache);
    names.sort();
    let remove = names.len().saturating_sub(keep);
    let mut removed = 0;
    for name in names.into_iter().take(remove) {
        if fs::remove_file(cache.join(name)).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Сохранить отчёт в кеш и оставить три последних.
pub fn write_report(cache: &Path, body: &str) -> io::Result<PathBuf> {
    write_report_to(cache, &report_path(cache, None), body)
}

/// Сохранить отчёт по конкретному пути и подчистить старые.
pub fn write_report_to(cache: &Path, path: &Path, body: &str) -> io::Result<PathBuf> {
    fs::create_dir_all(cache)?;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let mut file = fs::File::create(path)?;
    file.write_all(body.trim_end().as_bytes())?;
    file.write_all(b"\n")?;
    prune_reports(cache, KEEP_REPORTS);
    Ok(path.to_path_buf())
}

/// Самый свежий сохранённый отчёт в каталоге кеша.
pub fn last_report(cache: &Path) -> Option<PathBuf> {
    let mut names = report_names(cache);
    names.sort_by(|left, right| right.cmp(left));
    names.first().map(|name| cache.join(name))
}

/// Открыть ссылку в браузере. Ошибка запуска не должна ронять команду.
pub fn open_issue(url: &str) -> bool {
    let result = if cfg!(windows) {
        Command::new("cmd").args(["/C", "start", "", url]).status()
    } else if cfg!(target_os = "macos") {
        Command::new("open").arg(url).status()
    } else {
        Command::new("xdg-open").arg(url).status()
    };
    matches!(result, Ok(status) if status.success())
}

fn title_from_report(body: &str) -> String {
    let mut chars = body.char_indices();
    while let Some((start, ch)) = chars.next() {
        if ch != '`' {
            continue;
        }
        let content_start = start + ch.len_utf8();
        for (end, next) in chars.by_ref() {
            if next == '`' {
                let candidate = &body[content_start..end];
                if !candidate.is_empty()
                    && !candidate.contains('\n')
                    && candidate.chars().count() <= 120
                {
                    return short(candidate, 120);
                }
                break;
            }
            if next == '\n' {
                break;
            }
        }
    }
    "Отчёт об ошибке rb-tui".to_string()
}

fn can_prompt() -> bool {
    if env::var_os("RB_TUI_NO_REPORT_PROMPT").is_some() {
        return false;
    }
    io::stdin().is_terminal() && io::stderr().is_terminal()
}

fn prompt(url: &str, body: &str) {
    println!("  [Enter] открыть Issue на GitHub с заполненным отчётом");
    println!("  [v]     показать отчёт");
    println!("  [n]     выйти без отчёта");
    loop {
        print!("  выбор: ");
        let _ = io::stdout().flush();
        let mut answer = String::new();
        match io::stdin().read_line(&mut answer) {
            Ok(0) | Err(_) => {
                println!();
                return;
            }
            Ok(_) => {}
        }
        let answer = answer.trim().to_lowercase();
        if answer.is_empty() || answer == "y" || answer == "д" {
            if open_issue(url) {
                println!("  браузер открыт: проверь вкладку и нажми «Create»");
            } else {
                println!("  браузер не открылся. Ссылка: {url}");
            }
            return;
        }
        if answer == "v" || answer == "п" {
            println!();
            println!("{body}");
            return;
        }
        if answer == "n" || answer == "no" || answer == "н" {
            return;
        }
        println!("  Enter – открыть, v – показать, n – выйти");
    }
}

/// Сохранить отчёт, показать путь и предложить открыть Issue.
pub fn handle(
    paths: &AppPaths,
    exc_type: &str,
    exc: &str,
    traceback: Option<&str>,
) -> io::Result<String> {
    let body = format_body(paths, exc_type, exc, traceback);
    let path = write_report(&paths.cache, &body)?;
    let title = issue_title(Some(exc_type), Some(exc));
    let url = build_url(&title, &body);
    eprintln!();
    eprintln!(
        "  непредвиденная ошибка: {}",
        short(&format!("{exc_type}: {exc}"), 300)
    );
    eprintln!("  отчёт: {}", path.display());
    if can_prompt() {
        prompt(&url, &body);
    } else {
        eprintln!("  отправить: {url}");
    }
    Ok(url)
}

/// Открыть Issue с сохранённым отчётом. Без файлов возвращает NotFound.
pub fn send_report(cache: &Path, path: Option<&Path>) -> io::Result<String> {
    let path = match path {
        Some(path) => path.to_path_buf(),
        None => last_report(cache).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "нет сохранённых отчётов об ошибках",
            )
        })?,
    };
    let body = fs::read_to_string(&path)?;
    let url = build_url(&title_from_report(&body), &body);
    if !open_issue(&url) {
        println!("  браузер не открылся. Ссылка:");
        println!("  {url}");
    }
    Ok(url)
}

/// Подключить перехват паник с сохранением отчёта.
///
/// Повторный вызов и переменная `RB_TUI_NO_CRASH_HOOK` ничего не делают.
pub fn install() {
    INSTALLED.call_once(|| {
        if env::var_os("RB_TUI_NO_CRASH_HOOK").is_some() {
            return;
        }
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
            let trace = format!(
                "PanicError: {message}\nв {location}\n\n{}",
                std::backtrace::Backtrace::force_capture()
            );
            debug::error(
                "crash",
                &format!("PanicError: {message}"),
                &[("where", location.as_str())],
            );
            let paths = AppPaths::discover(None);
            let _ = handle(&paths, "PanicError", &message, Some(&trace));
            previous(info);
        }));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths_in(tmp: &Path) -> AppPaths {
        AppPaths::new(tmp.join("opencode.json"), tmp.join("cache"))
    }

    #[test]
    fn hides_api_key() {
        let text = r#"{"apiKey": "sk-live-secret123"}"#;
        assert!(!sanitize(text).contains("secret123"));
    }

    #[test]
    fn hides_bearer_token() {
        let text = "Authorization: Bearer abcdef123456789";
        assert!(!sanitize(text).contains("abcdef123456789"));
    }

    #[test]
    fn hides_sk_token_anywhere() {
        assert!(!sanitize("ключ sk-abcdef123456").contains("sk-abcdef123456"));
    }

    #[test]
    fn hides_webhook_url() {
        let text = "https://discord.com/api/webhooks/123/SECRET";
        assert!(!sanitize(text).contains("SECRET"));
    }

    #[test]
    fn hides_slack_webhook_url() {
        let text = "https://hooks.slack.com/services/T00000000/B00000000/SECRET";
        assert!(!sanitize(text).contains("SECRET"));
    }

    #[test]
    fn replaces_home_directory() {
        let env = crate::paths::env_map();
        let home = crate::paths::home_dir(&env).display().to_string();
        if home.is_empty() || home == "/" || home == "\\" {
            return;
        }
        let text = sanitize(&format!("{home}/project"));
        assert!(text.starts_with('~'), "{text}");
    }

    #[test]
    fn strips_ansi() {
        assert_eq!(sanitize("\x1b[31mred\x1b[0m"), "red");
    }

    #[test]
    fn diag_masks_webhook_argument() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        let token = "abcdef1234567890";
        let url = format!("https://example.com/h/{token}");
        for argv in [
            vec!["rb-tui".to_string(), "--webhook".to_string(), url.clone()],
            vec!["rb-tui".to_string(), format!("--webhook={url}")],
        ] {
            let text = diag_block_with_argv(&paths, None, None, None, &argv);
            assert!(!text.contains(token), "{text}");
        }
    }

    #[test]
    fn diag_masks_key_and_base_url() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        let cases = [
            (
                vec![
                    "rb-tui".to_string(),
                    "--key".to_string(),
                    "MY_SECRET_KEY".to_string(),
                ],
                "MY_SECRET_KEY",
            ),
            (
                vec!["rb-tui".to_string(), "--key=sk-abc123".to_string()],
                "sk-abc123",
            ),
            (
                vec![
                    "rb-tui".to_string(),
                    "--base-url".to_string(),
                    "https://u:p@x".to_string(),
                ],
                "https://u:p@x",
            ),
        ];
        for (argv, secret) in cases {
            let text = diag_block_with_argv(&paths, None, None, None, &argv);
            assert!(!text.contains(secret), "{text}");
        }
    }

    #[test]
    fn masked_argv_both_spellings() {
        let argv = |items: &[&str]| -> Vec<String> {
            items.iter().map(|item| (*item).to_string()).collect()
        };
        assert_eq!(
            masked_argv(&argv(&["rb-tui", "--key", "sk-1", "--api-key=k2"])),
            argv(&["rb-tui", "--key", "<скрыто>", "--api-key=<скрыто>"])
        );
        assert_eq!(
            masked_argv(&argv(&["rb-tui", "stats", "--webhook", "https://h/x"])),
            argv(&["rb-tui", "stats", "--webhook", "<скрыто>"])
        );
        assert_eq!(
            masked_argv(&argv(&["rb-tui", "--key"])),
            argv(&["rb-tui", "--key"])
        );
        assert_eq!(
            masked_argv(&argv(&["rb-tui", "probe", "gpt-5"])),
            argv(&["rb-tui", "probe", "gpt-5"])
        );
    }

    #[test]
    fn base_url_keeps_host_but_drops_secret() {
        let argv: Vec<String> = [
            "rb-tui",
            "--base-url",
            "https://u:p@gw.example.com:8443/v1?k=s",
        ]
        .iter()
        .map(|item| item.to_string())
        .collect();
        let out = masked_argv(&argv);
        assert_eq!(out[2], "https://gw.example.com:8443/v1");
        assert!(!out.join(" ").contains("u:p"));
        assert!(!out.join(" ").contains("k=s"));
    }

    #[test]
    fn safe_url_rejects_junk() {
        assert_eq!(safe_url("не адрес"), "<адрес не разобран>");
        assert_eq!(safe_url("https:///nohost"), "<адрес не разобран>");
        assert_eq!(
            safe_url("http://localhost:9090/api"),
            "http://localhost:9090/api"
        );
    }

    #[test]
    fn write_report_keeps_three() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tmp.path();
        for index in 0..5 {
            write_report_to(
                cache,
                &cache.join(format!("crash-{index}.log")),
                &format!("body {index}"),
            )
            .unwrap();
        }
        let mut left = report_names(cache);
        left.sort();
        assert_eq!(left.len(), KEEP_REPORTS);
        assert!(left.contains(&"crash-4.log".to_string()));
    }

    #[test]
    fn last_report_is_newest() {
        let tmp = tempfile::tempdir().unwrap();
        for name in ["crash-1.log", "crash-9.log", "crash-5.log"] {
            fs::write(tmp.path().join(name), "x").unwrap();
        }
        let last = last_report(tmp.path()).unwrap();
        assert!(last.ends_with("crash-9.log"));
    }

    #[test]
    fn last_report_when_empty() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(last_report(tmp.path()).is_none());
    }

    #[test]
    fn format_body_has_template_sections() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        let body = format_body(&paths, "ValueError", "boom", None);
        for heading in [
            "### Что случилось",
            "### Как повторить",
            "### Ожидалось",
            "### Диагностика",
        ] {
            assert!(body.contains(heading), "{body}");
        }
        assert!(body.contains("ValueError: boom"), "{body}");
    }

    #[test]
    fn title_mentions_os_and_error() {
        let title = issue_title(Some("ValueError"), Some("boom"));
        assert!(title.contains("ValueError"), "{title}");
        assert!(title.contains("boom"), "{title}");
    }

    #[test]
    fn build_url_prefills_template() {
        let url = build_url("Заголовок", "тело");
        assert!(url.starts_with("https://github.com/"), "{url}");
        assert!(url.contains("/issues/new?"), "{url}");
        assert!(url.contains("template=bug_report.md"), "{url}");
        assert!(url.contains("title="), "{url}");
        assert!(url.contains("body="), "{url}");
    }

    #[test]
    fn build_url_fits_github_limit() {
        let body = "я".repeat(20_000);
        let url = build_url("t", &body);
        assert!(url.chars().count() <= MAX_URL);
    }

    #[test]
    fn diag_has_version_and_os() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        let text = diagnostics_text(&paths);
        assert!(text.contains("версия:"), "{text}");
        assert!(text.contains("ОС:"), "{text}");
    }

    #[test]
    fn send_report_uses_saved_file() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tmp.path();
        let path = cache.join("crash-1.log");
        fs::write(&path, "### Что случилось\n\n`ValueError: boom`\n").unwrap();
        let body = fs::read_to_string(&path).unwrap();
        let url = build_url(&title_from_report(&body), &body);
        assert!(url.contains("ValueError"), "{url}");
    }

    #[test]
    fn send_report_without_files_raises() {
        let tmp = tempfile::tempdir().unwrap();
        let error = send_report(tmp.path(), None).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }
}
