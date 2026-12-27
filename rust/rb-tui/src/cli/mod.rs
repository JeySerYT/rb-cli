//! Командная строка rb-tui: разбор, проверка и выполнение команд.

mod catalog_cmds;
mod config_cmds;
mod early;
mod early_setup;
pub mod helpers;
pub mod parser;
mod report;
mod report_ops;
#[cfg(test)]
mod tests;
pub mod validate;

use std::io::{self, IsTerminal};
use std::path::Path;
use std::time::Duration;

use crate::app::AppPaths;
use crate::console;
use crate::crash;
use crate::debug;
use crate::telemetry;
use crate::utils::Paint;

fn argument_error(message: &str) -> i32 {
    let help = parser::help_text();
    if let Some(usage) = help.lines().next() {
        eprintln!("{usage}");
    }
    eprintln!("rb-tui: error: {message}");
    2
}

/// Запуск с аргументами процесса: `main()` для Rust-бинарника.
pub fn run_from_env() -> i32 {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    run(&argv)
}

/// Разобрать аргументы, проверить их и выполнить команду.
///
/// Возвращает код выхода процесса. Ошибки разбора печатаются в stderr с
/// кодом `2`, как у argparse; ошибки выполнения уже сами печатают сообщение.
pub fn run(argv: &[String]) -> i32 {
    let paint = Paint::new(console::setup() && console::color_enabled());
    let args = match parser::parse(argv) {
        Ok(args) => args,
        Err(message) => return argument_error(&message),
    };
    if args.help {
        print!("{}", parser::help_text());
        return 0;
    }
    if let Err(message) = validate::validate_args(&args) {
        return argument_error(&message);
    }

    let paths = AppPaths::discover(args.config.as_deref().map(Path::new));
    let _ = paths.ensure_cache();
    debug::init(&paths.cache);
    debug::install_panic_hook();
    crash::install();

    let command_name = match &args.command {
        Some(name) => name.clone(),
        None if argv.is_empty() => "interactive".to_string(),
        None => "legacy".to_string(),
    };
    telemetry::record(
        &paths,
        "cli",
        &[("command", telemetry::Field::text(&command_name))],
        args.no_telemetry,
    );
    let _ = telemetry::flush_async(&paths, args.no_telemetry, Duration::from_secs(5));
    if telemetry::notice_once(&paths) && io::stderr().is_terminal() {
        eprintln!("{}", paint.dim(&format!("  {}", telemetry::notice_text())));
    }

    if let Some(key) = args.key.as_deref().filter(|value| !value.is_empty()) {
        std::env::set_var("REFORMBOSS_API_KEY", key);
    }
    if let Some(base_url) = args
        .base_url
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        std::env::set_var("REFORMBOSS_API_BASE_URL", base_url);
    }

    if let Some(code) = early::dispatch(&paint, &paths, &args) {
        return code;
    }
    if let Some(code) = catalog_cmds::dispatch(&paint, &paths, &args) {
        return code;
    }
    let Some(config_data) = config_cmds::load(&paint, &paths) else {
        return 1;
    };
    let (base, key) = helpers::base_and_key(&paths, &config_data.settings);
    if let Some(code) = config_cmds::dispatch(&paint, &paths, &args, &base, key.as_deref()) {
        return code;
    }
    report::dispatch(
        &paint,
        &paths,
        &args,
        &config_data.models,
        &base,
        key.as_deref(),
    )
}
