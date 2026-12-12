//! Автозапуск фонового агента: Windows Run + VBS, systemd, launchd, cron.
//!
//! Порт `rb_tui/schedule.py`. Правила экранирования повторяют Python:
//! `subprocess.list2cmdline` для ключа Run, `shlex.join` для systemd и cron,
//! XML-экранирование для plist. Ветку системы можно передать явно (`system`),
//! чтобы тесты проверяли чужие платформы, не трогая свою.
//!
//! Все побочные эффекты (реестр, launchctl, systemctl, crontab) выполняются
//! только в выбранной ветке: на Linux/macOS модуль собирается без winreg.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::app;
use crate::paths;

pub const TASK_NAME: &str = "rb-tui-agent";
pub const SYSTEMD_UNIT: &str = "rb-tui-agent";
pub const LAUNCHD_LABEL: &str = "com.rb-tui.agent";
pub const DEFAULT_EVERY: u64 = 300;
pub const DEFAULT_PROBE: u64 = 1;
pub const WINDOWS_RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

fn current_system() -> &'static str {
    if cfg!(windows) {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    }
}

fn normalize_system(system: Option<&str>) -> String {
    system
        .map(|value| value.to_lowercase())
        .unwrap_or_else(|| current_system().to_string())
}

fn cache_dir() -> PathBuf {
    let env = paths::env_map();
    let home = paths::home_dir(&env);
    paths::cache_dir(&env, &home, paths::Platform::current())
}

/// Файл журнала агента: `cache/agent.log`, как в Python-версии.
pub fn agent_log() -> PathBuf {
    cache_dir().join(app::AGENT_LOG_FILE)
}

/// Скрытый лаунчер Windows: `cache/agent.vbs`.
pub fn windows_launcher() -> PathBuf {
    cache_dir().join(app::AGENT_LAUNCHER_FILE)
}

/// Человеческое «каждые N минут»: секунды, минуты или часы.
pub fn human_every(seconds: u64) -> String {
    if seconds >= 3600 && seconds % 3600 == 0 {
        return format!("{} ч", seconds / 3600);
    }
    if seconds >= 60 && seconds % 60 == 0 {
        return format!("{} мин", seconds / 60);
    }
    format!("{seconds} с")
}

/// Команда фонового агента для текущей установки: всегда свой бинарник.
pub fn agent_command(every: u64, probe: u64) -> Vec<String> {
    match std::env::current_exe() {
        Ok(exe) => agent_command_for(&exe, every, probe),
        Err(error) => {
            crate::debug::warn(
                "schedule",
                "путь к бинарнику не найден",
                &[("error", &error.to_string())],
            );
            agent_command_for(Path::new("rb-tui"), every, probe)
        }
    }
}

pub fn agent_command_for(exe: &Path, every: u64, probe: u64) -> Vec<String> {
    vec![
        exe.display().to_string(),
        "agent".to_string(),
        "run".to_string(),
        "--every".to_string(),
        every.to_string(),
        "--probe-budget".to_string(),
        probe.to_string(),
    ]
}

/// Аналог `subprocess.list2cmdline`: кавычки только там, где без них нельзя.
pub fn windows_run_value(cmd: &[String]) -> String {
    let mut out = String::new();
    for (index, arg) in cmd.iter().enumerate() {
        if index > 0 {
            out.push(' ');
        }
        let need_quote = arg.is_empty() || arg.contains(' ') || arg.contains('\t');
        if need_quote {
            out.push('"');
        }
        let mut backslashes = 0usize;
        for ch in arg.chars() {
            match ch {
                '\\' => backslashes += 1,
                '"' => {
                    // Перед кавычкой число обратных слэшей удваивается и
                    // добавляется один экранирующий.
                    out.push_str(&"\\".repeat(backslashes * 2 + 1));
                    out.push('"');
                    backslashes = 0;
                }
                other => {
                    out.push_str(&"\\".repeat(backslashes));
                    backslashes = 0;
                    out.push(other);
                }
            }
        }
        if need_quote {
            // Хвостовые слэши перед закрывающей кавычкой тоже удваиваются.
            out.push_str(&"\\".repeat(backslashes * 2));
            out.push('"');
        } else {
            out.push_str(&"\\".repeat(backslashes));
        }
    }
    out
}

/// VBScript, запускающий агент без окна консоли.
///
/// `sh.Run` с кодом 0 прячет окно. Кавычки внутри строки VBScript удваиваются,
/// иначе путь с пробелом ломает скрипт.
pub fn windows_launcher_text(cmd: &[String]) -> String {
    let command = windows_run_value(cmd).replace('"', "\"\"");
    format!(
        "' rb-tui: скрытый запуск фонового агента\r\n\
         Set sh = CreateObject(\"WScript.Shell\")\r\n\
         sh.Run \"{command}\", 0, False\r\n"
    )
}

/// Записать файл в UTF-16LE с BOM, как Python `encoding="utf-16"`.
fn write_utf16(path: &Path, text: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let mut bytes = Vec::with_capacity(text.len() * 2 + 2);
    bytes.extend_from_slice(&[0xFF, 0xFE]);
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    fs::write(path, bytes)
}

fn write_text(path: &Path, text: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    fs::write(path, text)
}

#[cfg(windows)]
fn registry_set(value: &str) -> io::Result<()> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let (key, _) = hkcu.create_subkey(WINDOWS_RUN_KEY)?;
    key.set_value(TASK_NAME, &value)
}

#[cfg(not(windows))]
fn registry_set(_value: &str) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "реестр Windows недоступен на этой платформе",
    ))
}

#[cfg(windows)]
fn registry_get() -> Option<String> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let key = hkcu.open_subkey(WINDOWS_RUN_KEY).ok()?;
    key.get_value::<String, _>(TASK_NAME).ok()
}

#[cfg(not(windows))]
fn registry_get() -> Option<String> {
    None
}

#[cfg(windows)]
fn registry_delete() -> bool {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_SET_VALUE};
    use winreg::RegKey;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let Ok(key) = hkcu.open_subkey_with_flags(WINDOWS_RUN_KEY, KEY_SET_VALUE) else {
        return false;
    };
    key.delete_value(TASK_NAME).is_ok()
}

#[cfg(not(windows))]
fn registry_delete() -> bool {
    false
}

fn user_config_dir() -> PathBuf {
    let env = paths::env_map();
    let home = paths::home_dir(&env);
    match env.get("XDG_CONFIG_HOME").map(|value| value.trim()) {
        Some(value) if !value.is_empty() => {
            paths::expand_path(value, &home, &env)
        }
        _ => home.join(".config"),
    }
}

pub fn systemd_dir() -> PathBuf {
    user_config_dir().join("systemd").join("user")
}

/// `shlex.quote` из Python: безопасные символы остаются без кавычек.
fn shell_quote(value: &str) -> String {
    if value.is_empty() {
        return "''".to_string();
    }
    let safe = value
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || "@%_-+=:,./".contains(ch));
    if safe {
        return value.to_string();
    }
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// `shlex.join` из Python: команда одной строкой для unit-файла и cron.
pub fn shell_join(cmd: &[String]) -> String {
    cmd.iter()
        .map(|arg| shell_quote(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn systemd_service_text(cmd: &[String]) -> String {
    format!(
        "[Unit]\n\
         Description=rb-tui probe agent\n\
         After=network-online.target\n\n\
         [Service]\n\
         Type=simple\n\
         ExecStart={}\n\
         Restart=on-failure\n\
         RestartSec=30\n\n\
         [Install]\n\
         WantedBy=default.target\n",
        shell_join(cmd)
    )
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub fn launchd_plist_text(cmd: &[String]) -> String {
    let args: String = cmd
        .iter()
        .map(|arg| format!("        <string>{}</string>\n", xml_escape(arg)))
        .collect();
    let log = xml_escape(&agent_log().display().to_string());
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
         \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
         \x20   <key>Label</key><string>{LAUNCHD_LABEL}</string>\n\
         \x20   <key>ProgramArguments</key>\n\
         \x20   <array>\n\
         {args}\
         \x20   </array>\n\
         \x20   <key>RunAtLoad</key><true/>\n\
         \x20   <key>KeepAlive</key><true/>\n\
         \x20   <key>StandardOutPath</key><string>{log}</string>\n\
         \x20   <key>StandardErrorPath</key><string>{log}</string>\n\
         </dict>\n\
         </plist>\n"
    )
}

pub fn launchd_plist_path() -> PathBuf {
    let env = paths::env_map();
    let home = paths::home_dir(&env);
    home.join("Library")
        .join("LaunchAgents")
        .join(format!("{LAUNCHD_LABEL}.plist"))
}

fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for directory in std::env::split_paths(&path) {
        let candidate = directory.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(windows)]
        for extension in ["exe", "cmd", "bat"] {
            let candidate = directory.join(format!("{name}.{extension}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Запустить команду и вернуть `(успех, объединённый вывод)`.
fn run(argv: &[String]) -> (bool, String) {
    let Some((program, args)) = argv.split_first() else {
        return (false, "пустая команда".to_string());
    };
    match Command::new(program).args(args).output() {
        Ok(output) => {
            let mut text = String::from_utf8_lossy(&output.stdout).to_string();
            text.push_str(&String::from_utf8_lossy(&output.stderr));
            (output.status.success(), text.trim().to_string())
        }
        Err(error) => (false, error.to_string()),
    }
}

/// То же, но с текстом на stdin: так обновляется таблица crontab.
fn run_with_input(argv: &[String], input: &str) -> (bool, String) {
    let Some((program, args)) = argv.split_first() else {
        return (false, "пустая команда".to_string());
    };
    let mut child = match Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => return (false, error.to_string()),
    };
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write as _;
        let _ = stdin.write_all(input.as_bytes());
    }
    match child.wait_with_output() {
        Ok(output) => {
            let mut text = String::from_utf8_lossy(&output.stdout).to_string();
            text.push_str(&String::from_utf8_lossy(&output.stderr));
            (output.status.success(), text.trim().to_string())
        }
        Err(error) => (false, error.to_string()),
    }
}

fn start_now(argv: &[String]) -> bool {
    let Some((program, args)) = argv.split_first() else {
        return false;
    };
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .is_ok()
}

fn cron_line(cmd: &[String], log: &Path) -> String {
    format!(
        "@reboot {} >>{} 2>&1",
        shell_join(cmd),
        shell_quote(&log.display().to_string())
    )
}

fn cron_without_unit(current: &str) -> Vec<String> {
    current
        .lines()
        .filter(|line| !line.contains(SYSTEMD_UNIT))
        .map(|line| line.to_string())
        .collect()
}

/// Новая таблица crontab: старая без нашей строки плюс строка автозапуска.
pub fn cron_block(current: &str, cmd: &[String], log: &Path) -> String {
    let mut lines = cron_without_unit(current);
    lines.push(cron_line(cmd, log));
    lines.join("\n") + "\n"
}

fn install_windows(cmd: &[String], every: u64) -> (bool, String) {
    let launcher = windows_launcher();
    if let Err(error) = write_utf16(&launcher, &windows_launcher_text(cmd)) {
        return (false, format!("не записал автозапуск: {error}"));
    }
    let value = windows_run_value(&[
        "wscript.exe".to_string(),
        launcher.display().to_string(),
    ]);
    if let Err(error) = registry_set(&value) {
        return (false, format!("не записал автозапуск: {error}"));
    }
    let started = start_now(&[
        "wscript.exe".to_string(),
        launcher.display().to_string(),
    ]);
    let suffix = if started {
        ", агент запущен"
    } else {
        ", запустится при входе"
    };
    (
        true,
        format!(
            "автозапуск добавлен: проверка каждые {}{suffix}",
            human_every(every)
        ),
    )
}

fn install_launchd(cmd: &[String], every: u64) -> (bool, String) {
    let path = launchd_plist_path();
    if let Err(error) = write_text(&path, &launchd_plist_text(cmd)) {
        return (false, format!("не записал {}: {error}", path.display()));
    }
    let _ = run(&[
        "launchctl".to_string(),
        "unload".to_string(),
        path.display().to_string(),
    ]);
    let (ok, out) = run(&[
        "launchctl".to_string(),
        "load".to_string(),
        "-w".to_string(),
        path.display().to_string(),
    ]);
    if ok {
        (
            true,
            format!(
                "launchd-агент установлен: проверка каждые {}",
                human_every(every)
            ),
        )
    } else {
        (false, format!("launchctl: {out}"))
    }
}

fn install_linux(cmd: &[String], every: u64) -> (bool, String) {
    let service = systemd_dir().join(format!("{SYSTEMD_UNIT}.service"));
    if which("systemctl").is_some() {
        if let Err(error) = write_text(&service, &systemd_service_text(cmd)) {
            return (false, format!("не записал unit-файл: {error}"));
        }
        let _ = run(&[
            "systemctl".to_string(),
            "--user".to_string(),
            "daemon-reload".to_string(),
        ]);
        let (ok, out) = run(&[
            "systemctl".to_string(),
            "--user".to_string(),
            "enable".to_string(),
            "--now".to_string(),
            format!("{SYSTEMD_UNIT}.service"),
        ]);
        if ok {
            return (
                true,
                format!(
                    "systemd-сервис {SYSTEMD_UNIT}.service включён (проверка каждые {})",
                    human_every(every)
                ),
            );
        }
        return (false, format!("systemctl: {out}"));
    }

    let Some(cron) = which("crontab") else {
        return (
            false,
            "нет ни systemctl, ни crontab: поставь задачу вручную".to_string(),
        );
    };
    let (_ok, current) = run(&[cron.display().to_string(), "-l".to_string()]);
    let text = cron_block(&current, cmd, &agent_log());
    let (ok, out) = run_with_input(&[cron.display().to_string(), "-".to_string()], &text);
    if ok {
        (
            true,
            format!(
                "cron: автозапуск добавлен (проверка каждые {})",
                human_every(every)
            ),
        )
    } else {
        (false, out)
    }
}

/// Поставить агент в автозапуск. Возвращает `(успех, сообщение)`.
pub fn install(every: u64, probe: u64, system: Option<&str>) -> (bool, String) {
    let system = normalize_system(system);
    let every = if every == 0 { DEFAULT_EVERY } else { every }.max(5);
    let cmd = agent_command(every, probe);

    if system.starts_with("win") {
        return install_windows(&cmd, every);
    }
    if system == "darwin" {
        return install_launchd(&cmd, every);
    }
    install_linux(&cmd, every)
}

fn uninstall_windows() -> (bool, String) {
    let removed = registry_delete();
    let launcher = windows_launcher();
    match fs::remove_file(&launcher) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return (
                false,
                format!("не удалил {}: {error}", launcher.display()),
            )
        }
    }
    if removed {
        (true, "автозапуск удалён".to_string())
    } else {
        (true, "автозапуск не был установлен".to_string())
    }
}

fn uninstall_launchd() -> (bool, String) {
    let path = launchd_plist_path();
    let _ = run(&[
        "launchctl".to_string(),
        "unload".to_string(),
        path.display().to_string(),
    ]);
    match fs::remove_file(&path) {
        Ok(()) => (true, format!("launchd-агент удалён: {}", path.display())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            (true, "launchd-агент не был установлен".to_string())
        }
        Err(error) => (false, format!("не удалил {}: {error}", path.display())),
    }
}

fn uninstall_linux() -> (bool, String) {
    let service = systemd_dir().join(format!("{SYSTEMD_UNIT}.service"));
    let has_systemctl = which("systemctl").is_some();
    if has_systemctl {
        let _ = run(&[
            "systemctl".to_string(),
            "--user".to_string(),
            "disable".to_string(),
            "--now".to_string(),
            format!("{SYSTEMD_UNIT}.service"),
        ]);
    }
    let mut removed = false;
    match fs::remove_file(&service) {
        Ok(()) => removed = true,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return (
                false,
                format!("не удалил {}: {error}", service.display()),
            )
        }
    }
    if has_systemctl {
        let _ = run(&[
            "systemctl".to_string(),
            "--user".to_string(),
            "daemon-reload".to_string(),
        ]);
    }

    if let Some(cron) = which("crontab") {
        let (_ok, current) = run(&[cron.display().to_string(), "-l".to_string()]);
        let text = cron_without_unit(&current).join("\n") + "\n";
        let _ = run_with_input(&[cron.display().to_string(), "-".to_string()], &text);
        removed = true;
    }
    if removed {
        (true, "автозапуск удалён".to_string())
    } else {
        (true, "автозапуск не был установлен".to_string())
    }
}

/// Убрать агент из автозапуска. Возвращает `(успех, сообщение)`.
pub fn uninstall(system: Option<&str>) -> (bool, String) {
    let system = normalize_system(system);
    if system.starts_with("win") {
        return uninstall_windows();
    }
    if system == "darwin" {
        return uninstall_launchd();
    }
    uninstall_linux()
}

fn status_windows() -> (bool, String) {
    match registry_get() {
        Some(value) if !value.is_empty() => (true, format!("автозапуск: {value}")),
        _ => (false, "автозапуск не установлен".to_string()),
    }
}

fn status_launchd() -> (bool, String) {
    let path = launchd_plist_path();
    if path.exists() {
        (true, format!("launchd-агент установлен: {}", path.display()))
    } else {
        (false, "launchd-агент не установлен".to_string())
    }
}

fn status_linux() -> (bool, String) {
    let service = systemd_dir().join(format!("{SYSTEMD_UNIT}.service"));
    if service.exists() {
        return (
            true,
            format!("systemd-сервис установлен: {}", service.display()),
        );
    }
    if let Some(cron) = which("crontab") {
        let (_ok, current) = run(&[cron.display().to_string(), "-l".to_string()]);
        if current.lines().any(|line| line.contains(SYSTEMD_UNIT)) {
            return (true, "cron: автозапуск установлен".to_string());
        }
    }
    (false, "автозапуск не установлен".to_string())
}

/// Проверить автозапуск. Возвращает `(установлено, сообщение)`.
pub fn status(system: Option<&str>) -> (bool, String) {
    let system = normalize_system(system);
    if system.starts_with("win") {
        return status_windows();
    }
    if system == "darwin" {
        return status_launchd();
    }
    status_linux()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn human_every_uses_minutes_and_hours() {
        assert_eq!(human_every(300), "5 мин");
        assert_eq!(human_every(7200), "2 ч");
        assert_eq!(human_every(45), "45 с");
        assert_eq!(human_every(3600), "1 ч");
        assert_eq!(human_every(90), "90 с");
    }

    #[test]
    fn agent_command_runs_the_agent() {
        let cmd = agent_command_for(Path::new(r"C:\x\rb-tui.exe"), 300, 1);
        assert_eq!(cmd[0], r"C:\x\rb-tui.exe");
        assert_eq!(cmd[1..], ["agent", "run", "--every", "300", "--probe-budget", "1"]);
        let live = agent_command(600, 2);
        assert_eq!(live[1..], ["agent", "run", "--every", "600", "--probe-budget", "2"]);
    }

    #[test]
    fn windows_run_value_quotes_paths() {
        let value = windows_run_value(&[
            r"C:\Program Files\rb-tui.exe".to_string(),
            "agent".to_string(),
            "run".to_string(),
        ]);
        assert!(value.contains("\"C:\\Program Files\\rb-tui.exe\""));
        assert!(value.contains("agent run"));
    }

    #[test]
    fn windows_run_value_follows_list2cmdline() {
        assert_eq!(
            windows_run_value(&["a\"b".to_string()]),
            "a\\\"b"
        );
        assert_eq!(
            windows_run_value(&["a\\".to_string()]),
            "a\\"
        );
        assert_eq!(
            windows_run_value(&["a b\\".to_string()]),
            "\"a b\\\\\""
        );
        assert_eq!(windows_run_value(&[String::new()]), "\"\"");
    }

    #[test]
    fn launcher_hides_window_and_escapes_quotes() {
        let text = windows_launcher_text(&[
            r"C:\Program Files\rb-tui.exe".to_string(),
            "agent".to_string(),
            "run".to_string(),
        ]);
        assert!(text.contains("sh.Run"));
        assert!(text.contains(", 0, False"));
        assert!(text.contains("\"\"C:\\Program Files\\rb-tui.exe\"\""));
        assert!(text.contains("\r\n"));
    }

    #[test]
    fn systemd_service_runs_agent() {
        let text = systemd_service_text(&[
            "/usr/bin/rb-tui".to_string(),
            "agent".to_string(),
            "run".to_string(),
            "--every".to_string(),
            "300".to_string(),
        ]);
        assert!(text.contains("Type=simple"));
        assert!(text.contains("ExecStart=/usr/bin/rb-tui agent run --every 300"));
        assert!(text.contains("Restart=on-failure"));
    }

    #[test]
    fn systemd_service_quotes_paths_with_spaces() {
        let text = systemd_service_text(&[
            "/opt/my tools/rb-tui".to_string(),
            "--daemon".to_string(),
        ]);
        assert!(text.contains("'/opt/my tools/rb-tui' --daemon"));
    }

    #[test]
    fn shell_quote_matches_python() {
        assert_eq!(shell_quote("simple"), "simple");
        assert_eq!(shell_quote("/opt/my tools"), "'/opt/my tools'");
        assert_eq!(shell_quote("a'b"), "'a'\\''b'");
        assert_eq!(shell_quote(""), "''");
    }

    #[test]
    fn plist_runs_at_load_and_escapes_arguments() {
        let text = launchd_plist_text(&[
            "/usr/local/bin/rb-tui".to_string(),
            "agent".to_string(),
            "run".to_string(),
            "--every".to_string(),
            "300".to_string(),
        ]);
        assert!(text.contains("<key>RunAtLoad</key><true/>"));
        assert!(text.contains("<key>KeepAlive</key><true/>"));
        assert!(text.contains("<string>agent</string>"));
        let escaped = launchd_plist_text(&["/tmp/a&b".to_string()]);
        assert!(escaped.contains("/tmp/a&amp;b"));
        assert!(!escaped.contains("/tmp/a&b"));
    }

    #[test]
    fn cron_block_replaces_our_line() {
        let current = "@daily old\n@reboot /old/rb-tui-agent --daemon\n@hourly keep\n";
        let block = cron_block(
            current,
            &["/bin/rb-tui".to_string(), "agent".to_string()],
            Path::new("/tmp/agent.log"),
        );
        assert!(!block.contains("/old/rb-tui-agent --daemon"));
        assert!(block.contains("@daily old"));
        assert!(block.contains("@hourly keep"));
        assert!(block.contains("@reboot /bin/rb-tui agent >>/tmp/agent.log 2>&1"));
        assert!(block.ends_with('\n'));
    }

    #[test]
    fn linux_install_without_tools_is_a_clear_failure() {
        // На машине без systemctl и crontab установка честно сообщает об этом
        // и ничего не пишет на диск.
        let (ok, message) = install(DEFAULT_EVERY, DEFAULT_PROBE, Some("linux"));
        if which("systemctl").is_none() && which("crontab").is_none() {
            assert!(!ok);
            assert!(message.contains("systemctl") || message.contains("crontab"));
        }
    }

    #[test]
    fn unknown_system_is_treated_as_linux() {
        let (ok, message) = status(Some("freebsd"));
        assert!(!ok);
        assert!(message.contains("автозапуск") || message.contains("установлен"));
    }
}
