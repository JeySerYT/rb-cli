//! Разбор командной строки rb-tui: команды, легаси-флаги, нормализация.
//!
//! Порт парсера из `rb_tui/cli.py`. Разбор рукописный: argparse-ловушки
//! (необязательные значения, опции до и после команды, плоские флаги)
//! проще повторить явно, чем выводить из clap.

use crate::agents;

mod args;
mod normalize;
mod options;

pub use args::Args;
use normalize::{assign_positionals, normalize};
use options::apply_option;

// Прежние глаголы: теперь это обычные команды/флаги.
const LEGACY_COMMANDS: [(&str, &[&str]); 7] = [
    ("daemon", &["agent", "run"]),
    ("watch", &["agent", "watch"]),
    ("top", &["stats", "top"]),
    ("schedule", &["agent"]),
    ("config-check", &["config", "check"]),
    ("autostart", &["agent", "install"]),
    ("hooks", &["config"]),
];

const COMMANDS: [&str; 17] = [
    "sync", "report", "models", "config", "test", "probe", "bench", "stats", "serve", "agent",
    "setup", "doctor", "update", "uninstall", "debug", "diag", "version",
];

const SORT_CHOICES: [&str; 4] = ["ttft", "tps", "rate", "combined"];
const SOURCE_CHOICES: [&str; 3] = ["auto", "api", "ide"];
const SCHEDULE_CHOICES: [&str; 3] = ["install", "status", "remove"];
const STATS_VIEWS: [&str; 10] = [
    "summary",
    "top",
    "history",
    "trend",
    "lifetime",
    "anomalies",
    "owners",
    "info",
    "search",
    "filter",
];
const CONFIG_ACTIONS: [&str; 10] = [
    "check",
    "settings",
    "prune",
    "prune-unstable",
    "normalize-names",
    "tag",
    "agents",
    "export",
    "telemetry-dump",
    "telemetry-send",
];
const SERVE_ACTIONS: [&str; 3] = ["start", "stop", "status"];
const AGENT_ACTIONS: [&str; 7] = [
    "status", "cycle", "run", "watch", "log", "install", "remove",
];

fn is_command(name: &str) -> bool {
    COMMANDS.contains(&name)
}

/// Старые глаголы в новую форму: `rb-tui top 5` -> `rb-tui stats top 5`.
pub fn expand_subcommands(argv: &[String]) -> Vec<String> {
    if argv.is_empty() {
        return Vec::new();
    }
    let head = argv[0].to_lowercase();
    for (verb, replacement) in LEGACY_COMMANDS {
        if head == verb {
            let mut out: Vec<String> =
                replacement.iter().map(|item| (*item).to_string()).collect();
            out.extend(argv[1..].iter().cloned());
            return out;
        }
    }
    argv.to_vec()
}

fn agent_choices() -> Vec<String> {
    let mut choices: Vec<String> = agents::targets()
        .into_iter()
        .map(str::to_string)
        .collect();
    choices.push("all".to_string());
    choices
}

fn check_choice(name: &str, value: &str, choices: &[String]) -> Result<(), String> {
    if choices.iter().any(|choice| choice == value) {
        return Ok(());
    }
    let list: Vec<String> = choices.iter().map(|item| format!("'{item}'")).collect();
    Err(format!(
        "argument {name}: invalid choice: '{value}' (choose from {})",
        list.join(", ")
    ))
}

fn check_choice_static(name: &str, value: &str, choices: &[&str]) -> Result<(), String> {
    let owned: Vec<String> = choices.iter().map(|item| (*item).to_string()).collect();
    check_choice(name, value, &owned)
}

fn parse_int(name: &str, raw: &str) -> Result<i64, String> {
    raw.trim()
        .parse::<i64>()
        .map_err(|_| format!("argument {name}: invalid int value: '{raw}'"))
}

fn value_after(
    name: &str,
    inline: Option<&str>,
    argv: &[String],
    i: &mut usize,
) -> Result<String, String> {
    if let Some(value) = inline {
        return Ok(value.to_string());
    }
    *i += 1;
    if *i >= argv.len() {
        return Err(format!("argument {name}: expected one argument"));
    }
    Ok(argv[*i].clone())
}

fn optional_value(
    inline: Option<&str>,
    argv: &[String],
    i: &mut usize,
    command_missing: bool,
) -> Option<String> {
    if let Some(value) = inline {
        return Some(value.to_string());
    }
    let next = argv.get(*i + 1)?;
    if next == "--" || (next.starts_with('-') && next != "-") {
        return None;
    }
    if command_missing && is_command(next) {
        return None;
    }
    *i += 1;
    Some(next.clone())
}

fn optional_int(
    name: &str,
    inline: Option<&str>,
    argv: &[String],
    i: &mut usize,
    command_missing: bool,
    default: i64,
) -> Result<i64, String> {
    match optional_value(inline, argv, i, command_missing) {
        Some(raw) => parse_int(name, &raw),
        None => Ok(default),
    }
}

fn reject_inline_flag(name: &str, inline: Option<&str>) -> Result<(), String> {
    if inline.is_some() {
        return Err(format!("argument {name}: ignored explicit argument"));
    }
    Ok(())
}

/// Разобрать argv (без имени программы). Возвращает ошибку в стиле argparse.
pub fn parse(argv: &[String]) -> Result<Args, String> {
    let argv = expand_subcommands(argv);
    let mut args = Args::default();
    let mut command: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();
    let mut end_opts = false;
    let mut i = 0usize;

    while i < argv.len() {
        let token = argv[i].clone();
        if !end_opts && token == "--" {
            end_opts = true;
            i += 1;
            continue;
        }
        let looks_like_option =
            !end_opts && token.starts_with('-') && token != "-" && token != "";
        if looks_like_option {
            if token == "-h" || token == "--help" {
                args.help = true;
                i += 1;
                continue;
            }
            if token == "-y" {
                args.yes = true;
                i += 1;
                continue;
            }
            let (name, inline) = match token.split_once('=') {
                Some((left, right)) if left.starts_with("--") => {
                    (left.to_string(), Some(right.to_string()))
                }
                _ => (token.clone(), None),
            };
            if !name.starts_with("--") {
                return Err(format!("unrecognized arguments: {token}"));
            }
            let inline = inline.as_deref();
            let cmd = command.as_deref();
            let missing = command.is_none();
            apply_option(
                &mut args,
                cmd,
                &name,
                inline,
                &argv,
                &mut i,
                missing,
            )?;
            i += 1;
            continue;
        }

        if command.is_none() && !end_opts {
            if is_command(&token) {
                command = Some(token);
            } else {
                let list: Vec<String> = COMMANDS.iter().map(|item| format!("'{item}'")).collect();
                return Err(format!(
                    "argument КОМАНДА: invalid choice: '{}' (choose from {})",
                    token,
                    list.join(", ")
                ));
            }
        } else {
            positionals.push(token);
        }
        i += 1;
    }

    assign_positionals(&mut args, command.as_deref(), &positionals)?;
    args.command = command;
    normalize(&mut args);
    Ok(args)
}

/// Краткая справка в духе Python-версии: команды и примеры, без стены флагов.
pub fn help_text() -> String {
    [
        "usage: rb-tui [-h] [--version] [-y] КОМАНДА ...",
        "",
        "Каталог моделей ReformBoss для OpenCode: синк, пробы, метрики, дашборд,",
        "фоновый агент.",
        "",
        "позиционные аргументы:",
        "  КОМАНДА",
        "    sync        синхронизировать каталог ReformBoss с конфигом OpenCode",
        "    report      отчёт по каталогу: что добавилось и пропало",
        "    models      каталог, статус, скорость и автовыбор основной модели",
        "    config      конфиг и настройки rb-tui",
        "    test        проверить порцию моделей (бюджет + ротация)",
        "    probe       проверить одну модель (с учётом cooldown)",
        "    bench       бенчмарк: задачи, A/B-сравнение, скорость",
        "    stats       метрики: сводка, топ, история, аномалии",
        "    serve       веб-дашборд",
        "    agent       фоновый агент: статус, цикл, лог, автозапуск",
        "    setup       первая настройка: ключ + конфиги агентов",
        "    doctor      проверить ключ, каталог и конфиги агентов",
        "    update      обновить standalone-бинарник",
        "    uninstall   удалить rb-tui: кеш, ключ и бинарник (если можно)",
        "    debug       журналы отладки: показать, очистить, проверить уведомления",
        "    diag        собрать диагностику для отчёта об ошибке",
        "    version     показать версию",
        "",
        "опции:",
        "  -h, --help         показать эту справку",
        "  --version          версия rb-tui",
        "  -y, --yes          не спрашивать подтверждение",
        "  --no-telemetry     не собирать телеметрию в этом запуске",
        "  --config PATH      путь к opencode.json/jsonc (иначе по ОС)",
        "  --key KEY          API-ключ (перекрывает конфиг)",
        "  --base-url URL     base URL шлюза (default: https://api.reformboss.com/v1)",
        "  --source {auto,api,ide}  источник каталога (default: auto)",
        "  --ide-cache PATH   models-cache.json IDE или JSON-выгрузка API",
        "",
        "примеры:",
        "  rb-tui sync                  каталог в конфиг + проверить порцию",
        "  rb-tui probe gpt-5           проверить одну модель",
        "  rb-tui stats top 5 --sort tps",
        "  rb-tui serve                 дашборд на 127.0.0.1:9090",
        "  rb-tui serve stop            остановить дашборд",
        "  rb-tui agent install --every 600",
        "  rb-tui config settings backups_keep=10",
        "  rb-tui config prune-unstable --dry-run",
        "",
        "общие флаги (--config, --key, --base-url, --source, --ide-cache)",
        "работают и до команды, и после неё.",
        "без аргументов - интерактивный экран; старые плоские флаги",
        "(--sync, --serve-port, --top 5) тоже по-прежнему действуют.",
    ]
    .join("\n")
        + "\n"
}
