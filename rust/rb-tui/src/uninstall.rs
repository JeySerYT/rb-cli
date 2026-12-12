//! Удаление установки: кеш, ключ, отчёты и сам бинарник.
//!
//! Порт `rb_tui/uninstall.py`. Каталог `bin` из `install.ps1` не трогаем:
//! его удаляет установщик. Конфиг OpenCode не стирается, но по флагу
//! `restore` возвращается из самого свежего бэкапа `<конфиг>.bak-*`.
//!
//! На Windows запущенный exe удаляется отложенно через `cmd`: файл занят
//! процессом. На Unix текущий файл удаляется сразу - ядро держит inode, пока
//! процесс жив.

use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};

use crate::app::AppPaths;
use crate::debug;
use crate::utils::Paint;

/// `bin` - каталог бинарника из `install.ps1`; его удаляет сам установщик.
pub const CACHE_SAFE_KEEP: [&str; 1] = ["bin"];

fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

fn parent_dir(path: &Path) -> PathBuf {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

/// Файлы и каталоги кеша, которые можно удалить без риска.
pub fn cache_targets(cache: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(cache) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| entry.file_name().to_str().map(|name| name.to_string()))
        .collect();
    names.sort();
    names
        .into_iter()
        .filter(|name| !CACHE_SAFE_KEEP.contains(&name.as_str()) && !name.starts_with(".tmp-"))
        .map(|name| cache.join(name))
        .collect()
}

/// Бэкапы `<конфиг>.bak-*`, от самого свежего к старому.
pub fn config_backups(config: &Path) -> Vec<PathBuf> {
    let directory = parent_dir(config);
    let prefix = match config.file_name() {
        Some(name) => format!("{}.bak-", name.to_string_lossy()),
        None => return Vec::new(),
    };
    let Ok(entries) = fs::read_dir(&directory) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| entry.file_name().to_str().map(|name| name.to_string()))
        .filter(|name| name.starts_with(&prefix))
        .collect();
    names.sort();
    names.reverse();
    names
        .into_iter()
        .map(|name| directory.join(name))
        .collect()
}

fn file_label(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| path.display().to_string())
}

/// Вернуть конфиг из последнего бэкапа. Возвращает `(ok, сообщение)`.
pub fn restore_config(config: &Path, dry_run: bool) -> (bool, String) {
    let backups = config_backups(config);
    let Some(newest) = backups.first() else {
        return (
            false,
            format!("бэкапов для {} нет", config.display()),
        );
    };
    let label = file_label(newest);
    if dry_run {
        return (
            true,
            format!("восстановил бы {} из {label}", config.display()),
        );
    }
    match fs::copy(newest, config) {
        Ok(_) => (
            true,
            format!("{} восстановлен из {label}", config.display()),
        ),
        Err(error) => (
            false,
            format!("не удалось восстановить {}: {error}", config.display()),
        ),
    }
}

/// Путь запущенного бинарника, если это rb-tui. Из исходников - `None`.
pub fn self_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let name = exe.file_name()?.to_string_lossy().to_lowercase();
    if name.starts_with("rb-tui") {
        Some(exe)
    } else {
        None
    }
}

/// Отложить удаление запущенного exe: Windows не даёт удалить его сразу.
#[cfg(windows)]
pub fn schedule_self_remove(path: &Path, dry_run: bool) -> bool {
    use std::os::windows::process::CommandExt;

    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

    if dry_run {
        return true;
    }
    let directory = path
        .parent()
        .map(|parent| parent.display().to_string())
        .unwrap_or_default();
    let script = format!(
        "timeout /t 2 /nobreak >nul & del /f /q \"{}\" & rmdir /q \"{directory}\" 2>nul",
        path.display()
    );
    std::process::Command::new("cmd")
        .args(["/c", &script])
        .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .is_ok()
}

/// На Unix запущенный файл можно удалить сразу.
#[cfg(unix)]
pub fn schedule_self_remove(path: &Path, dry_run: bool) -> bool {
    if dry_run {
        return true;
    }
    if fs::remove_file(path).is_err() {
        return false;
    }
    if let Some(parent) = path.parent() {
        // Каталог удаляем только если он опустел: чужое не трогаем.
        let _ = fs::remove_dir(parent);
    }
    true
}

fn remove_path(path: &Path) -> bool {
    let is_dir = fs::symlink_metadata(path)
        .map(|meta| meta.file_type().is_dir())
        .unwrap_or(false);
    let result = if is_dir {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    match result {
        Ok(()) => true,
        Err(error) => {
            debug::warn(
                "uninstall",
                "не удалось удалить",
                &[
                    ("path", &path.display().to_string()),
                    ("error", &error.to_string()),
                ],
            );
            false
        }
    }
}

fn confirm(question: &str, yes: bool, out: &mut dyn Write, paint: &Paint, interactive: bool) -> bool {
    if yes {
        return true;
    }
    if !interactive {
        let _ = writeln!(
            out,
            "{}",
            paint.dim("  без --yes в неинтерактивном режиме ничего не удаляю")
        );
        return false;
    }
    let _ = write!(out, "  {} [y/N] ", paint.yellow(question));
    let _ = out.flush();
    let mut answer = String::new();
    if io::stdin().read_line(&mut answer).is_err() {
        return false;
    }
    matches!(
        answer.trim().to_lowercase().as_str(),
        "y" | "yes" | "д" | "да"
    )
}

/// Что удалять и как: те же флаги, что у `rb-tui uninstall`.
#[derive(Debug, Clone, Copy, Default)]
pub struct RunOptions {
    pub restore: bool,
    pub keep_cache: bool,
    pub dry_run: bool,
    pub yes: bool,
    /// `None` - определить по терминалу; тесты выставляют `Some(false)`.
    pub interactive: Option<bool>,
}

fn say(out: &mut dyn Write, lines: &mut Vec<String>, line: impl Into<String>) {
    let text = line.into();
    let _ = writeln!(out, "{text}");
    lines.push(text);
}

/// Удалить rb-tui. Возвращает `(строки вывода, код возврата)`.
pub fn run(
    paths: &AppPaths,
    options: RunOptions,
    paint: Paint,
    out: &mut dyn Write,
) -> (Vec<String>, i32) {
    let mut lines = Vec::new();
    say(out, &mut lines, "");
    say(
        out,
        &mut lines,
        format!("  удаление rb-tui {}", paint.dim(&format!("v{}", version()))),
    );
    say(out, &mut lines, "");

    if options.restore {
        let (ok, message) = restore_config(&paths.config, options.dry_run);
        let mark = if ok {
            paint.green("OK")
        } else {
            paint.red("!!")
        };
        say(out, &mut lines, format!("  {mark}  {message}"));
    }

    let targets = if options.keep_cache {
        Vec::new()
    } else {
        cache_targets(&paths.cache)
    };
    if targets.is_empty() {
        say(
            out,
            &mut lines,
            paint.dim(&format!(
                "  кеш пуст или пропущен: {}",
                paths.cache.display()
            )),
        );
    } else {
        say(
            out,
            &mut lines,
            format!(
                "  {} {} объектов в {}",
                paint.dim("кеш:"),
                targets.len(),
                paths.cache.display()
            ),
        );
        for path in &targets {
            say(
                out,
                &mut lines,
                paint.dim(&format!("    {}", path.display())),
            );
        }
    }

    let binary = self_path();
    if let Some(binary) = &binary {
        say(
            out,
            &mut lines,
            format!("  {} {}", paint.dim("бинарник:"), binary.display()),
        );
    }

    if options.dry_run {
        say(out, &mut lines, "");
        say(out, &mut lines, paint.dim("  --dry-run: ничего не удалено"));
        return (lines, 0);
    }

    let interactive = options
        .interactive
        .unwrap_or_else(|| io::stdin().is_terminal());
    if !confirm("удалить перечисленное?", options.yes, out, &paint, interactive) {
        say(out, &mut lines, "");
        say(out, &mut lines, paint.dim("  отменено, ничего не удалено"));
        return (lines, 0);
    }

    let mut removed = 0usize;
    let mut failed: Vec<PathBuf> = Vec::new();
    for path in &targets {
        if remove_path(path) {
            removed += 1;
        } else {
            failed.push(path.clone());
        }
    }

    say(out, &mut lines, "");
    say(
        out,
        &mut lines,
        format!("  {}  удалено объектов: {removed}", paint.green("OK")),
    );
    if !failed.is_empty() {
        say(
            out,
            &mut lines,
            paint.red(&format!("  !!  не удалось удалить: {}", failed.len())),
        );
        for path in &failed {
            say(
                out,
                &mut lines,
                paint.dim(&format!("      {}", path.display())),
            );
        }
    }

    if let Some(binary) = &binary {
        if schedule_self_remove(binary, false) {
            say(
                out,
                &mut lines,
                paint.dim(&format!(
                    "  бинарник {} будет удалён через секунду",
                    binary.display()
                )),
            );
        } else {
            say(
                out,
                &mut lines,
                paint.yellow(&format!("  удали бинарник вручную: {}", binary.display())),
            );
            say(
                out,
                &mut lines,
                paint.dim("  или запусти uninstall.ps1 / uninstall.sh"),
            );
        }
    } else {
        say(
            out,
            &mut lines,
            paint.dim("  rb-tui запущен из исходников: сам себя не удаляет"),
        );
    }

    if options.restore {
        say(
            out,
            &mut lines,
            paint.dim("  бэкапы конфига оставлены рядом с файлом: *.bak-*"),
        );
    }
    say(out, &mut lines, "");
    say(
        out,
        &mut lines,
        paint.dim("  если бинарник пропал из PATH не сразу – перезапусти терминал"),
    );
    (lines, 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths_in(directory: &Path) -> AppPaths {
        AppPaths::new(
            directory.join("opencode.json"),
            directory.join("cache"),
        )
    }

    fn write(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, text).unwrap();
    }

    #[test]
    fn cache_targets_skips_bin_and_temp() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("bin")).unwrap();
        for name in ["key.txt", "metrics.json", ".tmp-x"] {
            write(&tmp.path().join(name), "x");
        }
        let names: Vec<String> = cache_targets(tmp.path())
            .iter()
            .map(|path| file_label(path))
            .collect();
        assert_eq!(names, ["key.txt", "metrics.json"]);
    }

    #[test]
    fn missing_cache_has_no_targets() {
        assert!(cache_targets(Path::new("/definitely/not/here")).is_empty());
    }

    #[test]
    fn backups_are_newest_first() {
        let tmp = tempfile::tempdir().unwrap();
        let config = tmp.path().join("opencode.json");
        write(&config, "current");
        for stamp in ["20260101-000000", "20260102-000000"] {
            write(
                &tmp.path().join(format!("opencode.json.bak-{stamp}")),
                "backup",
            );
        }
        let backups = config_backups(&config);
        assert_eq!(backups.len(), 2);
        assert!(backups[0].ends_with("opencode.json.bak-20260102-000000"));
        assert!(backups[1].ends_with("opencode.json.bak-20260101-000000"));
    }

    #[test]
    fn restore_picks_newest_backup() {
        let tmp = tempfile::tempdir().unwrap();
        let config = tmp.path().join("opencode.json");
        write(&config, "current");
        for (stamp, text) in [("20260101-000000", "old"), ("20260102-000000", "new")] {
            write(
                &tmp.path().join(format!("opencode.json.bak-{stamp}")),
                text,
            );
        }
        let (ok, message) = restore_config(&config, false);
        assert!(ok);
        assert!(message.contains("20260102-000000"));
        assert_eq!(fs::read_to_string(&config).unwrap(), "new");
    }

    #[test]
    fn restore_without_backups_is_not_an_error_crash() {
        let tmp = tempfile::tempdir().unwrap();
        let config = tmp.path().join("opencode.json");
        let (ok, message) = restore_config(&config, false);
        assert!(!ok);
        assert!(message.contains("нет"));
    }

    #[test]
    fn dry_run_keeps_config() {
        let tmp = tempfile::tempdir().unwrap();
        let config = tmp.path().join("opencode.json");
        write(&config, "current");
        write(&tmp.path().join("opencode.json.bak-1"), "backup");
        let (ok, _) = restore_config(&config, true);
        assert!(ok);
        assert_eq!(fs::read_to_string(&config).unwrap(), "current");
    }

    #[test]
    fn self_path_is_not_the_test_binary() {
        assert!(self_path().is_none());
    }

    #[test]
    fn dry_run_deletes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        write(&paths.cache.join("key.txt"), "x");
        let mut out = Vec::new();
        let (lines, code) = run(
            &paths,
            RunOptions {
                dry_run: true,
                yes: true,
                interactive: Some(false),
                ..RunOptions::default()
            },
            Paint::new(false),
            &mut out,
        );
        assert_eq!(code, 0);
        assert!(paths.cache.join("key.txt").is_file());
        assert!(lines.join("\n").contains("ничего не удалено"));
    }

    #[test]
    fn run_removes_cache_and_keeps_config() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        write(&paths.config, "cfg");
        write(&paths.cache.join("key.txt"), "x");
        write(&paths.cache.join("metrics.json"), "x");
        let mut out = Vec::new();
        let (lines, code) = run(
            &paths,
            RunOptions {
                yes: true,
                interactive: Some(false),
                ..RunOptions::default()
            },
            Paint::new(false),
            &mut out,
        );
        assert_eq!(code, 0);
        assert!(!paths.cache.join("key.txt").exists());
        assert!(!paths.cache.join("metrics.json").exists());
        assert!(paths.config.is_file());
        assert!(lines.join("\n").contains("удалено объектов: 2"));
    }

    #[test]
    fn keep_cache_leaves_files() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        write(&paths.cache.join("key.txt"), "x");
        let mut out = Vec::new();
        let (_lines, code) = run(
            &paths,
            RunOptions {
                keep_cache: true,
                yes: true,
                interactive: Some(false),
                ..RunOptions::default()
            },
            Paint::new(false),
            &mut out,
        );
        assert_eq!(code, 0);
        assert!(paths.cache.join("key.txt").is_file());
    }

    #[test]
    fn without_yes_in_pipe_nothing_is_deleted() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        write(&paths.cache.join("key.txt"), "x");
        let mut out = Vec::new();
        let (lines, code) = run(
            &paths,
            RunOptions {
                interactive: Some(false),
                ..RunOptions::default()
            },
            Paint::new(false),
            &mut out,
        );
        assert_eq!(code, 0);
        assert!(paths.cache.join("key.txt").is_file());
        assert!(lines.join("\n").contains("ничего не удалено"));
    }

    #[test]
    fn run_restores_config_from_backup() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        write(&paths.config, "cfg");
        write(&tmp.path().join("opencode.json.bak-1"), "before-setup");
        let mut out = Vec::new();
        let (_lines, code) = run(
            &paths,
            RunOptions {
                restore: true,
                yes: true,
                interactive: Some(false),
                ..RunOptions::default()
            },
            Paint::new(false),
            &mut out,
        );
        assert_eq!(code, 0);
        assert_eq!(fs::read_to_string(&paths.config).unwrap(), "before-setup");
    }
}
