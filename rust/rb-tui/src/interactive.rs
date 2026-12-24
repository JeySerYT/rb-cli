//! Интерактивное меню: компактный экран, выбор действия и маршрутизация.
//!
//! Порт `rb_tui/interactive.py`. В Python вывод и действия привязаны к
//! глобальным функциям и `mock.patch` в тестах. Здесь побочные эффекты
//! собраны в трейт [`Host`]: у него есть реализации по умолчанию на настоящих
//! модулях, а тесты подставляют свой хост с буфером вывода и готовыми
//! ответами. Состояние меню (`State`) меняется по тем же правилам, что и в
//! Python-эталоне.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use chrono::Local;
use serde_json::Value;

use crate::alerts::{self, NotifyReport};
use crate::app::AppPaths;
use crate::catalog::CatalogMeta;
use crate::commands;
use crate::config;
use crate::console;
use crate::debug;
use crate::metrics::{self, Metrics};
use crate::probe::Row;
use crate::render;
use crate::schedule;
use crate::settings::Settings;
use crate::sync::{self, Edits};
use crate::update;
use crate::utils::{self, Paint};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const FZF_HEADER: &str = "Tab - выбрать, Enter - подтвердить, Esc - отмена";

/// Пункт меню: группа, клавиша, подпись. Формат совпадает с `render_menu`.
pub type MenuItem = (String, String, String);

/// Итог обновления каталога из колбэка `refresh`.
#[derive(Clone, Debug, Default)]
pub struct RefreshState {
    pub live: Vec<String>,
    pub new: Vec<String>,
    pub gone: Vec<String>,
    pub cfg_models: Vec<String>,
    pub prev_date: Option<String>,
    pub appeared: Vec<String>,
    pub disappeared: Vec<String>,
    pub source_meta: Option<CatalogMeta>,
}

/// Изменяемое состояние экрана между выборами в меню.
#[derive(Clone, Debug, Default)]
pub struct State {
    pub live: Vec<String>,
    pub new: Vec<String>,
    pub gone: Vec<String>,
    pub cfg_models: Vec<String>,
    pub prev_date: Option<String>,
    pub appeared: Vec<String>,
    pub disappeared: Vec<String>,
    pub source_meta: Option<CatalogMeta>,
    pub last_results: Option<Vec<Row>>,
}

/// Аргументы одного запуска интерактивного режима.
#[derive(Clone, Debug)]
pub struct RunArgs {
    pub base: String,
    pub key: String,
    pub live: Vec<String>,
    pub new: Vec<String>,
    pub gone: Vec<String>,
    pub prev_date: Option<String>,
    pub appeared: Vec<String>,
    pub disappeared: Vec<String>,
    pub cfg_models: Vec<String>,
    pub probe_budget: Option<i64>,
    pub source_meta: Option<CatalogMeta>,
}

/// Пункты меню с учётом новых и пропавших моделей.
///
/// Пункты `1` и `2` показываются только когда есть что добавить или убрать:
/// так в компактном меню не бывает заведомо пустых действий.
pub fn menu_items(new: &[String], gone: &[String]) -> Vec<MenuItem> {
    let mut items: Vec<MenuItem> = Vec::new();
    if !new.is_empty() {
        items.push((
            "Каталог".to_string(),
            "1".to_string(),
            format!("добавить ({})", new.len()),
        ));
    }
    if !gone.is_empty() {
        items.push((
            "Каталог".to_string(),
            "2".to_string(),
            format!("убрать ({})", gone.len()),
        ));
    }
    let fixed = [
        ("Каталог", "o", "обновить каталог"),
        ("Каталог", "3", "проба"),
        ("Каталог", "4", "в лог"),
        ("Каталог", "h", "спрятать слабые"),
        ("Метрики", "5", "метрики"),
        ("Метрики", "6", "аномалии"),
        ("Метрики", "7", "тренд"),
        ("Инструменты", "c", "конфиг"),
        ("Инструменты", "d", "diff"),
        ("Инструменты", "t", "тег"),
        ("Инструменты", "f", "фильтр"),
        ("Инструменты", "r", "отчёт"),
        ("Инструменты", "a", "агент"),
        ("Инструменты", "s", "настройки"),
        ("Инструменты", "x", "отладка"),
        ("Инструменты", "n", "уведомления"),
        ("Инструменты", "u", "обновление"),
        ("Выход", "q", "выход"),
    ];
    for (group, key, label) in fixed {
        items.push((group.to_string(), key.to_string(), label.to_string()));
    }
    items
}

/// Циановая подсказка меню: в [`Paint`] есть только основные цвета.
fn cyan(paint: &Paint, text: &str) -> String {
    if paint.enabled {
        format!("\x1b[36m{text}\x1b[0m")
    } else {
        text.to_string()
    }
}

/// Разобрать ввод вида `1,3,5`, `2-4`, `all` в список индексов (0-based).
pub fn parse_selection(raw: &str, count: usize) -> Vec<usize> {
    let raw = raw.trim().to_lowercase();
    if raw.is_empty() {
        return Vec::new();
    }
    if matches!(raw.as_str(), "all" | "все" | "*") {
        return (0..count).collect();
    }
    let mut picked = Vec::new();
    for part in raw.replace(' ', "").split(',') {
        if part.is_empty() {
            continue;
        }
        let bounds = match part.split_once('-') {
            Some((start, end))
                if !start.is_empty()
                    && !end.is_empty()
                    && start.chars().all(|ch| ch.is_ascii_digit())
                    && end.chars().all(|ch| ch.is_ascii_digit()) =>
            {
                match (start.parse::<usize>(), end.parse::<usize>()) {
                    (Ok(left), Ok(right)) => (left, right),
                    _ => continue,
                }
            }
            None if part.chars().all(|ch| ch.is_ascii_digit()) => match part.parse::<usize>() {
                Ok(number) => (number, number),
                Err(_) => continue,
            },
            _ => continue,
        };
        let (low, high) = if bounds.0 <= bounds.1 {
            bounds
        } else {
            (bounds.1, bounds.0)
        };
        for number in low..=high {
            if number >= 1 && number <= count && !picked.contains(&(number - 1)) {
                picked.push(number - 1);
            }
        }
    }
    picked
}

/// Записать строки в лог комментариями в конец блока models.
///
/// Локальный перенос `config.append_log`: в Rust-модуле `config.rs` его пока
/// нет, а интерактивному пункту `4` он нужен. Бэкап делается до записи и
/// откатывается, если JSON перестал разбираться.
fn append_log(paths: &AppPaths, lines: &[String]) -> (bool, String) {
    let settings = Settings::load(&paths.settings());
    let raw = match config::read_raw(&paths.config) {
        Ok(raw) => raw,
        Err(error) => return (false, error.to_string()),
    };
    let Some((open, close)) = config::find_models_span(&raw) else {
        return (false, "не нашёл блок models".to_string());
    };
    let indent = config::indent_of_entry(&raw, open);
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
    if !utils::parse_ok(&new_raw) {
        return (false, "лог ломает JSON, откат".to_string());
    }
    let backup = match utils::backup_config(&paths.config, settings.backups_enabled) {
        Ok(backup) => backup,
        Err(error) => return (false, error.to_string()),
    };
    if backup.is_some() {
        let _ = utils::prune_backups(&paths.config, settings.backups_days, settings.backups_keep);
    }
    if let Err(error) = utils::atomic_write(&paths.config, &new_raw) {
        return (false, error.to_string());
    }
    let name = backup
        .as_ref()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "бэкапы выключены".to_string());
    (true, name)
}

/// Удалить тег модели или поставить новый (пустой тег снимает метку).
fn set_tag(paths: &AppPaths, model_id: &str, tag: &str) {
    let mut tags = utils::load_tags(&paths.cache);
    if tag.is_empty() {
        tags.remove(model_id);
    } else {
        tags.insert(model_id.to_string(), tag.to_string());
    }
    let _ = utils::save_tags(&paths.cache, &tags);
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

    let mut out = vec![
        format!("--- {fromfile}"),
        format!("+++ {tofile}"),
    ];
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
fn diff_with_last_backup(paths: &AppPaths) -> String {
    let directory = match paths.config.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let prefix = utils::backup_prefix(&paths.config);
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
    let new_raw = match config::read_raw(&paths.config) {
        Ok(raw) => raw,
        Err(error) => return error.to_string(),
    };
    let old_clean = utils::strip_jsonc(&old_raw);
    let new_clean = utils::strip_jsonc(&new_raw);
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

fn fzf_available() -> bool {
    Command::new("fzf")
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// Побочные эффекты интерактивного режима.
///
/// Реализация по умолчанию говорит с настоящими модулями и консолью. Тесты
/// переопределяют нужные методы: подставляют ответы, собирают вывод в буфер
/// и записывают вызовы действий.
pub trait Host {
    /// Запрос меню; `None` при EOF или Ctrl+C.
    fn ask(&mut self, prompt: &str) -> Option<String> {
        print!("{prompt}");
        let _ = io::stdout().flush();
        let mut line = String::new();
        match io::stdin().read_line(&mut line) {
            Ok(0) | Err(_) => {
                println!();
                None
            }
            Ok(_) => Some(line.trim_end_matches(['\r', '\n']).to_string()),
        }
    }

    /// Строка результата, как Python `print`.
    fn say(&mut self, text: &str) {
        println!("{text}");
    }

    /// Готовый кадр одним write, без лишнего перерисовывания консоли.
    fn write_frame(&mut self, text: &str) {
        console::write_frame(text);
    }

    /// Очистить экран, если это живой терминал.
    fn clear_screen(&mut self) {
        console::clear_screen();
    }

    /// Живой ли ввод и вывод: от этого зависит пауза перед очисткой.
    fn is_interactive(&self) -> bool {
        io::stdin().is_terminal() && io::stdout().is_terminal()
    }

    /// Дать прочитать результат перед очисткой экрана.
    fn pause(&mut self, paint: &Paint) {
        if !self.is_interactive() {
            return;
        }
        let _ = self.ask(&paint.dim("  Enter - дальше... "));
    }

    fn load_metrics(&mut self, paths: &AppPaths) -> Metrics {
        metrics::load_metrics(&paths.metrics_history())
    }

    fn load_tags(&mut self, paths: &AppPaths) -> BTreeMap<String, String> {
        utils::load_tags(&paths.cache)
    }

    fn load_cfg_models(&mut self, paths: &AppPaths) -> Vec<String> {
        config::load_config(&paths.config)
            .map(|data| data.models)
            .unwrap_or_default()
    }

    /// Дата для комментария правки конфига: `ДД.ММ.ГГГГ`.
    fn current_date(&mut self) -> String {
        Local::now().format("%d.%m.%Y").to_string()
    }

    /// Метка времени для сводки: `ДД.ММ.ГГГГ ЧЧ:ММ`.
    fn now_stamp(&mut self) -> String {
        Local::now().format("%d.%m.%Y %H:%M").to_string()
    }

    /// Выбрать несколько элементов: fzf, а без него - нумерованный список.
    fn pick_multi(&mut self, items: &[String], header: &str, prompt: &str) -> Vec<String> {
        if items.is_empty() {
            return Vec::new();
        }
        if !fzf_available() {
            return self.numbered_pick(items, header, prompt);
        }
        let mut child = match Command::new("fzf")
            .args([
                "-m",
                "--prompt",
                prompt,
                "--header",
                header,
                "--height",
                "~80%",
                "--border",
                "--reverse",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(child) => child,
            Err(_) => return self.numbered_pick(items, header, prompt),
        };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(items.join("\n").as_bytes());
        }
        match child.wait_with_output() {
            Ok(output) if output.status.success() => String::from_utf8_lossy(&output.stdout)
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_string)
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Fallback выбора без fzf: тот же список, ввод номерами.
    fn numbered_pick(&mut self, items: &[String], header: &str, prompt: &str) -> Vec<String> {
        let paint = Paint::new(console::color_enabled());
        if !self.is_interactive() {
            self.say(&paint.yellow(
                "  fzf не установлен, а ввод не интерактивный – выбор пропущен",
            ));
            self.say(&paint.dim("  установи fzf или запусти в терминале"));
            return Vec::new();
        }
        let mut lines = vec![paint.dim(&format!("  {header}"))];
        for (index, item) in items.iter().enumerate() {
            lines.push(format!("  {:>3}. {item}", index + 1));
        }
        lines.push(paint.dim(
            "  номера через запятую (1,3,5), диапазон 2-4, all – всё, пусто – отмена",
        ));
        for line in lines {
            self.say(&line);
        }
        let raw = self.ask(prompt).unwrap_or_default();
        parse_selection(&raw, items.len())
            .into_iter()
            .filter_map(|index| items.get(index).cloned())
            .collect()
    }

    fn apply_edits(&mut self, paths: &AppPaths, edits: &Edits) -> (bool, String) {
        let settings = Settings::load(&paths.settings());
        sync::apply_edits(paths, &settings, edits)
    }

    fn append_log(&mut self, paths: &AppPaths, lines: &[String]) -> (bool, String) {
        append_log(paths, lines)
    }

    fn run_probe(
        &mut self,
        paths: &AppPaths,
        base: &str,
        key: &str,
        live: &[String],
        budget: Option<i64>,
    ) -> (Option<Vec<Row>>, bool) {
        commands::run_probe_cycle(paths, base, key, live, budget, false, true)
    }

    fn hide_weak(&mut self, paths: &AppPaths, cfg_models: &[String]) -> (bool, usize)
    where
        Self: Sized,
    {
        let metrics_data = self.load_metrics(paths);
        let cell = RefCell::new(self);
        let ask = |prompt: &str| cell.borrow_mut().ask(prompt);
        commands::hide_weak_models(
            paths,
            cfg_models,
            Some(&metrics_data),
            true,
            false,
            false,
            Some(&ask),
        )
    }

    fn load_history(&mut self, paths: &AppPaths, model_id: &str, limit: usize) -> Vec<Value> {
        metrics::load_history(
            &paths.metrics_history(),
            &paths.metrics_log(),
            Some(model_id),
            Some(limit),
        )
    }

    fn config_check(&mut self, paths: &AppPaths) -> Vec<String> {
        config::config_check(&paths.config, &paths.state())
    }

    fn diff_backup(&mut self, paths: &AppPaths) -> String {
        diff_with_last_backup(paths)
    }

    fn set_tag(&mut self, paths: &AppPaths, model_id: &str, tag: &str) {
        set_tag(paths, model_id, tag);
    }

    fn schedule_status(&mut self) -> (bool, String) {
        schedule::status(None)
    }

    fn schedule_install(&mut self) -> (bool, String) {
        schedule::install(schedule::DEFAULT_EVERY, schedule::DEFAULT_PROBE, None)
    }

    fn settings_summary(&mut self, paths: &AppPaths) -> Vec<String> {
        Settings::load(&paths.settings()).summary_lines()
    }

    fn debug_dir(&mut self) -> String {
        debug::paths_map().dir.display().to_string()
    }

    fn debug_tail(&mut self, limit: usize) -> Vec<String> {
        debug::tail(limit)
    }

    fn test_notify(&mut self) -> NotifyReport {
        alerts::test_notify(None)
    }

    fn notify_hint(&mut self) -> String {
        alerts::notify_hint(None).to_string()
    }

    fn check_update(&mut self, paths: &AppPaths) -> Result<Option<String>, String> {
        Ok(update::check_cached(
            paths,
            None,
            Duration::from_secs(update::CHECK_TIMEOUT_SECS),
        ))
    }
}

/// Хост по умолчанию: настоящая консоль, конфиг и модули.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemHost;

impl Host for SystemHost {}

fn draw<H: Host>(
    host: &mut H,
    paths: &AppPaths,
    paint: &Paint,
    base: &str,
    state: &State,
    full: bool,
) {
    host.clear_screen();
    let metrics = host.load_metrics(paths);
    let text = if full {
        render::render_home(
            paint,
            paths,
            &state.cfg_models,
            &state.live,
            &state.new,
            &state.gone,
            &metrics,
            state.prev_date.as_deref(),
            &state.appeared,
            &state.disappeared,
            base,
            VERSION,
            state.source_meta.as_ref(),
        )
    } else {
        render::render_compact(
            paint,
            &state.cfg_models,
            &state.live,
            &state.new,
            &state.gone,
            &metrics,
            VERSION,
            state.source_meta.as_ref(),
            state.prev_date.as_deref(),
            &state.appeared,
            &state.disappeared,
        )
    };
    host.write_frame(&text);
}

/// Пересчитать новые и пропавшие модели после правки конфига.
fn reload_config<H: Host>(host: &mut H, paths: &AppPaths, state: &mut State) {
    state.cfg_models = host.load_cfg_models(paths);
    state.new = state
        .live
        .iter()
        .filter(|mid| !state.cfg_models.contains(mid))
        .cloned()
        .collect();
    state.gone = state
        .cfg_models
        .iter()
        .filter(|mid| !state.live.contains(mid))
        .cloned()
        .collect();
}

fn status_names(rows: Option<&Vec<Row>>, status: &str) -> Vec<String> {
    rows.map(|rows| {
        rows.iter()
            .filter(|row| row.1 == status)
            .map(|row| row.0.clone())
            .collect()
    })
    .unwrap_or_default()
}

/// Показать компактный экран и обрабатывать выбор до выхода.
///
/// `refresh` - необязательный колбэк обновления каталога: `None` печатает
/// предупреждение, `Err` логируется и показывается красным, `Ok` обновляет
/// состояние экрана и счётчики моделей.
pub fn run<H: Host>(
    host: &mut H,
    paths: &AppPaths,
    paint: &Paint,
    args: RunArgs,
    mut refresh: Option<&mut dyn FnMut() -> Result<RefreshState, String>>,
) {
    let RunArgs {
        base,
        key,
        live,
        new,
        gone,
        prev_date,
        appeared,
        disappeared,
        cfg_models,
        probe_budget,
        source_meta,
    } = args;
    let mut state = State {
        live,
        new,
        gone,
        cfg_models,
        prev_date,
        appeared,
        disappeared,
        source_meta,
        last_results: None,
    };

    draw(host, paths, paint, &base, &state, false);
    'menu: loop {
        let items = menu_items(&state.new, &state.gone);
        let menu_text = render::render_menu(paint, &items, None);
        host.write_frame(&menu_text);
        let answer = host.ask(&cyan(paint, "  выбор: "));
        let Some(answer) = answer else {
            break 'menu;
        };
        let choice = answer.trim().to_lowercase();
        match choice.as_str() {
            "q" => break 'menu,

            "o" => match refresh.as_mut() {
                None => host.say(&paint.yellow("  обновление каталога недоступно")),
                Some(func) => match func() {
                    Err(error) => {
                        let text = error.to_string();
                        debug::error("catalog", "обновить каталог", &[("error", &text)]);
                        let message = format!("  каталог недоступен: {text}");
                        host.say(&paint.red(&message));
                    }
                    Ok(updated) => {
                        let live_len = updated.live.len();
                        let new_len = updated.new.len();
                        let gone_len = updated.gone.len();
                        state.live = updated.live;
                        state.new = updated.new;
                        state.gone = updated.gone;
                        state.cfg_models = updated.cfg_models;
                        state.prev_date = updated.prev_date;
                        state.appeared = updated.appeared;
                        state.disappeared = updated.disappeared;
                        state.source_meta = updated.source_meta;
                        let message = format!(
                            "  каталог обновлён: {live_len} моделей, новых {new_len}, лишних {gone_len}"
                        );
                        host.say(&paint.green(&message));
                    }
                },
            },

            "1" if !state.new.is_empty() => {
                let picked = host.pick_multi(&state.new, FZF_HEADER, "добавить> ");
                if !picked.is_empty() {
                    let count = picked.len();
                    let edits = Edits {
                        adds: picked,
                        note_date: host.current_date(),
                        ..Edits::default()
                    };
                    let (ok, message) = host.apply_edits(paths, &edits);
                    if ok {
                        let text = format!("добавлено {count}, бэкап: {message}");
                        host.say(&paint.green(&text));
                        reload_config(host, paths, &mut state);
                    } else {
                        host.say(&paint.red(&message));
                    }
                }
            }

            "2" if !state.gone.is_empty() => {
                let picked = host.pick_multi(&state.gone, FZF_HEADER, "убрать> ");
                if !picked.is_empty() {
                    let text = format!(
                        "  действие: {} закомментировать · {} удалить · Enter отмена",
                        paint.bold("c"),
                        paint.bold("d")
                    );
                    host.say(&text);
                    let answer = host.ask(&cyan(paint, "  выбор: "));
                    let Some(answer) = answer else {
                        break 'menu;
                    };
                    let act = answer.trim().to_lowercase();
                    if act == "c" || act == "d" {
                        let count = picked.len();
                        let edits = Edits {
                            comment_out: if act == "c" { picked.clone() } else { Vec::new() },
                            deletes: if act == "d" { picked } else { Vec::new() },
                            note_date: host.current_date(),
                            ..Edits::default()
                        };
                        let (ok, message) = host.apply_edits(paths, &edits);
                        if ok {
                            let verb = if act == "c" {
                                "закомментировано"
                            } else {
                                "удалено"
                            };
                            let text = format!("{verb} {count}, бэкап: {message}");
                            host.say(&paint.green(&text));
                            reload_config(host, paths, &mut state);
                        } else {
                            host.say(&paint.red(&message));
                        }
                    }
                }
            }

            "3" => {
                if key.is_empty() {
                    host.say(&paint.yellow(
                        "  для проб нужен apiKey: каталог из IDE-кеша доступен и без него",
                    ));
                } else {
                    let (results, _throttled) =
                        host.run_probe(paths, &base, &key, &state.live, probe_budget);
                    match results {
                        Some(rows) if !rows.is_empty() => {
                            let metrics = host.load_metrics(paths);
                            let text = render::render_test_table(paint, &rows, &metrics);
                            host.write_frame(&text);
                            state.last_results = Some(rows);
                        }
                        Some(_) => {
                            host.say(&paint.yellow("  нет результатов для таблицы"));
                        }
                        None => {}
                    }
                }
            }

            "4"
                if state.last_results.is_some()
                    || !state.new.is_empty()
                    || !state.gone.is_empty() =>
            {
                let mut lines: Vec<String> = Vec::new();
                let rows = state.last_results.as_ref();
                let oks = status_names(rows, "OK");
                let errs = status_names(rows, "ERR");
                let nos = status_names(rows, "NO");
                if !oks.is_empty() {
                    lines.push(format!("OK ({}): {}", oks.len(), oks.join(", ")));
                }
                if !errs.is_empty() {
                    lines.push(format!("ERR ({}): {}", errs.len(), errs.join(", ")));
                }
                if !nos.is_empty() {
                    lines.push(format!(
                        "без ответа ({}): {}",
                        nos.len(),
                        nos.join(", ")
                    ));
                }
                if !state.new.is_empty() {
                    lines.push(format!("появились в каталоге: {}", state.new.join(", ")));
                }
                if !state.gone.is_empty() {
                    lines.push(format!("пропали из каталога: {}", state.gone.join(", ")));
                }
                let (ok, message) = host.append_log(paths, &lines);
                if ok {
                    let text = format!("сводка записана в конфиг, бэкап: {message}");
                    host.say(&paint.green(&text));
                } else {
                    host.say(&paint.red(&message));
                }
            }

            "h" => {
                let (ok, hidden) = host.hide_weak(paths, &state.cfg_models);
                if ok && hidden > 0 {
                    reload_config(host, paths, &mut state);
                }
            }

            "5" => {
                let metrics_data = host.load_metrics(paths);
                let stats = render::render_stats(paint, &metrics_data);
                host.write_frame(&stats);
                let top = render::render_top(paint, &metrics_data, 10, "ttft");
                host.write_frame(&top);
            }

            "6" => {
                let metrics_data = host.load_metrics(paths);
                let text = render::render_anomalies(paint, &metrics_data);
                host.write_frame(&text);
            }

            "7" => {
                let mid = host.ask(&cyan(paint, "  модель: "));
                if let Some(mid) = mid {
                    let mid = mid.trim();
                    if !mid.is_empty() {
                        let metrics_data = host.load_metrics(paths);
                        if metrics_data.contains_key(mid) {
                            let entries = host.load_history(paths, mid, 40);
                            let trend = render::render_trend(paint, mid, &entries, 40);
                            host.write_frame(&trend);
                            let info = render::render_info(paint, mid, &metrics_data);
                            host.write_frame(&info);
                        } else {
                            let text = format!("  нет данных по модели {mid}");
                            host.say(&paint.yellow(&text));
                        }
                    }
                }
            }

            "c" => {
                for issue in host.config_check(paths) {
                    host.say(&format!("  {issue}"));
                }
            }

            "d" => {
                let text = host.diff_backup(paths);
                host.say(&text);
            }

            "t" => {
                let mid = host.ask(&cyan(paint, "  модель: "));
                let Some(mid) = mid else {
                    break 'menu;
                };
                let tag = host.ask(&cyan(paint, "  тег (пусто - снять): "));
                if let Some(tag) = tag {
                    let mid = mid.trim();
                    let tag = tag.trim();
                    host.set_tag(paths, mid, tag);
                    let text = format!("  тег '{tag}' установлен для {mid}");
                    host.say(&paint.green(&text));
                }
            }

            "f" => {
                let tag = host.ask(&cyan(paint, "  тег: "));
                if let Some(tag) = tag {
                    let tag = tag.trim();
                    let tag_opt = if tag.is_empty() { None } else { Some(tag) };
                    let metrics_data = host.load_metrics(paths);
                    let tags = host.load_tags(paths);
                    let text = render::render_filtered(
                        paint,
                        &state.live,
                        tag_opt,
                        &metrics_data,
                        &tags,
                    );
                    host.write_frame(&text);
                }
            }

            "r" => {
                draw(host, paths, paint, &base, &state, true);
            }

            "a" => {
                let (installed, message) = host.schedule_status();
                if installed {
                    host.say(&paint.green(&format!("  {message}")));
                } else {
                    host.say(&paint.yellow(&format!("  {message}")));
                    let answer =
                        host.ask(&cyan(paint, "  включить проверку раз в 5 минут? [y/N]: "));
                    let confirmed = answer
                        .map(|value| value.trim().to_lowercase())
                        .map(|value| matches!(value.as_str(), "y" | "д" | "yes"))
                        .unwrap_or(false);
                    if confirmed {
                        let (ok, message) = host.schedule_install();
                        if ok {
                            host.say(&paint.green(&format!("  {message}")));
                        } else {
                            host.say(&paint.red(&format!("  {message}")));
                        }
                    }
                }
            }

            "s" => {
                let lines = host.settings_summary(paths);
                host.say(&lines.join("\n"));
            }

            "x" => {
                let dir = host.debug_dir();
                host.say(&paint.dim(&format!("  {dir}")));
                let lines = host.debug_tail(30);
                if lines.is_empty() {
                    host.say(&paint.dim("  журнал пока пуст"));
                } else {
                    let text: Vec<String> =
                        lines.iter().map(|line| format!("  {line}")).collect();
                    host.say(&text.join("\n"));
                }
            }

            "n" => {
                let report = host.test_notify();
                if report.ok {
                    let text = format!("  уведомление показано: {}", report.detail);
                    host.say(&paint.green(&text));
                } else {
                    let text = format!("  уведомление НЕ показано: {}", report.detail);
                    host.say(&paint.red(&text));
                    let hint = host.notify_hint();
                    host.say(&format!("  что проверить: {hint}"));
                }
            }

            "u" => match host.check_update(paths) {
                Ok(Some(latest)) => {
                    let text = format!("  доступна v{latest} (у тебя v{VERSION})");
                    host.say(&paint.yellow(&text));
                }
                Ok(None) => {
                    host.say(&paint.green("  обновлений нет"));
                }
                Err(error) => {
                    let text = error.to_string();
                    debug::error("update", "проверка обновления", &[("error", &text)]);
                    let message = format!("  проверить не удалось: {text}");
                    host.say(&paint.yellow(&message));
                }
            },

            _ => {
                host.say(&paint.yellow("  нет такого пункта"));
            }
        }

        host.pause(paint);
        draw(host, paths, paint, &base, &state, false);
    }

    host.say(&paint.dim("  готово."));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::fs;

    struct FakeHost {
        answers: VecDeque<String>,
        prompts: Vec<String>,
        out: Vec<String>,
        frames: Vec<String>,
        pause_calls: usize,
        metrics: Metrics,
        cfg_models: Vec<String>,
        cfg_loads: usize,
        pick_reply: Vec<String>,
        pick_calls: Vec<(Vec<String>, String, String)>,
        applied: Vec<Edits>,
        apply_reply: (bool, String),
        append_calls: Vec<Vec<String>>,
        append_reply: (bool, String),
        probe_reply: Option<Vec<Row>>,
        probe_calls: usize,
        probe_budget: Option<i64>,
        hide_calls: Vec<(Vec<String>, Option<String>)>,
        hide_hidden: usize,
        tags_set: Vec<(String, String)>,
        history: Vec<Value>,
        config_issues: Vec<String>,
        diff_text: String,
        schedule_reply: (bool, String),
        schedule_install_reply: (bool, String),
        schedule_install_calls: usize,
        settings_lines: Vec<String>,
        debug_dir_text: String,
        debug_lines: Vec<String>,
        notify_ok: bool,
        notify_detail: String,
        update_result: Result<Option<String>, String>,
    }

    impl FakeHost {
        fn new(answers: &[&str]) -> Self {
            Self {
                answers: answers.iter().map(|item| item.to_string()).collect(),
                prompts: Vec::new(),
                out: Vec::new(),
                frames: Vec::new(),
                pause_calls: 0,
                metrics: Metrics::new(),
                cfg_models: Vec::new(),
                cfg_loads: 0,
                pick_reply: Vec::new(),
                pick_calls: Vec::new(),
                applied: Vec::new(),
                apply_reply: (true, "bak".to_string()),
                append_calls: Vec::new(),
                append_reply: (true, "bak".to_string()),
                probe_reply: Some(Vec::new()),
                probe_calls: 0,
                probe_budget: None,
                hide_calls: Vec::new(),
                hide_hidden: 0,
                tags_set: Vec::new(),
                history: Vec::new(),
                config_issues: Vec::new(),
                diff_text: String::new(),
                schedule_reply: (true, "автозапуск установлен".to_string()),
                schedule_install_reply: (true, "установлено".to_string()),
                schedule_install_calls: 0,
                settings_lines: Vec::new(),
                debug_dir_text: String::new(),
                debug_lines: Vec::new(),
                notify_ok: true,
                notify_detail: "тост показан".to_string(),
                update_result: Ok(None),
            }
        }

        fn output(&self) -> String {
            self.out.join("\n")
        }
    }

    impl Host for FakeHost {
        fn ask(&mut self, prompt: &str) -> Option<String> {
            self.prompts.push(prompt.to_string());
            self.answers.pop_front()
        }

        fn say(&mut self, text: &str) {
            self.out.push(text.to_string());
        }

        fn write_frame(&mut self, text: &str) {
            self.frames.push(text.to_string());
        }

        fn clear_screen(&mut self) {}

        fn pause(&mut self, _paint: &Paint) {
            self.pause_calls += 1;
        }

        fn load_metrics(&mut self, _paths: &AppPaths) -> Metrics {
            self.metrics.clone()
        }

        fn load_cfg_models(&mut self, _paths: &AppPaths) -> Vec<String> {
            self.cfg_loads += 1;
            self.cfg_models.clone()
        }

        fn current_date(&mut self) -> String {
            "01.01.2026".to_string()
        }

        fn now_stamp(&mut self) -> String {
            "01.01.2026 12:00".to_string()
        }

        fn pick_multi(&mut self, items: &[String], header: &str, prompt: &str) -> Vec<String> {
            self.pick_calls.push((
                items.to_vec(),
                header.to_string(),
                prompt.to_string(),
            ));
            self.pick_reply.clone()
        }

        fn apply_edits(&mut self, _paths: &AppPaths, edits: &Edits) -> (bool, String) {
            self.applied.push(edits.clone());
            self.apply_reply.clone()
        }

        fn append_log(&mut self, _paths: &AppPaths, lines: &[String]) -> (bool, String) {
            self.append_calls.push(lines.to_vec());
            self.append_reply.clone()
        }

        fn run_probe(
            &mut self,
            _paths: &AppPaths,
            _base: &str,
            _key: &str,
            _live: &[String],
            budget: Option<i64>,
        ) -> (Option<Vec<Row>>, bool) {
            self.probe_calls += 1;
            self.probe_budget = budget;
            (self.probe_reply.clone(), false)
        }

        fn hide_weak(&mut self, _paths: &AppPaths, cfg_models: &[String]) -> (bool, usize) {
            let answer = self.ask("  закомментировать? [y/N]: ");
            self.hide_calls.push((cfg_models.to_vec(), answer.clone()));
            if answer.as_deref() == Some("y") {
                (true, self.hide_hidden)
            } else {
                (true, 0)
            }
        }

        fn load_history(&mut self, _paths: &AppPaths, _model_id: &str, _limit: usize) -> Vec<Value> {
            self.history.clone()
        }

        fn config_check(&mut self, _paths: &AppPaths) -> Vec<String> {
            self.config_issues.clone()
        }

        fn diff_backup(&mut self, _paths: &AppPaths) -> String {
            self.diff_text.clone()
        }

        fn set_tag(&mut self, _paths: &AppPaths, model_id: &str, tag: &str) {
            self.tags_set.push((model_id.to_string(), tag.to_string()));
        }

        fn schedule_status(&mut self) -> (bool, String) {
            self.schedule_reply.clone()
        }

        fn schedule_install(&mut self) -> (bool, String) {
            self.schedule_install_calls += 1;
            self.schedule_install_reply.clone()
        }

        fn settings_summary(&mut self, _paths: &AppPaths) -> Vec<String> {
            self.settings_lines.clone()
        }

        fn debug_dir(&mut self) -> String {
            self.debug_dir_text.clone()
        }

        fn debug_tail(&mut self, limit: usize) -> Vec<String> {
            self.debug_lines.iter().take(limit).cloned().collect()
        }

        fn test_notify(&mut self) -> NotifyReport {
            NotifyReport {
                ok: self.notify_ok,
                channel: "test".to_string(),
                detail: self.notify_detail.clone(),
            }
        }

        fn notify_hint(&mut self) -> String {
            "подсказка".to_string()
        }

        fn check_update(&mut self, _paths: &AppPaths) -> Result<Option<String>, String> {
            self.update_result.clone()
        }
    }

    fn temp_paths() -> (tempfile::TempDir, AppPaths) {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tmp.path().join("cache");
        fs::create_dir_all(&cache).unwrap();
        let config = tmp.path().join("opencode.json");
        (tmp, AppPaths::new(config, cache))
    }

    fn base_args() -> RunArgs {
        RunArgs {
            base: "https://gw/v1".to_string(),
            key: "k".to_string(),
            live: vec!["alpha".to_string(), "delta".to_string()],
            new: Vec::new(),
            gone: Vec::new(),
            prev_date: None,
            appeared: Vec::new(),
            disappeared: Vec::new(),
            cfg_models: vec!["alpha".to_string(), "delta".to_string()],
            probe_budget: Some(1),
            source_meta: None,
        }
    }

    fn plain() -> Paint {
        Paint::new(false)
    }

    #[test]
    fn menu_items_hide_and_conditional_entries() {
        let items = menu_items(&[], &[]);
        let map: BTreeMap<String, String> = items
            .iter()
            .map(|(_, key, label)| (key.clone(), label.clone()))
            .collect();
        assert_eq!(map.get("h").map(String::as_str), Some("спрятать слабые"));
        assert_eq!(map.get("q").map(String::as_str), Some("выход"));
        assert!(!map.contains_key("1"));
        assert!(!map.contains_key("2"));
        assert_eq!(items.len(), 18);

        let new = vec!["gamma".to_string()];
        let gone = vec!["alpha".to_string()];
        let items = menu_items(&new, &gone);
        assert_eq!(
            items[0],
            (
                "Каталог".to_string(),
                "1".to_string(),
                "добавить (1)".to_string()
            )
        );
        assert_eq!(
            items[1],
            (
                "Каталог".to_string(),
                "2".to_string(),
                "убрать (1)".to_string()
            )
        );
        assert_eq!(items.len(), 20);
    }

    #[test]
    fn parse_selection_formats() {
        assert_eq!(parse_selection("1,3", 4), vec![0, 2]);
        assert_eq!(parse_selection("2-4", 5), vec![1, 2, 3]);
        assert_eq!(parse_selection("4-2", 5), vec![1, 2, 3]);
        assert_eq!(parse_selection("all", 3), vec![0, 1, 2]);
        assert_eq!(parse_selection("все", 2), vec![0, 1]);
        assert_eq!(parse_selection("*", 2), vec![0, 1]);
        assert!(parse_selection("", 3).is_empty());
        assert!(parse_selection("abc", 3).is_empty());
        assert!(parse_selection("0,9", 3).is_empty());
        assert_eq!(parse_selection("1,1,1-2", 3), vec![0, 1]);
    }

    #[test]
    fn h_asks_and_applies() {
        let (_tmp, paths) = temp_paths();
        let mut host = FakeHost::new(&["h", "y", "q"]);
        host.metrics = Metrics::new();
        host.cfg_models = vec!["alpha".to_string(), "delta".to_string()];
        host.hide_hidden = 2;
        let mut args = base_args();
        args.live = vec![
            "alpha".to_string(),
            "beta".to_string(),
            "gamma".to_string(),
            "delta".to_string(),
        ];
        args.cfg_models = args.live.clone();
        let live = args.live.clone();
        run(&mut host, &paths, &plain(), args, None);
        assert_eq!(host.hide_calls.len(), 1);
        assert_eq!(host.hide_calls[0].0, live);
        assert_eq!(host.hide_calls[0].1.as_deref(), Some("y"));
        assert!(host
            .prompts
            .iter()
            .any(|prompt| prompt.contains("закомментировать")));
        // После правки конфиг перечитан: beta и gamma стали новыми.
        assert_eq!(host.cfg_loads, 1);
        assert!(host.output().contains("готово"));
    }

    #[test]
    fn h_cancel_does_not_reload_config() {
        let (_tmp, paths) = temp_paths();
        let mut host = FakeHost::new(&["h", "n", "q"]);
        host.hide_hidden = 2;
        let args = base_args();
        let live = args.live.clone();
        run(&mut host, &paths, &plain(), args, None);
        assert_eq!(host.hide_calls.len(), 1);
        assert_eq!(host.hide_calls[0].0, live);
        assert_eq!(host.hide_calls[0].1.as_deref(), Some("n"));
        assert_eq!(host.cfg_loads, 0);
    }

    #[test]
    fn log_choice_starts_with_fresh_lines() {
        let (_tmp, paths) = temp_paths();
        let mut host = FakeHost::new(&["4", "q"]);
        let mut args = base_args();
        args.new = vec!["gamma".to_string()];
        run(&mut host, &paths, &plain(), args, None);
        assert_eq!(host.append_calls.len(), 1);
        assert_eq!(host.append_calls[0][0], "появились в каталоге: gamma");
        assert!(host
            .output()
            .contains("сводка записана в конфиг, бэкап: bak"));
    }

    #[test]
    fn unknown_choice_prints_hint_and_pauses() {
        let (_tmp, paths) = temp_paths();
        let mut host = FakeHost::new(&["z", "q"]);
        run(&mut host, &paths, &plain(), base_args(), None);
        assert!(host.output().contains("нет такого пункта"));
        assert_eq!(host.pause_calls, 1);
    }

    #[test]
    fn refresh_none_ok_and_error() {
        let (_tmp, paths) = temp_paths();
        let mut host = FakeHost::new(&["o", "q"]);
        run(&mut host, &paths, &plain(), base_args(), None);
        assert!(host.output().contains("обновление каталога недоступно"));

        let mut host = FakeHost::new(&["o", "q"]);
        let mut called = 0;
        let mut refresh = || {
            called += 1;
            Ok(RefreshState {
                live: vec!["a".to_string(), "b".to_string(), "c".to_string()],
                new: vec!["b".to_string()],
                gone: vec!["z".to_string()],
                cfg_models: vec!["a".to_string(), "c".to_string()],
                prev_date: Some("01.01.2026".to_string()),
                appeared: vec!["b".to_string()],
                disappeared: vec![],
                source_meta: None,
            })
        };
        run(
            &mut host,
            &paths,
            &plain(),
            base_args(),
            Some(&mut refresh),
        );
        assert_eq!(called, 1);
        assert!(host
            .output()
            .contains("каталог обновлён: 3 моделей, новых 1, лишних 1"));
        let last_menu = host
            .frames
            .iter()
            .rev()
            .find(|frame| frame.contains("добавить (1)"))
            .cloned()
            .unwrap_or_default();
        assert!(last_menu.contains("1 добавить (1)"));
        assert!(last_menu.contains("2 убрать (1)"));

        let mut host = FakeHost::new(&["o", "q"]);
        let mut refresh = || Err("boom".to_string());
        run(
            &mut host,
            &paths,
            &plain(),
            base_args(),
            Some(&mut refresh),
        );
        assert!(host.output().contains("каталог недоступен: boom"));
    }

    fn sample_rows() -> Vec<Row> {
        vec![
            (
                "alpha".to_string(),
                "OK".to_string(),
                Some(0.5),
                Some(0.2),
                Some(1.0),
                5,
                String::new(),
                String::new(),
            ),
            (
                "beta".to_string(),
                "ERR".to_string(),
                None,
                None,
                None,
                0,
                String::new(),
                "timeout".to_string(),
            ),
            (
                "gamma".to_string(),
                "NO".to_string(),
                None,
                None,
                None,
                0,
                String::new(),
                "пусто".to_string(),
            ),
        ]
    }

    #[test]
    fn probe_then_log_summarizes_results() {
        let (_tmp, paths) = temp_paths();
        let mut host = FakeHost::new(&["3", "4", "q"]);
        host.probe_reply = Some(sample_rows());
        run(&mut host, &paths, &plain(), base_args(), None);
        assert_eq!(host.probe_calls, 1);
        assert_eq!(host.probe_budget, Some(1));
        assert!(host
            .frames
            .iter()
            .any(|frame| frame.contains("ТЕСТ ДОСТУПНОСТИ")));
        assert_eq!(host.append_calls.len(), 1);
        let lines = &host.append_calls[0];
        assert_eq!(lines[0], "OK (1): alpha");
        assert_eq!(lines[1], "ERR (1): beta");
        assert_eq!(lines[2], "без ответа (1): gamma");
    }

    #[test]
    fn probe_without_key_explains_itself() {
        let (_tmp, paths) = temp_paths();
        let mut host = FakeHost::new(&["3", "q"]);
        let mut args = base_args();
        args.key = String::new();
        run(&mut host, &paths, &plain(), args, None);
        assert_eq!(host.probe_calls, 0);
        assert!(host.output().contains("для проб нужен apiKey"));
    }

    #[test]
    fn add_action_calls_apply_edits_with_today() {
        let (_tmp, paths) = temp_paths();
        let mut host = FakeHost::new(&["1", "q"]);
        host.pick_reply = vec!["gamma".to_string()];
        host.cfg_models = vec!["gamma".to_string()];
        let mut args = base_args();
        args.new = vec!["gamma".to_string()];
        run(&mut host, &paths, &plain(), args, None);
        assert_eq!(host.pick_calls.len(), 1);
        assert_eq!(host.pick_calls[0].2, "добавить> ");
        assert_eq!(host.applied.len(), 1);
        assert_eq!(host.applied[0].adds, vec!["gamma".to_string()]);
        assert_eq!(host.applied[0].note_date, "01.01.2026");
        assert!(host.applied[0].comment_out.is_empty());
        assert!(host.output().contains("добавлено 1, бэкап: bak"));
        assert_eq!(host.cfg_loads, 1);
    }

    #[test]
    fn remove_action_comments_picked_models() {
        let (_tmp, paths) = temp_paths();
        let mut host = FakeHost::new(&["2", "c", "q"]);
        host.pick_reply = vec!["alpha".to_string()];
        let mut args = base_args();
        args.gone = vec!["alpha".to_string()];
        run(&mut host, &paths, &plain(), args, None);
        assert_eq!(host.pick_calls[0].2, "убрать> ");
        assert!(host.output().contains("действие: c закомментировать"));
        assert_eq!(host.applied.len(), 1);
        assert_eq!(host.applied[0].comment_out, vec!["alpha".to_string()]);
        assert!(host.applied[0].deletes.is_empty());
        assert!(host.output().contains("закомментировано 1, бэкап: bak"));
    }

    #[test]
    fn tag_action_prompts_model_and_tag() {
        let (_tmp, paths) = temp_paths();
        let mut host = FakeHost::new(&["t", " model-x ", " fast ", "q"]);
        run(&mut host, &paths, &plain(), base_args(), None);
        assert_eq!(
            host.tags_set,
            vec![("model-x".to_string(), "fast".to_string())]
        );
        assert!(host
            .output()
            .contains("тег 'fast' установлен для model-x"));
    }

    #[test]
    fn metrics_trend_and_tools_use_injected_host() {
        let (_tmp, paths) = temp_paths();
        let mut host = FakeHost::new(&["5", "6", "c", "d", "s", "x", "n", "u", "q"]);
        let mut metrics_data = Metrics::new();
        metrics_data.insert(
            "alpha".to_string(),
            vec![serde_json::json!({
                "ts": "2026-01-01 10:00",
                "status": "OK",
                "ttft": 1.0,
                "total_time": 1.0,
                "tokens": 3,
                "tps": 3.0
            })],
        );
        host.metrics = metrics_data;
        host.config_issues = vec!["✅ Конфиг в порядке".to_string()];
        host.diff_text = "--- backup/x\n+++ current/y".to_string();
        host.settings_lines = vec!["  backups_days = 30".to_string()];
        host.debug_dir_text = "/tmp/debug".to_string();
        host.debug_lines = vec!["event".to_string()];
        host.update_result = Ok(Some("2.0.0".to_string()));
        run(&mut host, &paths, &plain(), base_args(), None);
        let output = host.output();
        assert!(output.contains("  ✅ Конфиг в порядке"));
        assert!(output.contains("--- backup/x"));
        assert!(output.contains("  backups_days = 30"));
        assert!(output.contains("  /tmp/debug"));
        assert!(output.contains("  event"));
        assert!(output.contains("  уведомление показано: тост показан"));
        assert!(output.contains(&format!("доступна v2.0.0 (у тебя v{VERSION})")));
        assert!(host.frames.iter().any(|frame| frame.contains("СТАТИСТИКА")));
        assert!(host.frames.iter().any(|frame| frame.contains("АНОМАЛИИ") || frame.contains("аномалий")));
    }

    #[test]
    fn append_log_and_diff_helpers_edit_real_config() {
        let (_tmp, paths) = temp_paths();
        let raw = r#"{
  "providers": {
    "reformboss": {
      "models": {
        "alpha": { "name": "Alpha" }
      }
    }
  }
}"#;
        fs::write(&paths.config, raw).unwrap();
        let (ok, message) = append_log(
            &paths,
            &["появились в каталоге: beta".to_string()],
        );
        assert!(ok, "{message}");
        let updated = fs::read_to_string(&paths.config).unwrap();
        assert!(updated.contains("// появились в каталоге: beta"));
        assert!(utils::parse_ok(&updated));
        // strip_jsonc убирает комментарии, поэтому изменение в diff вносим
        // новой моделью: так проверяется и сам diff, и заголовки бэкапа.
        let changed = updated.replace(
            "\"alpha\": { \"name\": \"Alpha\" }",
            "\"alpha\": { \"name\": \"Alpha\" },\n        \"beta\": { \"name\": \"Beta\" }",
        );
        fs::write(&paths.config, changed).unwrap();
        let diff = diff_with_last_backup(&paths);
        assert!(diff.contains("--- backup/"), "{diff}");
        assert!(diff.contains("+++ current/opencode.json"), "{diff}");
        assert!(diff.contains("@@ -"), "{diff}");
        assert!(diff.contains("+        \"beta\": { \"name\": \"Beta\" }"), "{diff}");
    }
}
