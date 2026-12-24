//! CLI Rust-версии rb-tui.
//!
//! Первый срез: `version`, `config check`, `config settings` и
//! `config normalize-names`. Остальные команды переносятся следом, сверяясь
//! с Python-реализацией.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{ArgAction, Parser, Subcommand};

use rb_tui::settings::Settings;
use rb_tui::utils::Paint;
#[allow(unused_imports)]
use rb_tui::{
    api, app, catalog, config, debug, guard, metrics, paths, probe, redact, refs, settings, status,
    sync, update, utils,
};

// Временные объявления до правки запрещённого `lib.rs`: так модули собираются
// и тестируются в бинарном таргете. В библиотеке им нужны `pub mod commands;`
// и `pub mod agent;`.
pub mod agent;
pub mod commands;

const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Parser, Debug)]
#[command(
    name = "rb-tui",
    about = "Каталог моделей ReformBoss для OpenCode",
    disable_version_flag = true,
    arg_required_else_help = true
)]
struct Cli {
    /// Путь к конфигу OpenCode
    #[arg(long, global = true, value_name = "PATH")]
    config: Option<PathBuf>,

    /// Показать версию
    #[arg(long, global = true, action = ArgAction::SetTrue)]
    version: bool,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Проверить конфиг (по умолчанию)
    Config {
        #[command(subcommand)]
        action: Option<ConfigAction>,
    },
    /// Показать версию
    Version,
}

#[derive(Subcommand, Debug)]
enum ConfigAction {
    /// Проверить структуру, ключ и модели
    Check,
    /// Показать или изменить настройки rb-tui
    Settings {
        /// Пары ключ=значение
        args: Vec<String>,
    },
    /// Переписать имена моделей на человеческие
    #[command(name = "normalize-names")]
    NormalizeNames,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let paint =
        Paint::new(std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none());

    if cli.version {
        println!("rb-tui v{VERSION}");
        return ExitCode::SUCCESS;
    }

    let env = paths::env_map();
    let home = paths::home_dir(&env);
    let platform = paths::Platform::current();
    let config_path = match cli.config {
        Some(path) => paths::expand_path(&path.to_string_lossy(), &home, &env),
        None => paths::discover_config(&env, &home, platform),
    };
    let cache = paths::cache_dir(&env, &home, platform);
    let settings_path = cache.join("settings.json");
    let state_path = cache.join("catalog-state.json");

    match cli.command.unwrap_or(Command::Config { action: None }) {
        Command::Version => {
            println!("rb-tui v{VERSION}");
            ExitCode::SUCCESS
        }
        Command::Config { action } => match action.unwrap_or(ConfigAction::Check) {
            ConfigAction::Check => {
                for issue in config::config_check(&config_path, &state_path) {
                    println!("{issue}");
                }
                ExitCode::SUCCESS
            }
            ConfigAction::NormalizeNames => {
                let settings = Settings::load(&settings_path);
                match config::normalize_names(&config_path, &settings) {
                    Ok((true, message)) => {
                        println!("{}", paint.green(&format!("  {message}")));
                        ExitCode::SUCCESS
                    }
                    Ok((false, message)) | Err(message) => {
                        println!("{}", paint.red(&format!("  {message}")));
                        ExitCode::FAILURE
                    }
                }
            }
            ConfigAction::Settings { args } => run_settings(&settings_path, &args, &paint),
        },
    }
}

fn run_settings(path: &Path, args: &[String], paint: &Paint) -> ExitCode {
    let mut settings = Settings::load(path);
    if !args.is_empty() {
        for token in args {
            let Some((key, raw)) = token.split_once('=') else {
                println!(
                    "{}",
                    paint.red(&format!("  формат ключ=значение, а не {token:?}"))
                );
                return ExitCode::FAILURE;
            };
            match settings.set_value(key.trim(), raw) {
                Ok(message) => println!("{}", paint.green(&format!("  {message}"))),
                Err(message) => {
                    println!("{}", paint.red(&format!("  {message}")));
                    return ExitCode::FAILURE;
                }
            }
        }
        if let Err(error) = settings.save(path) {
            println!(
                "{}",
                paint.red(&format!("  настройки не сохранены: {error}"))
            );
            return ExitCode::FAILURE;
        }
    }
    println!("{}", paint.bold("  НАСТРОЙКИ rb-tui"));
    for line in settings.summary_lines() {
        println!("{line}");
    }
    ExitCode::SUCCESS
}
