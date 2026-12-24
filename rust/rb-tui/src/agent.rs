//! Фоновый агент: каталог, правки конфига, пробы и журнал `agent.log`.
//!
//! Порт `rb_tui/agent.py`. Пути передаются явно через [`AppPaths`], поэтому
//! тесты не трогают домашний кеш и не зависят от глобальных переменных.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Seek, Write};
use std::path::Path;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::Local;

use crate::api;
use crate::app::AppPaths;
use crate::catalog::{self, Catalog, CatalogMeta};
use crate::commands;
use crate::config;
use crate::debug;
use crate::probe::{self, Row};
use crate::redact;
use crate::status::{self, StatusReport};
use crate::sync;

pub const DEFAULT_EVERY: u64 = 300;
pub const DEFAULT_PROBE: i64 = 1;
pub const MAX_LOG_BYTES: u64 = 1024 * 1024;
pub const KEEP_LOG_LINES: usize = 800;

fn now_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs_f64())
        .unwrap_or(0.0)
}

fn read_lines_lossy(path: &Path) -> io::Result<Vec<String>> {
    let bytes = fs::read(path)?;
    let text = String::from_utf8_lossy(&bytes);
    Ok(text
        .split_inclusive('\n')
        .map(str::to_string)
        .collect::<Vec<_>>())
}

/// Обрезать `agent.log` до последних [`KEEP_LOG_LINES`] строк, если он вырос.
pub fn rotate_log(paths: &AppPaths) {
    let log_path = paths.agent_log();
    let result = (|| -> io::Result<()> {
        if fs::metadata(&log_path)?.len() <= MAX_LOG_BYTES {
            return Ok(());
        }
        let lines = read_lines_lossy(&log_path)?;
        let start = lines.len().saturating_sub(KEEP_LOG_LINES);
        let tail: String = lines[start..].concat();
        fs::write(&log_path, tail)
    })();
    if let Err(error) = result {
        let message = error.to_string();
        debug::warn(
            "agent",
            "ротация agent.log не удалась",
            &[("error", &message)],
        );
    }
}

/// Последние N строк `agent.log`: этим пользуется `rb-tui agent log`.
pub fn tail(paths: &AppPaths, limit: usize) -> Vec<String> {
    let log_path = paths.agent_log();
    match read_lines_lossy(&log_path) {
        Ok(lines) => {
            let limit = limit.max(1);
            let start = lines.len().saturating_sub(limit);
            lines[start..].to_vec()
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => {
            let message = error.to_string();
            debug::warn(
                "agent",
                "agent.log не читается",
                &[("error", &message)],
            );
            Vec::new()
        }
    }
}

/// Одна строка в `agent.log` и событие в папке отладки.
pub fn log_line(paths: &AppPaths, message: &str, echo: bool) -> String {
    let text = redact::sanitize(message);
    let line = format!("{} {text}", Local::now().format("%Y-%m-%d %H:%M:%S"));
    let result = (|| -> io::Result<()> {
        paths.ensure_cache()?;
        rotate_log(paths);
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(paths.agent_log())?;
        file.write_all(format!("{line}\n").as_bytes())
    })();
    if let Err(error) = result {
        let message = error.to_string();
        debug::warn(
            "agent",
            "строка не легла в agent.log",
            &[("error", &message)],
        );
    }
    debug::event("agent", &text, &[]);
    if echo {
        println!("{line}");
    }
    line
}

/// Замок одного агента: файл держится открытым, пока жив [`AgentLock`].
pub struct AgentLock {
    _file: File,
}

/// Не дать запустить второй агент: при входе и вручную одновременно.
///
/// Возвращает замок или `None`, если агент уже работает.
pub fn acquire_lock(paths: &AppPaths) -> Option<AgentLock> {
    if paths.ensure_cache().is_err() {
        return None;
    }
    let path = paths.agent_lock();
    let mut file = open_locked(&path)?;
    if file.set_len(0).is_err() {
        return Some(AgentLock { _file: file });
    }
    let _ = file
        .seek(io::SeekFrom::Start(0))
        .and_then(|_| file.write_all(std::process::id().to_string().as_bytes()))
        .and_then(|_| file.flush());
    Some(AgentLock { _file: file })
}

#[cfg(windows)]
fn open_locked(path: &Path) -> Option<File> {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;

    #[repr(C)]
    struct Overlapped {
        internal: usize,
        internal_high: usize,
        offset: u32,
        offset_high: u32,
        event: *mut c_void,
    }

    #[link(name = "kernel32")]
    extern "system" {
        #[link_name = "LockFileEx"]
        fn lock_file_ex(
            handle: *mut c_void,
            flags: u32,
            reserved: u32,
            bytes_low: u32,
            bytes_high: u32,
            overlapped: *mut Overlapped,
        ) -> i32;
    }
    const LOCKFILE_FAIL_IMMEDIATELY: u32 = 0x0000_0001;
    const LOCKFILE_EXCLUSIVE_LOCK: u32 = 0x0000_0002;

    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .open(path)
        .ok()?;
    let mut overlapped = Overlapped {
        internal: 0,
        internal_high: 0,
        offset: 0,
        offset_high: 0,
        event: std::ptr::null_mut(),
    };
    // SAFETY: handle открытого File валиден; OVERLAPPED живёт до возврата
    // вызова и не требует события для синхронной блокировки байта.
    let ok = unsafe {
        lock_file_ex(
            file.as_raw_handle(),
            LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
            0,
            1,
            0,
            &mut overlapped,
        )
    };
    if ok == 0 {
        return None;
    }
    Some(file)
}

#[cfg(unix)]
fn open_locked(path: &Path) -> Option<File> {
    use std::os::unix::io::AsRawFd;

    extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }
    const LOCK_EX: i32 = 2;
    const LOCK_NB: i32 = 4;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .open(path)
        .ok()?;
    // SAFETY: fd принадлежит открытому File и живёт дольше вызова.
    if unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) } != 0 {
        return None;
    }
    Some(file)
}

#[cfg(not(any(windows, unix)))]
fn open_locked(path: &Path) -> Option<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(path)
        .ok()
}

fn load_config(paths: &AppPaths) -> Result<config::ConfigData, String> {
    match config::load_config(&paths.config) {
        Ok(data) => Ok(data),
        Err(error) => {
            let message = error.to_string();
            debug::error(
                "agent",
                "конфиг не читается, пробую бэкап",
                &[("error", &message)],
            );
            let (ok, _msg) = sync::auto_rollback(paths);
            if !ok {
                return Err(message);
            }
            config::load_config(&paths.config).map_err(|error| error.to_string())
        }
    }
}

/// Конфиг, baseURL и ключ; битый конфиг сначала откатываем из бэкапа.
pub fn load(paths: &AppPaths) -> Result<(String, Option<String>, Vec<String>), String> {
    let data = load_config(paths)?;
    let (base, key) = api::base_and_key(&data.settings, &paths.cache);
    Ok((base, key, data.models))
}

/// Строки о странных ответах: пустые reasoning-only и ошибки апстрима.
///
/// Если страница статуса считает модель живой, а проба говорит обратное,
/// это отдельно отмечается: статус врёт или модель сломана.
pub fn weird_notes(results: &[Row], report: Option<&StatusReport>) -> Vec<String> {
    let mut notes = Vec::new();
    for row in results {
        let (mid, status_text, _ttft, _tts, _total, _tokens, _fp, msg) = row;
        let reason = probe::weird_reason(status_text, msg);
        if reason.is_empty() {
            continue;
        }
        let mut note = format!("{mid}: {reason}");
        let up = report
            .and_then(|report| report.models.get(mid))
            .map(status::is_up)
            .unwrap_or(false);
        if up {
            note.push_str(" (а статус пишет, что жива)");
        }
        notes.push(note);
    }
    notes
}

/// Краткая строка о результатах проб для журнала агента.
pub fn probe_summary(results: &[Row]) -> Option<String> {
    if results.is_empty() {
        return None;
    }
    let ok = results
        .iter()
        .filter(|row| row.1 == "OK")
        .count();
    let mut parts = vec![format!("проба {ok}/{}", results.len())];
    for (mid, status_text, ttft, _tts, _total, _tokens, _fp, msg) in results {
        let mut detail = format!("{mid}={status_text}");
        if let Some(ttft) = ttft {
            detail.push_str(&format!(" {ttft:.2}s"));
        }
        if status_text != "OK" && !msg.is_empty() {
            let clipped: String = msg.chars().take(80).collect();
            detail.push_str(&format!(" ({clipped})"));
        }
        parts.push(detail);
    }
    Some(parts.join(", "))
}

fn one_cycle_inner(
    paths: &AppPaths,
    base: &str,
    key: Option<&str>,
    cfg_models: &[String],
    probe_budget: i64,
    source: Option<&str>,
    status_enabled: bool,
    fetch: impl FnOnce(&str, &str, Option<&str>, Option<&Path>) -> Result<Catalog, String>,
    sync_fn: impl FnOnce(
            &AppPaths,
            &[String],
            &[String],
            &[String],
            Option<&CatalogMeta>,
        ) -> bool,
    run_probe: impl FnOnce(
            &AppPaths,
            &str,
            &str,
            &[String],
            Option<i64>,
            bool,
            bool,
        ) -> (Option<Vec<Row>>, bool, Vec<String>),
) -> (String, Option<Vec<Row>>) {
    let key = key.filter(|value| !value.is_empty());
    let source = source
        .filter(|value| !value.is_empty())
        .unwrap_or(if key.is_some() { "api" } else { "auto" });
    let catalog = match fetch(source, base, key, None) {
        Ok(catalog) => catalog,
        Err(err) => {
            debug::error(
                "agent",
                &format!("каталог недоступен: {err}"),
                &[("source", source)],
            );
            return (format!("каталог недоступен: {err}"), None);
        }
    };

    let live = catalog.models;
    let new: Vec<String> = live
        .iter()
        .filter(|mid| !cfg_models.contains(mid))
        .cloned()
        .collect();
    let gone: Vec<String> = cfg_models
        .iter()
        .filter(|mid| !live.contains(mid))
        .cloned()
        .collect();
    let meta = catalog.meta;

    // auto_sync сам решает, нужны ли правки; вызываем его всегда, иначе
    // фоновый агент никогда не чистит бэкапы и логи на спокойном каталоге.
    if !sync_fn(paths, &new, &gone, &live, Some(&meta)) {
        return ("конфиг не изменён: ошибка правки".to_string(), None);
    }

    let mut parts = vec![format!("каталог={}", live.len())];
    if !new.is_empty() {
        parts.push(format!("новых={}", new.len()));
    }
    if !gone.is_empty() {
        parts.push(format!("пропало={}", gone.len()));
    }

    let mut results = None;
    if let Some(key) = key.filter(|_| probe_budget > 0) {
        let (rows, _throttled, lines) = run_probe(
            paths,
            base,
            key,
            &live,
            Some(probe_budget),
            false,
            false,
        );
        for line in lines {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                log_line(paths, &format!("  {trimmed}"), false);
            }
        }
        if let Some(summary) = probe_summary(rows.as_deref().unwrap_or(&[])) {
            parts.push(summary);
        } else if matches!(rows, Some(ref rows) if rows.is_empty()) {
            parts.push("проба: нечего проверять".to_string());
        }
        results = rows;
    } else if key.is_none() {
        parts.push("без ключа: только каталог".to_string());
    }

    if status_enabled {
        let report = status::load(&paths.status_cache());
        let notes = weird_notes(results.as_deref().unwrap_or(&[]), report.as_ref());
        if !notes.is_empty() {
            parts.push(format!("странные ответы: {}", notes.join("; ")));
        }
        parts.push(status::short_status(report.as_ref()));
    }

    (parts.join(", "), results)
}

/// Один цикл: каталог → правки конфига → пробы.
///
/// Возвращает краткую строку для лога и результаты проб. Ошибки не
/// глотаются: их обрабатывает [`run`], чтобы упавший цикл не убил агент.
pub fn one_cycle(
    paths: &AppPaths,
    base: &str,
    key: Option<&str>,
    cfg_models: &[String],
    probe_budget: i64,
    source: Option<&str>,
) -> (String, Option<Vec<Row>>) {
    let status_enabled = status::enabled();
    one_cycle_inner(
        paths,
        base,
        key,
        cfg_models,
        probe_budget,
        source,
        status_enabled,
        |source, base, key, ide_cache| {
            catalog::fetch(source, Some(base), key, ide_cache)
        },
        |paths, new, gone, live, meta| sync::auto_sync(paths, new, gone, live, meta),
        |paths, base, key, live, budget, progress, verbose| {
            commands::run_probe_cycle_capture(
                paths, base, key, live, budget, progress, verbose,
            )
        },
    )
}

/// Бесконечный цикл агента. `once=true` – один цикл (для проверки).
pub fn run(paths: &AppPaths, every: u64, probe_budget: i64, once: bool, echo: bool) -> i32 {
    let every = every.max(5);
    let probe_budget = probe_budget.max(0);

    let _lock = match acquire_lock(paths) {
        Some(lock) => lock,
        None => {
            log_line(
                paths,
                "агент уже запущен, второй экземпляр не нужен",
                echo,
            );
            return 0;
        }
    };

    log_line(
        paths,
        &format!("старт: интервал {every} с, проб за цикл {probe_budget}"),
        echo,
    );
    let mut known: Vec<String> = Vec::new();
    let mut next_cycle = 0.0;
    let mut first = true;
    let mut status_tick: Option<chrono::DateTime<Local>> = None;
    loop {
        if status::enabled() && !first {
            // Просыпаемся на границе 10 минут (19:10, 19:20, ...), даже
            // если сам цикл агента длиннее: свежий статус нужен раньше.
            status::refresh_if_due(
                paths,
                false,
                &known,
                Local::now(),
                Duration::from_secs(status::TIMEOUT_SECONDS),
            );
            status_tick = Some(status::next_tick(Local::now(), status::INTERVAL));
        }

        if first || now_seconds() + 0.001 >= next_cycle {
            let started = now_seconds();
            first = false;
            let summary = match load(paths) {
                Ok((base, key, cfg_models)) => {
                    known = cfg_models.clone();
                    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        one_cycle(
                            paths,
                            &base,
                            key.as_deref(),
                            &cfg_models,
                            probe_budget,
                            None,
                        )
                    })) {
                        Ok((summary, _results)) => summary,
                        Err(payload) => {
                            let detail = panic_message(&payload);
                            debug::error("agent", "цикл упал", &[("error", &detail)]);
                            format!("ошибка: {detail}")
                        }
                    }
                }
                Err(error) => {
                    debug::error("agent", "цикл упал", &[("error", &error)]);
                    format!("ошибка: {error}")
                }
            };
            log_line(paths, &summary, echo);
            if once {
                return 0;
            }
            next_cycle = started + every as f64;
        }

        let mut deadline = next_cycle;
        if let Some(tick) = status_tick {
            let tick_seconds = tick.timestamp_millis() as f64 / 1000.0;
            if tick_seconds < deadline {
                deadline = tick_seconds;
            }
        }
        let wait = (deadline - now_seconds()).max(1.0);
        thread::sleep(Duration::from_secs_f64(wait));
    }
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_string()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "паника в цикле агента".to_string()
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use super::*;
    use crate::status::ModelStatus;

    fn row(
        mid: &str,
        status_text: &str,
        ttft: Option<f64>,
        msg: &str,
    ) -> Row {
        (
            mid.to_string(),
            status_text.to_string(),
            ttft,
            None,
            Some(0.1),
            0,
            String::new(),
            msg.to_string(),
        )
    }

    fn catalog(models: &[&str]) -> Catalog {
        Catalog {
            models: models.iter().map(|mid| (*mid).to_string()).collect(),
            owned: Default::default(),
            meta: CatalogMeta::api(),
            details: Vec::new(),
        }
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_string()).collect()
    }

    fn tmp_paths() -> (tempfile::TempDir, AppPaths) {
        let tmp = tempfile::tempdir().unwrap();
        let paths = AppPaths::new(
            tmp.path().join("opencode.json"),
            tmp.path().join("cache"),
        );
        (tmp, paths)
    }

    #[test]
    fn probe_summary_empty() {
        assert_eq!(probe_summary(&[]), None);
    }

    #[test]
    fn probe_summary_ok_and_error() {
        let results = vec![
            row("a", "OK", Some(0.5), ""),
            row("b", "ERR", None, "no_channel_for_model"),
        ];
        let text = probe_summary(&results).unwrap();
        assert!(text.contains("проба 1/2"));
        assert!(text.contains("a=OK 0.50s"));
        assert!(text.contains("b=ERR"));
        assert!(text.contains("no_channel_for_model"));
        assert!(!text.contains("b=ERR 0.00s"));
    }

    #[test]
    fn probe_summary_says_no_reasoning() {
        let results = vec![row("m", "NO", None, probe::REASONING_ONLY_MSG)];
        let text = probe_summary(&results).unwrap();
        assert!(text.contains("m=NO"));
        assert!(text.contains("только reasoning"));
    }

    #[test]
    fn weird_notes_marks_status_contradiction() {
        let report = StatusReport {
            ok: true,
            models: [(
                "m".to_string(),
                ModelStatus {
                    model: "m".to_string(),
                    state: "up".to_string(),
                    uptime: Some(99.0),
                    raw: String::new(),
                    ..ModelStatus::default()
                },
            )]
            .into_iter()
            .collect(),
            ..StatusReport::new()
        };
        let results = vec![row("m", "ERR", Some(0.1), "upstream_model_unavailable")];
        let notes = weird_notes(&results, Some(&report));
        assert_eq!(notes.len(), 1);
        assert!(notes[0].contains("upstream_model_unavailable"));
        assert!(notes[0].contains("статус пишет, что жива"));
    }

    #[test]
    fn weird_notes_skips_ordinary_errors() {
        let results = vec![row("m", "ERR", Some(0.1), "no_channel_for_model")];
        assert!(weird_notes(&results, None).is_empty());
    }

    #[test]
    fn log_line_strips_ansi_and_secrets_and_tail_reads_it() {
        let (_tmp, paths) = tmp_paths();
        log_line(&paths, "\x1b[31m⛔ предел\x1b[0m api_key=sk-secret123456", false);
        log_line(&paths, "второе", false);
        let text = fs::read_to_string(paths.agent_log()).unwrap();
        assert!(text.contains("⛔ предел"));
        assert!(!text.contains('\x1b'));
        assert!(!text.contains("sk-secret123456"));
        let lines = tail(&paths, 20);
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("⛔ предел"));
        assert!(lines[1].trim_end().ends_with("второе"));
        assert_eq!(tail(&paths, 1).len(), 1);
    }

    #[test]
    fn log_rotation_keeps_last_lines() {
        let (_tmp, paths) = tmp_paths();
        let cache = paths.cache.clone();
        fs::create_dir_all(&cache).unwrap();
        let mut text = String::new();
        let mut index = 0;
        while text.len() as u64 <= MAX_LOG_BYTES {
            text.push_str(&format!("строка {index} ----------------------------------------\n"));
            index += 1;
        }
        fs::write(paths.agent_log(), &text).unwrap();
        rotate_log(&paths);
        let after = fs::read_to_string(paths.agent_log()).unwrap();
        assert!(after.len() as u64 <= MAX_LOG_BYTES);
        assert_eq!(after.lines().count(), KEEP_LOG_LINES);
        assert!(after.lines().last().unwrap().starts_with(&format!("строка {}", index - 1)));
    }

    #[test]
    fn lock_prevents_second_agent() {
        let (_tmp, paths) = tmp_paths();
        let first = acquire_lock(&paths).unwrap();
        assert!(acquire_lock(&paths).is_none());
        drop(first);
        let pid = fs::read_to_string(paths.agent_lock()).unwrap();
        assert_eq!(pid, std::process::id().to_string());
        assert!(acquire_lock(&paths).is_some());
    }

    #[test]
    fn load_recovers_config_from_backup() {
        let tmp = tempfile::tempdir().unwrap();
        let config_path = tmp.path().join("opencode.json");
        fs::write(&config_path, "{ broken").unwrap();
        let backup = tmp.path().join("opencode.json.bak-20260101-000000");
        fs::write(
            &backup,
            r#"{
  "providers": {
    "reformboss": {
      "settings": { "baseURL": "https://example.test/v1" },
      "models": {
        "a": { "name": "A" }
      }
    }
  }
}"#,
        )
        .unwrap();
        let paths = AppPaths::new(config_path.clone(), tmp.path().join("cache"));
        let (base, _key, models) = load(&paths).unwrap();
        assert_eq!(base, "https://example.test/v1");
        assert_eq!(models, vec!["a".to_string()]);
        assert!(!fs::read_to_string(&config_path).unwrap().contains("broken"));
    }

    #[test]
    fn one_cycle_catalog_without_changes_calls_auto_sync() {
        let (_tmp, paths) = tmp_paths();
        let sync_called = Cell::new(0);
        let (summary, results) = one_cycle_inner(
            &paths,
            "https://x/v1",
            None,
            &strings(&["a", "b"]),
            DEFAULT_PROBE,
            None,
            false,
            |source, _base, _key, _cache| {
                assert_eq!(source, "auto");
                Ok(catalog(&["a", "b"]))
            },
            |_paths, new, gone, live, meta| {
                sync_called.set(sync_called.get() + 1);
                assert!(new.is_empty());
                assert!(gone.is_empty());
                assert_eq!(live.len(), 2);
                assert!(meta.is_some());
                true
            },
            |_paths, _base, _key, _live, _budget, _progress, _verbose| {
                panic!("проба без ключа не должна запускаться")
            },
        );
        assert_eq!(sync_called.get(), 1);
        assert!(summary.contains("каталог=2"));
        assert!(summary.contains("без ключа: только каталог"));
        assert!(results.is_none());
    }

    #[test]
    fn one_cycle_new_models_are_synced() {
        let (_tmp, paths) = tmp_paths();
        let (summary, _) = one_cycle_inner(
            &paths,
            "https://x/v1",
            None,
            &strings(&["a"]),
            DEFAULT_PROBE,
            Some("api"),
            false,
            |source, _base, _key, _cache| {
                assert_eq!(source, "api");
                Ok(catalog(&["a", "b"]))
            },
            |_paths, new, gone, _live, _meta| {
                assert_eq!(new, &["b".to_string()]);
                assert!(gone.is_empty());
                true
            },
            |_paths, _base, _key, _live, _budget, _progress, _verbose| {
                (None, false, Vec::new())
            },
        );
        assert!(summary.contains("каталог=2"));
        assert!(summary.contains("новых=1"));
    }

    #[test]
    fn one_cycle_failed_edit_stops_cycle() {
        let (_tmp, paths) = tmp_paths();
        let probe_called = Cell::new(false);
        let (summary, results) = one_cycle_inner(
            &paths,
            "https://x/v1",
            Some("key"),
            &strings(&["a"]),
            1,
            None,
            false,
            |_source, _base, _key, _cache| Ok(catalog(&["a", "b"])),
            |_paths, _new, _gone, _live, _meta| false,
            |_paths, _base, _key, _live, _budget, _progress, _verbose| {
                probe_called.set(true);
                (None, false, Vec::new())
            },
        );
        assert!(summary.contains("ошибка правки"));
        assert!(results.is_none());
        assert!(!probe_called.get());
    }

    #[test]
    fn one_cycle_probe_runs_with_key_and_logs_captured_lines() {
        let (_tmp, paths) = tmp_paths();
        let called = Rc::new(Cell::new(false));
        let called_inner = Rc::clone(&called);
        let expected = vec![row("a", "OK", Some(0.5), "")];
        let (summary, results) = one_cycle_inner(
            &paths,
            "https://x/v1",
            Some("key"),
            &strings(&["a", "b"]),
            1,
            None,
            false,
            |source, base, key, _cache| {
                assert_eq!(source, "api");
                assert_eq!(base, "https://x/v1");
                assert_eq!(key, Some("key"));
                Ok(catalog(&["a", "b"]))
            },
            |_paths, _new, _gone, _live, _meta| true,
            move |_paths, _base, _key, live, budget, progress, verbose| {
                called_inner.set(true);
                assert_eq!(live.len(), 2);
                assert_eq!(budget, Some(1));
                assert!(!progress);
                assert!(!verbose);
                (
                    Some(expected),
                    false,
                    vec!["  строка пробы  ".to_string(), String::new()],
                )
            },
        );
        assert!(called.get());
        assert!(summary.contains("проба"));
        assert_eq!(results.unwrap().len(), 1);
        let log = fs::read_to_string(paths.agent_log()).unwrap();
        assert!(log.contains("   строка пробы"));
    }

    #[test]
    fn one_cycle_cooldown_says_nothing_to_check() {
        let (_tmp, paths) = tmp_paths();
        let (summary, results) = one_cycle_inner(
            &paths,
            "https://x/v1",
            Some("key"),
            &strings(&["a"]),
            1,
            None,
            false,
            |_source, _base, _key, _cache| Ok(catalog(&["a"])),
            |_paths, _new, _gone, _live, _meta| true,
            |_paths, _base, _key, _live, _budget, _progress, _verbose| {
                (Some(Vec::new()), false, Vec::new())
            },
        );
        assert!(summary.contains("проба: нечего проверять"));
        assert_eq!(results.unwrap().len(), 0);
    }

    #[test]
    fn one_cycle_catalog_error_is_reported() {
        let (_tmp, paths) = tmp_paths();
        let (summary, results) = one_cycle_inner(
            &paths,
            "https://x/v1",
            None,
            &strings(&["a"]),
            1,
            None,
            false,
            |_source, _base, _key, _cache| Err("HTTP 500".to_string()),
            |_paths, _new, _gone, _live, _meta| {
                panic!("auto_sync не должен вызываться без каталога")
            },
            |_paths, _base, _key, _live, _budget, _progress, _verbose| {
                (None, false, Vec::new())
            },
        );
        assert_eq!(summary, "каталог недоступен: HTTP 500");
        assert!(results.is_none());
    }

    #[test]
    fn one_cycle_appends_status_notes() {
        let (_tmp, paths) = tmp_paths();
        paths.ensure_cache().unwrap();
        let report = StatusReport {
            ok: true,
            gateway: "up".to_string(),
            uptime: Some(99.0),
            models: [(
                "m".to_string(),
                ModelStatus {
                    model: "m".to_string(),
                    state: "up".to_string(),
                    uptime: Some(99.0),
                    raw: String::new(),
                    ..ModelStatus::default()
                },
            )]
            .into_iter()
            .collect(),
            ..StatusReport::new()
        };
        assert!(status::save(&paths.status_cache(), &report));
        let results = vec![row("m", "ERR", Some(0.1), "upstream_model_unavailable")];
        let (summary, got) = one_cycle_inner(
            &paths,
            "https://x/v1",
            Some("key"),
            &strings(&["m"]),
            1,
            None,
            true,
            |_source, _base, _key, _cache| Ok(catalog(&["m"])),
            |_paths, _new, _gone, _live, _meta| true,
            move |_paths, _base, _key, _live, _budget, _progress, _verbose| {
                (Some(results), false, Vec::new())
            },
        );
        assert!(summary.contains("странные ответы: m:"));
        assert!(summary.contains("статус пишет, что жива"));
        assert!(summary.contains("статус=работает"));
        assert_eq!(got.unwrap().len(), 1);
    }
}
