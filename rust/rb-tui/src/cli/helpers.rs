//! Общие помощники CLI: ошибки, ключ, конфиг, пути и вывод.

use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::api;
use crate::app::AppPaths;
use crate::config;
use crate::console;
use crate::debug;
use crate::paths;
use crate::utils::{self, Paint};

/// Сообщение паузы перед закрытием окна на Windows: как в Python-версии.
pub const WAIT_MESSAGE: &str = "\nНажми Enter, чтобы закрыть окно...";

/// Показать ошибку, записать её в отладку и вернуть код `1`.
pub fn fail(paint: &Paint, message: &str) -> i32 {
    debug::error("cli", message, &[]);
    println!("{}", paint.red(message));
    console::wait_before_exit(WAIT_MESSAGE);
    1
}

/// Ключ обязателен для проб, бенчмарков и синка.
pub fn require_key(paint: &Paint, key: Option<&str>) -> Result<String, i32> {
    match key.filter(|value| !value.is_empty()) {
        Some(value) => Ok(value.to_string()),
        None => Err(fail(
            paint,
            "  apiKey не найден: пробы и бенчмарки обращаются к API",
        )),
    }
}

/// `baseURL` и ключ: конфиг → окружение → сохранённый ключ.
pub fn base_and_key(paths: &AppPaths, settings: &Map<String, Value>) -> (String, Option<String>) {
    api::base_and_key(settings, &paths.cache)
}

/// Настройки OpenCode, если конфиг есть; иначе пустые (для офлайн-экспорта).
pub fn optional_config(paths: &AppPaths) -> (Map<String, Value>, Vec<String>) {
    if !paths.config.is_file() {
        return (Map::new(), Vec::new());
    }
    match config::load_config(&paths.config) {
        Ok(data) => (data.settings, data.models),
        Err(_) => (Map::new(), Vec::new()),
    }
}

/// Путь к кэшу IDE из аргумента `--ide-cache`.
pub fn ide_cache(args: &super::parser::Args) -> Option<&Path> {
    args.ide_cache.as_deref().map(Path::new)
}

/// Порт из аргумента: ноль и мусор означают «по умолчанию».
pub fn port_option(value: Option<i64>) -> Option<u16> {
    value
        .filter(|port| *port != 0)
        .and_then(|port| u16::try_from(port).ok())
}

/// Хост из аргумента: пустая строка означает «по умолчанию».
pub fn host_option(value: Option<&str>) -> Option<&str> {
    value.filter(|host| !host.is_empty())
}

/// Напечатать готовый блок, добавив перевод строки, если его нет.
pub fn print_block(text: &str) {
    print!("{text}");
    if !text.ends_with('\n') {
        println!();
    }
}

/// Напечатать результат `render_*` как есть: переводы строк уже внутри.
pub fn print_render(text: &str) {
    print!("{text}");
}

/// Поставить тег модели или снять его пустым значением.
pub fn set_tag(paths: &AppPaths, model_id: &str, tag: &str) {
    let mut tags = utils::load_tags(&paths.cache);
    if tag.is_empty() {
        tags.remove(model_id);
    } else {
        tags.insert(model_id.to_string(), tag.to_string());
    }
    let _ = utils::save_tags(&paths.cache, &tags);
}

/// Что показать пользователю, если конфиг не найден.
pub fn searched_paths() -> Vec<PathBuf> {
    let env = paths::env_map();
    let home = paths::home_dir(&env);
    if let Some(explicit) = env
        .get("RB_TUI_CONFIG")
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
    {
        return vec![paths::expand_path(explicit, &home, &env)];
    }
    paths::candidate_files(&env, &home, paths::Platform::current())
}

/// Действие пользователя до выхода: пустой stdin или терминал.
pub fn interactive() -> bool {
    use std::io::IsTerminal;
    io::stdin().is_terminal() && io::stdout().is_terminal()
}

/// Бронет бюджет, выполняет сценарий и списывает только успех.
pub fn run_probe_command(
    paths: &AppPaths,
    count: i64,
    models: &[String],
    handler: impl FnOnce(),
) {
    if !crate::commands::reserve_probes(paths, count) {
        return;
    }
    handler();
    crate::guard::commit(&paths.probe_state(), count, models);
}

/// Число как в Python `str(float)`: целые значения печатаются с `.0`.
pub fn py_number(value: f64) -> String {
    if value.is_finite() && value.fract() == 0.0 {
        format!("{value:.1}")
    } else {
        value.to_string()
    }
}

/// `Option<f64>` как в Python: `None` или число.
pub fn py_opt(value: Option<f64>) -> String {
    match value {
        Some(number) => py_number(number),
        None => "None".to_string(),
    }
}
