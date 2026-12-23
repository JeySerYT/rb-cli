//! Уведомления: аномалии, смерть моделей, новые модели и вебхуки.
//!
//! Порт `rb_tui/alerts.py`. Состояние дедупликации и история метрик берутся
//! из переданных путей, поэтому тесты не зависят от домашнего кеша.

use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};

use crate::app::AppPaths;
use crate::debug;
use crate::http;
use crate::metrics::{self, Metrics};
use crate::utils::atomic_write;

pub const DEDUP_HOURS: u32 = 12;
pub const MAX_DIGEST_LINES: usize = 8;
pub const NEW_MODEL_DEDUP_HOURS: u32 = 7 * 24;

pub const WEBHOOK_DOMAINS: [(&str, &str); 4] = [
    ("discord", "discord.com"),
    ("discord", "discordapp.com"),
    ("slack", "slack.com"),
    ("telegram", "telegram.org"),
];

/// Отчёт о попытке desktop-уведомления.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotifyReport {
    pub ok: bool,
    pub channel: String,
    pub detail: String,
}

impl NotifyReport {
    fn new(ok: bool, channel: &str, detail: &str) -> Self {
        Self {
            ok,
            channel: channel.to_string(),
            detail: detail.to_string(),
        }
    }

    pub fn to_value(&self) -> Value {
        json!({
            "ok": self.ok,
            "channel": self.channel,
            "detail": self.detail,
        })
    }
}

fn current_system_name() -> String {
    if cfg!(windows) {
        "windows".to_string()
    } else if cfg!(target_os = "macos") {
        "darwin".to_string()
    } else {
        "linux".to_string()
    }
}

fn normalized_system(system: Option<&str>) -> String {
    match system.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => value.to_lowercase(),
        None => current_system_name(),
    }
}

fn now_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs_f64())
        .unwrap_or(0.0)
}

fn find_executable(name: &str) -> Option<std::path::PathBuf> {
    let path = env::var_os("PATH")?;
    let exts: Vec<String> = if cfg!(windows) {
        env::var("PATHEXT")
            .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string())
            .split(';')
            .filter(|ext| !ext.is_empty())
            .map(|ext| ext.to_lowercase())
            .collect()
    } else {
        Vec::new()
    };
    for directory in env::split_paths(&path) {
        let candidate = directory.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
        if cfg!(windows) {
            for ext in &exts {
                let candidate = directory.join(format!("{name}{ext}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

fn run_capture(
    cmd: &[String],
    timeout: Duration,
    extra_env: Option<&HashMap<String, String>>,
) -> (bool, String) {
    if cmd.is_empty() {
        return (false, String::new());
    }
    let mut command = Command::new(&cmd[0]);
    command
        .args(&cmd[1..])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(extra) = extra_env {
        command.envs(extra);
    }
    let Ok(mut child) = command.spawn() else {
        return (false, String::new());
    };
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => break None,
        }
    };
    let Some(status) = status else {
        return (false, String::new());
    };
    let mut out = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        let mut bytes = Vec::new();
        let _ = stdout.read_to_end(&mut bytes);
        out = String::from_utf8_lossy(&bytes).to_string();
    }
    (status.success(), out)
}

fn run_ok(cmd: &[String], timeout: Duration, env: Option<&HashMap<String, String>>) -> bool {
    run_capture(cmd, timeout, env).0
}

fn notify_linux(title: &str, message: &str, urgency: &str) -> bool {
    if find_executable("notify-send").is_none() {
        return false;
    }
    let cmd = vec![
        "notify-send".to_string(),
        "--urgency".to_string(),
        urgency.to_string(),
        title.to_string(),
        message.to_string(),
    ];
    run_ok(&cmd, Duration::from_secs(5), None)
}

fn notify_macos(title: &str, message: &str, _urgency: &str) -> bool {
    if find_executable("osascript").is_none() {
        return false;
    }
    let script = "on run argv\n\
display notification (item 2 of argv) with title (item 1 of argv)\n\
end run";
    let cmd = vec![
        "osascript".to_string(),
        "-e".to_string(),
        script.to_string(),
        "--".to_string(),
        title.to_string(),
        message.to_string(),
    ];
    run_ok(&cmd, Duration::from_secs(5), None)
}

const TOAST_SCRIPT: &str = "$ErrorActionPreference = 'Stop'\n\
try {\n\
[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] | Out-Null\n\
[Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime] | Out-Null\n\
$app = 'rb-tui'\n\
$xml = New-Object Windows.Data.Xml.Dom.XmlDocument\n\
$title = [System.Security.SecurityElement]::Escape($env:RB_TUI_NOTIFY_TITLE)\n\
$text = [System.Security.SecurityElement]::Escape($env:RB_TUI_NOTIFY_MESSAGE)\n\
$xml.LoadXml('<toast><visual><binding template=\"ToastText02\"><text id=\"1\">' + $title + '</text><text id=\"2\">' + $text + '</text></binding></visual>' + $env:RB_TUI_NOTIFY_AUDIO + '</toast>')\n\
$toast = New-Object Windows.UI.Notifications.ToastNotification $xml\n\
$manager = [Windows.UI.Notifications.ToastNotificationManager]\n\
$before = 0\n\
try { $before = @($manager::History.GetHistory($app)).Count } catch { }\n\
$manager::CreateToastNotifier($app).Show($toast)\n\
Start-Sleep -Milliseconds 700\n\
$after = 0\n\
try { $after = @($manager::History.GetHistory($app)).Count } catch { }\n\
if ($after -gt $before) { 'RB_TUI_TOAST=DELIVERED' }\n\
else { 'RB_TUI_TOAST=DROPPED' }\n\
} catch { 'RB_TUI_TOAST=ERROR ' + $_.Exception.Message }\n";

const NOTIFY_OFF_KEYS: [(&str, &str); 2] = [
    (
        r"Software\Microsoft\Windows\CurrentVersion\PushNotifications",
        "ToastEnabled",
    ),
    (
        r"Software\Microsoft\Windows\CurrentVersion\Notifications\Settings",
        "NOC_GLOBAL_SETTING_TOASTS_ENABLED",
    ),
];

/// True, если пользователь выключил уведомления в настройках Windows.
pub fn windows_notifications_disabled() -> bool {
    if !cfg!(windows) {
        return false;
    }
    #[cfg(windows)]
    {
        use winreg::enums::HKEY_CURRENT_USER;
        use winreg::RegKey;

        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        for (path, name) in NOTIFY_OFF_KEYS {
            let Ok(key) = hkcu.open_subkey(path) else {
                continue;
            };
            let value = key
                .get_value::<u32, _>(name)
                .ok()
                .map(|value| value.to_string())
                .or_else(|| key.get_value::<String, _>(name).ok());
            if let Some(value) = value {
                if value.trim().parse::<i64>().ok() == Some(0) {
                    return true;
                }
            }
        }
    }
    false
}

/// Звук тоста выключен по умолчанию: пачка алертов не должна звенеть.
pub fn notify_sound_enabled() -> bool {
    let value = env::var("RB_TUI_NOTIFY_SOUND")
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    matches!(value.as_str(), "1" | "true" | "yes" | "on")
}

fn notify_windows_report(title: &str, message: &str) -> NotifyReport {
    let exe = find_executable("powershell").or_else(|| find_executable("pwsh"));
    let Some(exe) = exe else {
        return NotifyReport::new(false, "none", "PowerShell не найден");
    };
    if windows_notifications_disabled() {
        return NotifyReport::new(
            false,
            "none",
            "уведомления Windows выключены в настройках",
        );
    }
    let mut extra: HashMap<String, String> = env::vars().collect();
    extra.insert("RB_TUI_NOTIFY_TITLE".to_string(), title.to_string());
    extra.insert("RB_TUI_NOTIFY_MESSAGE".to_string(), message.to_string());
    extra.insert(
        "RB_TUI_NOTIFY_AUDIO".to_string(),
        if notify_sound_enabled() {
            String::new()
        } else {
            "<audio silent=\"true\"/>".to_string()
        },
    );
    let cmd = vec![
        exe.to_string_lossy().to_string(),
        "-NoProfile".to_string(),
        "-NonInteractive".to_string(),
        "-Command".to_string(),
        TOAST_SCRIPT.to_string(),
    ];
    let (_, out) = run_capture(&cmd, Duration::from_secs(10), Some(&extra));
    if out.contains("RB_TUI_TOAST=DELIVERED") {
        return NotifyReport::new(true, "toast", "тост показан");
    }
    if let Some((_, tail)) = out.split_once("RB_TUI_TOAST=ERROR") {
        let detail = tail
            .trim()
            .lines()
            .next()
            .unwrap_or("ошибка PowerShell");
        return NotifyReport::new(false, "none", detail);
    }
    NotifyReport::new(false, "none", "Windows не подтвердил показ тоста")
}

/// Как desktop_notify, но с причиной: `{ok, channel, detail}`.
pub fn desktop_notify_report(
    title: &str,
    message: &str,
    urgency: &str,
    system: Option<&str>,
) -> NotifyReport {
    let name = normalized_system(system);
    if name == "windows" {
        return notify_windows_report(title, message);
    }
    if name == "darwin" {
        let ok = notify_macos(title, message, urgency);
        return NotifyReport::new(
            ok,
            if ok { "osascript" } else { "none" },
            if ok {
                "уведомление показано"
            } else {
                "osascript недоступен"
            },
        );
    }
    let ok = notify_linux(title, message, urgency);
    NotifyReport::new(
        ok,
        if ok { "notify-send" } else { "none" },
        if ok {
            "уведомление показано"
        } else {
            "notify-send недоступен"
        },
    )
}

/// Резервный канал: одна строка в консоль.
pub fn console_alert(title: &str, message: &str) {
    let text = message.split_whitespace().collect::<Vec<_>>().join(" ");
    println!("  [алерт] {title}: {text}");
}

/// Desktop-уведомление средствами текущей ОС. True при успехе.
pub fn desktop_notify(title: &str, message: &str, urgency: &str, system: Option<&str>) -> bool {
    let report = desktop_notify_report(title, message, urgency, system);
    if !report.ok {
        debug::warn(
            "alerts",
            "desktop-уведомление не показано",
            &[
                ("channel", &report.channel),
                ("detail", &report.detail),
                ("title", title),
            ],
        );
        console_alert(title, message);
    }
    report.ok
}

/// Что проверить, если уведомление не ушло.
pub fn notify_hint(system: Option<&str>) -> &'static str {
    let name = normalized_system(system);
    if name == "windows" {
        return "Параметры → Система → Уведомления: включи уведомления и выключи \
«Не беспокоить», проверь доступность PowerShell";
    }
    if name == "darwin" {
        return "разреши уведомления для Терминала в Настройках macOS";
    }
    "проверь notify-send и права на DBus"
}

/// Диагностика уведомлений для `--test-notify`: отчёт, а не голый bool.
pub fn test_notify(system: Option<&str>) -> NotifyReport {
    desktop_notify_report(
        "rb-tui: проверка уведомлений",
        "Если ты это видишь - desktop-уведомления работают.",
        "normal",
        system,
    )
}

fn digest_lines(lines: &[String]) -> Vec<String> {
    if lines.len() > MAX_DIGEST_LINES {
        let hidden = lines.len() - MAX_DIGEST_LINES + 1;
        let mut clipped: Vec<String> = lines[..MAX_DIGEST_LINES - 1].to_vec();
        clipped.push(format!("... и ещё {hidden}"));
        clipped
    } else {
        lines.to_vec()
    }
}

fn digest_with<F>(title: &str, lines: &[String], urgency: &str, mut notify: F) -> bool
where
    F: FnMut(&str, &str, &str) -> bool,
{
    if lines.is_empty() {
        return false;
    }
    let clipped = digest_lines(lines);
    let body = clipped.join("\n");
    notify(title, &body, urgency)
}

/// Один тост на пачку событий: тело не должно быть длиннее экрана.
pub fn digest(title: &str, lines: &[String], urgency: &str) -> bool {
    digest_with(title, lines, urgency, |title, body, urgency| {
        desktop_notify(title, body, urgency, None)
    })
}

fn load_alerted(state_path: &Path) -> Map<String, Value> {
    match fs::read_to_string(state_path) {
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(Value::Object(map)) => map,
            Ok(_) => Map::new(),
            Err(error) => {
                debug::error(
                    "alerts",
                    "не прочитал alerts-state.json",
                    &[("error", &error.to_string())],
                );
                Map::new()
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Map::new(),
        Err(error) => {
            debug::error(
                "alerts",
                "не прочитал alerts-state.json",
                &[("error", &error.to_string())],
            );
            Map::new()
        }
    }
}

fn save_alerted(state_path: &Path, data: &Map<String, Value>) {
    let text = match serde_json::to_string_pretty(&Value::Object(data.clone())) {
        Ok(text) => text,
        Err(error) => {
            debug::error(
                "alerts",
                "не записал alerts-state.json",
                &[("error", &error.to_string())],
            );
            return;
        }
    };
    if let Err(error) = atomic_write(state_path, &text) {
        debug::error(
            "alerts",
            "не записал alerts-state.json",
            &[("error", &error.to_string())],
        );
    }
}

/// Пора ли уведомлять по ключу (без записи отметки), как `_notify_allowed`.
pub fn notify_allowed(state_path: &Path, key: &str, hours: u32) -> bool {
    let now = now_seconds();
    let data = load_alerted(state_path);
    let cutoff = now - 30.0 * 86400.0;
    let last = data
        .get(key)
        .and_then(Value::as_f64)
        .filter(|stamp| *stamp >= cutoff)
        .unwrap_or(0.0);
    now - last >= hours as f64 * 3600.0
}

/// Запомнить показанные уведомления: только после успешного тоста.
pub fn mark_notified(state_path: &Path, keys: &[String]) {
    if keys.is_empty() {
        return;
    }
    let now = now_seconds();
    let data = load_alerted(state_path);
    let cutoff = now - 30.0 * 86400.0;
    let mut filtered = Map::new();
    for (name, value) in data {
        if let Some(stamp) = value.as_f64() {
            if stamp >= cutoff {
                filtered.insert(name, Value::from(stamp));
            }
        }
    }
    for key in keys {
        filtered.insert(key.clone(), Value::from(now));
    }
    save_alerted(state_path, &filtered);
}

/// Не повторять один и тот же алерт чаще, чем раз в N часов.
pub fn should_notify(state_path: &Path, key: &str, hours: u32) -> bool {
    if !notify_allowed(state_path, key, hours) {
        return false;
    }
    mark_notified(state_path, &[key.to_string()]);
    true
}

fn fresh_models(state_path: &Path, new_models: &[String]) -> Vec<String> {
    let mut fresh = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for mid in new_models {
        let key = format!("new:{mid}");
        if seen.contains(&key) {
            continue;
        }
        if notify_allowed(state_path, &key, NEW_MODEL_DEDUP_HOURS) {
            seen.push(key);
            fresh.push(mid.clone());
        }
    }
    fresh
}

fn notify_new_models_with<F>(state_path: &Path, new_models: &[String], notify: F) -> bool
where
    F: FnMut(&str, &str, &str) -> bool,
{
    let fresh = fresh_models(state_path, new_models);
    if fresh.is_empty() {
        return false;
    }
    let lines: Vec<String> = fresh.iter().map(|mid| format!("+ {mid}")).collect();
    let title = format!("ReformBoss: новых моделей {}", fresh.len());
    let ok = digest_with(&title, &lines, "normal", notify);
    if ok {
        let keys: Vec<String> = fresh.iter().map(|mid| format!("new:{mid}")).collect();
        mark_notified(state_path, &keys);
    }
    ok
}

/// Уведомить о появлении новых моделей одним тостом.
pub fn notify_new_models(paths: &AppPaths, new_models: &[String]) -> bool {
    notify_new_models_with(&paths.alerts_state(), new_models, |title, body, urgency| {
        desktop_notify(title, body, urgency, None)
    })
}

/// Уведомить, что модель стала dead.
pub fn notify_dead_model(model_id: &str, system: Option<&str>) -> bool {
    desktop_notify(
        &format!("⚠ ReformBoss: {model_id} недоступна"),
        &format!("Модель перестала отвечать. Проверь статус: rb-tui stats info {model_id}"),
        "critical",
        system,
    )
}

fn dead_models(state_path: &Path, metrics: &Metrics) -> Vec<String> {
    let mut dead = Vec::new();
    for (mid, hist) in metrics {
        if metrics::model_status(metrics, mid) != "dead" {
            continue;
        }
        let ok_old = if hist.len() > 5 {
            let older = &hist[..hist.len() - 5];
            older
                .iter()
                .filter(|h| h.get("status").and_then(Value::as_str) == Some("OK"))
                .count()
        } else {
            0
        };
        let ok_recent = if hist.is_empty() {
            0
        } else {
            let tail = &hist[hist.len().saturating_sub(5)..];
            tail.iter()
                .filter(|h| h.get("status").and_then(Value::as_str) == Some("OK"))
                .count()
        };
        if ok_old > 3
            && ok_recent == 0
            && notify_allowed(state_path, &format!("dead:{mid}"), 24)
        {
            dead.push(mid.clone());
        }
    }
    dead
}

fn notify_stable_to_dead_with<F>(state_path: &Path, metrics: &Metrics, notify: F) -> bool
where
    F: FnMut(&str, &str, &str) -> bool,
{
    let dead = dead_models(state_path, metrics);
    if dead.is_empty() {
        return false;
    }
    let lines: Vec<String> = dead
        .iter()
        .map(|mid| format!("✕ {mid}: перестала отвечать"))
        .collect();
    let title = format!("ReformBoss: моделей недоступно {}", dead.len());
    digest_with(&title, &lines, "critical", notify)
}

/// Сводка по stable-моделям, которые стали dead (один тост).
pub fn notify_stable_to_dead(paths: &AppPaths, metrics: &Metrics) -> bool {
    notify_stable_to_dead_with(
        &paths.alerts_state(),
        metrics,
        |title, body, urgency| desktop_notify(title, body, urgency, None),
    )
}

fn anomaly_key(anomaly: &Value) -> String {
    let kind = anomaly
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("");
    let model = anomaly
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("");
    if kind == "fingerprint_change" {
        let from = anomaly.get("from").and_then(Value::as_str).unwrap_or("None");
        let to = anomaly.get("to").and_then(Value::as_str).unwrap_or("None");
        format!("fp:{model}:{from}:{to}")
    } else {
        format!("{kind}:{model}")
    }
}

fn py_float(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{value:.1}")
    } else {
        format!("{value}")
    }
}

fn anomaly_events(
    state_path: &Path,
    metrics: &Metrics,
    dedup_hours: u32,
) -> Vec<(String, String, bool)> {
    let mut events = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for anomaly in metrics::find_anomalies(metrics) {
        let key = anomaly_key(&anomaly);
        if seen.contains(&key) || !notify_allowed(state_path, &key, dedup_hours) {
            continue;
        }
        seen.push(key.clone());
        let model = anomaly
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("");
        let kind = anomaly
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("");
        let line = match kind {
            "ttft_spike" => Some((
                format!(
                    "{model}: TTFT вырос {}x ({}s → {}s)",
                    anomaly["ratio"], anomaly["avg_older"], anomaly["avg_recent"]
                ),
                true,
            )),
            "tts_spike" => Some((
                format!(
                    "{model}: TTS вырос {}x ({}s → {}s)",
                    anomaly["ratio"], anomaly["avg_older"], anomaly["avg_recent"]
                ),
                false,
            )),
            "tps_drop" => Some((
                format!(
                    "{model}: TPS упал {}x ({} → {} tok/s)",
                    anomaly["ratio"], anomaly["avg_older"], anomaly["avg_recent"]
                ),
                true,
            )),
            "success_drop" => {
                let older = anomaly["older_rate"].as_f64().unwrap_or(0.0) * 100.0;
                let recent = anomaly["recent_rate"].as_f64().unwrap_or(0.0) * 100.0;
                Some((
                    format!(
                        "{model}: Success rate упал ({}% → {}%)",
                        py_float(older),
                        py_float(recent)
                    ),
                    false,
                ))
            }
            "fingerprint_change" => Some((
                format!(
                    "{model}: сменился fingerprint {} → {}",
                    anomaly["from"], anomaly["to"]
                ),
                true,
            )),
            _ => None,
        };
        if let Some((line, critical)) = line {
            events.push((key, line, critical));
        }
    }
    events
}

fn notify_anomalies_with<F>(
    state_path: &Path,
    metrics: &Metrics,
    dedup_hours: u32,
    notify: F,
) -> bool
where
    F: FnMut(&str, &str, &str) -> bool,
{
    let events = anomaly_events(state_path, metrics, dedup_hours);
    if events.is_empty() {
        return false;
    }
    let critical = events.iter().any(|(_, _, flag)| *flag);
    let keys: Vec<String> = events.iter().map(|(key, _, _)| key.clone()).collect();
    let lines: Vec<String> = events.into_iter().map(|(_, line, _)| line).collect();
    let title = format!("ReformBoss: аномалий {}", lines.len());
    let ok = digest_with(
        &title,
        &lines,
        if critical { "critical" } else { "normal" },
        notify,
    );
    if ok {
        mark_notified(state_path, &keys);
    }
    ok
}

/// Сводка аномалий одним тостом, без повторов каждый запуск.
pub fn notify_anomalies(
    paths: &AppPaths,
    metrics: Option<&Metrics>,
    dedup_hours: u32,
) -> bool {
    let loaded;
    let metrics = match metrics {
        Some(metrics) => metrics,
        None => {
            loaded = metrics::load_metrics(&paths.metrics_history());
            &loaded
        }
    };
    notify_anomalies_with(
        &paths.alerts_state(),
        metrics,
        dedup_hours,
        |title, body, urgency| desktop_notify(title, body, urgency, None),
    )
}

fn notify_changes_with<F>(
    state_path: &Path,
    new_models: &[String],
    metrics: Option<&Metrics>,
    notify: F,
) -> bool
where
    F: FnMut(&str, &str, &str) -> bool,
{
    let mut lines: Vec<String> = Vec::new();
    let mut keys: Vec<String> = Vec::new();
    let fresh = fresh_models(state_path, new_models);
    if !fresh.is_empty() {
        keys.extend(fresh.iter().map(|mid| format!("new:{mid}")));
        let shown = fresh.iter().take(5);
        lines.extend(shown.map(|mid| format!("+ {mid}")));
        if fresh.len() > 5 {
            lines.push(format!("+ ещё {} новых", fresh.len() - 5));
        }
    }

    let mut critical = false;
    if let Some(metrics) = metrics {
        if !metrics.is_empty() {
            let dead = dead_models(state_path, metrics);
            if !dead.is_empty() {
                keys.extend(dead.iter().map(|mid| format!("dead:{mid}")));
                critical = true;
                lines.extend(dead.iter().map(|mid| format!("✕ {mid}: перестала отвечать")));
            }
            let events = anomaly_events(state_path, metrics, DEDUP_HOURS);
            if !events.is_empty() {
                keys.extend(events.iter().map(|(key, _, _)| key.clone()));
                critical = critical || events.iter().any(|(_, _, flag)| *flag);
                lines.extend(events.iter().map(|(_, line, _)| line.clone()));
            }
        }
    }

    if lines.is_empty() {
        return false;
    }
    let title = format!("ReformBoss: событий {}", lines.len());
    let ok = digest_with(
        &title,
        &lines,
        if critical { "critical" } else { "normal" },
        notify,
    );
    if ok {
        mark_notified(state_path, &keys);
    }
    ok
}

/// Один тост на весь цикл sync: новые, умершие и аномалии сразу.
pub fn notify_changes(
    paths: &AppPaths,
    new_models: &[String],
    metrics: Option<&Metrics>,
) -> bool {
    let loaded;
    let metrics = match metrics {
        Some(metrics) => metrics,
        None => {
            loaded = metrics::load_metrics(&paths.metrics_history());
            &loaded
        }
    };
    notify_changes_with(
        &paths.alerts_state(),
        new_models,
        Some(metrics),
        |title, body, urgency| desktop_notify(title, body, urgency, None),
    )
}

fn hostname(url: &str) -> String {
    let Some((_, rest)) = url.split_once("://") else {
        return String::new();
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = host_port.split(':').next().unwrap_or(host_port);
    host.trim().to_lowercase()
}

/// Определить формат payload по хосту.
pub fn webhook_format(url: &str) -> &'static str {
    let host = hostname(url);
    if host.is_empty() {
        return "generic";
    }
    for (format, domain) in WEBHOOK_DOMAINS {
        if host == domain || host.ends_with(&format!(".{domain}")) {
            return format;
        }
    }
    "generic"
}

/// Отправить сводку на вебхук с парой повторов.
pub fn send_webhook(url: &str, payload: &Value, retries: u32) -> bool {
    if let Err(error) = http::check_url(url) {
        debug::warn(
            "alerts",
            "некорректный адрес вебхука",
            &[("error", &error.to_string())],
        );
        return false;
    }
    send_webhook_with(
        url,
        payload,
        retries,
        |url, payload| http::post_json(url, &[("Content-Type", "application/json")], payload, Duration::from_secs(10)).map(|_| ()),
        |seconds| thread::sleep(Duration::from_secs_f64(seconds)),
    )
}

fn send_webhook_with<P, S>(
    url: &str,
    payload: &Value,
    retries: u32,
    mut post: P,
    mut sleep: S,
) -> bool
where
    P: FnMut(&str, &Value) -> Result<(), http::HttpError>,
    S: FnMut(f64),
{
    let mut last_error: Option<String> = None;
    for attempt in 0..=retries {
        match post(url, payload) {
            Ok(()) => return true,
            Err(error) => {
                last_error = Some(error.to_string());
                if attempt < retries {
                    sleep(0.5 * (attempt as f64 + 1.0));
                }
            }
        }
    }
    debug::error(
        "alerts",
        "вебхук не принял сводку",
        &[(
            "error",
            last_error.as_deref().unwrap_or("неизвестная ошибка"),
        )],
    );
    false
}

/// Сформировать payload для Slack / Discord / generic.
pub fn build_webhook_payload(metrics: &Metrics, fmt: &str) -> Value {
    let all_models: Vec<&String> = metrics.keys().collect();
    let ok_count = all_models
        .iter()
        .filter(|mid| metrics::model_status(metrics, mid) == "stable")
        .count();
    let dead_count = all_models
        .iter()
        .filter(|mid| metrics::model_status(metrics, mid) == "dead")
        .count();
    let anomalies = metrics::find_anomalies(metrics);
    let hs = metrics::health_score(metrics);

    let mut lines = vec![
        format!("🤖 ReformBoss: {} моделей", all_models.len()),
        format!("✅ stable: {ok_count} · ❌ dead: {dead_count} · health: {hs}/100"),
    ];
    for anomaly in anomalies.iter().take(5) {
        let model = anomaly
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("");
        let kind = anomaly
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("");
        match kind {
            "fingerprint_change" => {
                lines.push(format!("⚠ {model}: сменился fingerprint"));
            }
            "tps_drop" => {
                lines.push(format!(
                    "⚠ {model}: TPS {} → {}",
                    anomaly["avg_older"], anomaly["avg_recent"]
                ));
            }
            "ttft_spike" => {
                lines.push(format!("⚠ {model}: TTFT ×{}", anomaly["ratio"]));
            }
            "tts_spike" => {
                lines.push(format!("⚠ {model}: TTS ×{}", anomaly["ratio"]));
            }
            "success_drop" => {
                let older = anomaly["older_rate"].as_f64().unwrap_or(0.0) * 100.0;
                let recent = anomaly["recent_rate"].as_f64().unwrap_or(0.0) * 100.0;
                lines.push(format!(
                    "⚠ {model}: success {}% → {}%",
                    py_float(older),
                    py_float(recent)
                ));
            }
            _ => {}
        }
    }
    let text = lines.join("\n");

    if fmt == "discord" {
        return json!({"content": text});
    }
    let mut payload = Map::new();
    payload.insert("text".to_string(), Value::String(text.clone()));
    if fmt == "slack" {
        payload.insert(
            "blocks".to_string(),
            json!([
                {
                    "type": "header",
                    "text": {"type": "plain_text", "text": "🤖 ReformBoss Daily Report"},
                },
                {
                    "type": "section",
                    "text": {"type": "mrkdwn", "text": text},
                }
            ]),
        );
    }
    Value::Object(payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok_entry() -> Value {
        json!({
            "ts": "2026-01-01 00:00",
            "status": "OK",
            "ttft": 1.0,
            "total_time": 1.0,
            "tokens": 3,
        })
    }

    fn entry_with(pairs: &[(&str, Value)]) -> Value {
        let mut object = ok_entry().as_object().cloned().unwrap_or_default();
        for (key, value) in pairs {
            object.insert((*key).to_string(), value.clone());
        }
        Value::Object(object)
    }

    fn data_with(entries: Vec<Value>) -> Metrics {
        let mut data = Metrics::new();
        data.insert("m".to_string(), entries);
        data
    }

    #[test]
    fn dedup_window_works() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("alerts.json");
        assert!(should_notify(&path, "k", 1));
        assert!(!should_notify(&path, "k", 1));
        assert!(should_notify(&path, "other", 1));
    }

    #[test]
    fn notify_anomalies_is_deduplicated() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("alerts.json");
        let data = data_with(vec![
            entry_with(&[("ttft", json!(1.0))]),
            entry_with(&[("ttft", json!(1.0))]),
            entry_with(&[("ttft", json!(1.0))]),
            entry_with(&[("ttft", json!(5.0))]),
        ]);
        let mut calls = 0;
        let mut notify = |_title: &str, _body: &str, _urgency: &str| {
            calls += 1;
            true
        };
        assert!(notify_anomalies_with(&path, &data, DEDUP_HOURS, &mut notify));
        assert!(!notify_anomalies_with(&path, &data, DEDUP_HOURS, &mut notify));
        assert_eq!(calls, 1);
    }

    #[test]
    fn notify_changes_batches_everything_into_one_toast() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("alerts.json");
        let data = data_with(vec![
            entry_with(&[("ttft", json!(1.0))]),
            entry_with(&[("ttft", json!(1.0))]),
            entry_with(&[("ttft", json!(1.0))]),
            entry_with(&[("ttft", json!(5.0))]),
        ]);
        let mut captured: Vec<(String, String, String)> = Vec::new();
        let ok = notify_changes_with(
            &path,
            &["deepseek-v4.1-flash".to_string()],
            Some(&data),
            |title, body, urgency| {
                captured.push((title.to_string(), body.to_string(), urgency.to_string()));
                true
            },
        );
        assert!(ok);
        assert_eq!(captured.len(), 1);
        let (title, body, urgency) = &captured[0];
        assert!(title.contains("событий"));
        assert!(body.contains("+ deepseek-v4.1-flash"));
        assert!(body.contains("TTFT"));
        assert_eq!(urgency, "critical");
    }

    #[test]
    fn new_models_are_not_repeated() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("alerts.json");
        let mut calls = 0;
        let mut notify = |_title: &str, _body: &str, _urgency: &str| {
            calls += 1;
            true
        };
        assert!(notify_new_models_with(
            &path,
            &["a".to_string()],
            &mut notify
        ));
        assert!(!notify_new_models_with(
            &path,
            &["a".to_string()],
            &mut notify
        ));
        assert_eq!(calls, 1);
    }

    #[test]
    fn digest_is_clipped() {
        let lines: Vec<String> = (0..20).map(|n| format!("строка {n}")).collect();
        let mut body = String::new();
        let mut notify = |_title: &str, text: &str, _urgency: &str| {
            body = text.to_string();
            true
        };
        assert!(digest_with("t", &lines, "normal", &mut notify));
        assert!(body.lines().count() <= MAX_DIGEST_LINES);
        assert!(body.contains("и ещё"));
    }

    #[test]
    fn webhook_formats_have_text() {
        let data = data_with(vec![ok_entry()]);
        for fmt in ["slack", "discord", "generic"] {
            let payload = build_webhook_payload(&data, fmt);
            let text = payload
                .get("text")
                .or_else(|| payload.get("content"))
                .and_then(Value::as_str)
                .unwrap_or("");
            assert!(!text.is_empty(), "{fmt}");
        }
        assert!(build_webhook_payload(&data, "slack")
            .get("blocks")
            .is_some());
    }

    #[test]
    fn webhook_format_is_host_based() {
        assert_eq!(webhook_format("https://hooks.slack.com/x"), "slack");
        assert_eq!(
            webhook_format("https://discord.com/api/webhooks/x"),
            "discord"
        );
        assert_eq!(webhook_format("https://example.com/hook"), "generic");
        assert_eq!(
            webhook_format("https://api.telegram.org/bot1/sendMessage"),
            "telegram"
        );
        assert_eq!(
            webhook_format("https://discordapp.com/api/webhooks/x"),
            "discord"
        );
        assert_eq!(
            webhook_format("https://example.com/?next=slack.com"),
            "generic"
        );
        assert_eq!(webhook_format("https://example.com/telegram"), "generic");
        assert_eq!(
            webhook_format("https://slack.com.evil.example/x"),
            "generic"
        );
        assert_eq!(webhook_format("https://notdiscord.com/x"), "generic");
        assert_eq!(webhook_format(""), "generic");
    }

    #[test]
    fn send_webhook_rejects_file_scheme() {
        assert!(!send_webhook(
            "file:///etc/passwd",
            &json!({"text": "x"}),
            0
        ));
    }

    #[test]
    fn send_webhook_retries() {
        let tmp = tempfile::tempdir().unwrap();
        let _ = tmp;
        let mut calls = 0;
        let mut sleeps = Vec::new();
        let ok = send_webhook_with(
            "https://example.com",
            &json!({"text": "x"}),
            2,
            |_, _| {
                calls += 1;
                if calls < 3 {
                    Err(http::HttpError::transport("network"))
                } else {
                    Ok(())
                }
            },
            |seconds| sleeps.push(seconds),
        );
        assert!(ok);
        assert_eq!(calls, 3);
        assert_eq!(sleeps, vec![0.5, 1.0]);
    }

    #[test]
    fn success_drop_uses_percentages() {
        let mut entries: Vec<Value> = vec![ok_entry(); 5];
        entries.extend(vec![entry_with(&[("status", json!("ERR"))]); 5]);
        let data = data_with(entries);
        let payload = build_webhook_payload(&data, "generic");
        let text = payload["text"].as_str().unwrap();
        assert!(text.contains("success 100.0% → 0.0%"), "{text}");

        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("alerts.json");
        let mut body = String::new();
        let mut notify = |_title: &str, text: &str, _urgency: &str| {
            body = text.to_string();
            true
        };
        notify_anomalies_with(&path, &data, DEDUP_HOURS, &mut notify);
        assert!(body.contains("100.0% → 0.0%"), "{body}");
    }

    #[test]
    fn fingerprint_anomaly_has_message() {
        let data = data_with(vec![
            entry_with(&[("fp", json!("a"))]),
            entry_with(&[("fp", json!("a"))]),
            entry_with(&[
                ("fp", json!("b")),
                ("fp_changed", json!({"from": "a", "to": "b"})),
            ]),
            entry_with(&[("fp", json!("b"))]),
        ]);
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("alerts.json");
        let mut body = String::new();
        let mut notify = |_title: &str, text: &str, _urgency: &str| {
            body = text.to_string();
            true
        };
        notify_anomalies_with(&path, &data, DEDUP_HOURS, &mut notify);
        assert!(body.to_lowercase().contains("fingerprint"), "{body}");
    }

    #[test]
    fn hints_differ_per_os() {
        let hints = [
            notify_hint(Some("Windows")),
            notify_hint(Some("Darwin")),
            notify_hint(Some("Linux")),
        ];
        assert_ne!(hints[0], hints[1]);
        assert_ne!(hints[1], hints[2]);
        assert_ne!(hints[0], hints[2]);
    }

    #[test]
    fn digest_truncation_places_marker_last() {
        let lines: Vec<String> = (0..20).map(|n| format!("строка {n}")).collect();
        let clipped = digest_lines(&lines);
        assert_eq!(clipped.len(), MAX_DIGEST_LINES);
        assert_eq!(clipped[MAX_DIGEST_LINES - 1], "... и ещё 13");
    }
}
