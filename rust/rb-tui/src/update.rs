//! Обновление standalone-бинарника из GitHub Releases.
//!
//! Порт `rb_tui/update.py`: semver-сравнение, выбор ассета по ОС и
//! архитектуре, проверка sha256, распаковка zip/tar.gz и подмена файла.
//! Обновление возможно только по https: имя репозитория и адреса ассетов
//! приходят из сети, поэтому http и прочие схемы отклоняются до запроса.
//!
//! Ошибки несут текст для пользователя: [`UpdateError`] печатается CLI как
//! есть, без traceback.

use std::collections::BTreeMap;
use std::env;
use std::fmt;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::app::AppPaths;
use crate::debug;
use crate::http;
use crate::utils;

pub const DEFAULT_REPO: &str = "JeySerYT/rb-cli";
pub const TIMEOUT_SECS: u64 = 60;
pub const DEFAULT_CHECK_TTL: u64 = 3600;
pub const CHECK_TIMEOUT_SECS: u64 = 3;
/// GitHub отклоняет слишком длинные описания релизов, но здесь только API.
const GITHUB_ACCEPT: &str = "application/vnd.github+json";

fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Обновление невозможно; сообщение предназначено пользователю.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateError {
    pub message: String,
}

impl UpdateError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for UpdateError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.message)
    }
}

impl std::error::Error for UpdateError {}

/// Репозиторий релизов: `RB_TUI_REPO` перебивает значение по умолчанию.
pub fn repo() -> String {
    env::var("RB_TUI_REPO").unwrap_or_else(|_| DEFAULT_REPO.to_string())
}

/// Имя релизного архива под текущую ОС и архитектуру.
pub fn asset_name(system: Option<&str>, machine: Option<&str>) -> Result<String, UpdateError> {
    let system = system
        .map(|value| value.to_lowercase())
        .unwrap_or_else(|| std::env::consts::OS.to_string());
    let machine = machine
        .map(|value| value.to_lowercase())
        .unwrap_or_else(|| std::env::consts::ARCH.to_string());

    let os_name = match system.as_str() {
        "linux" => "linux",
        "darwin" | "macos" => "darwin",
        "windows" | "win32" => "windows",
        other => return Err(UpdateError::new(format!("неподдерживаемая ОС: {other}"))),
    };

    let arch = match machine.as_str() {
        "x86_64" | "amd64" => "x86_64",
        "aarch64" | "arm64" => "arm64",
        other => {
            return Err(UpdateError::new(format!(
                "неподдерживаемая архитектура: {other}"
            )))
        }
    };

    // Windows на ARM запускает x64-сборку через эмуляцию: отдельного архива нет.
    let arch = if os_name == "windows" && arch == "arm64" {
        "x86_64"
    } else {
        arch
    };
    let extension = if os_name == "windows" {
        "zip"
    } else {
        "tar.gz"
    };
    Ok(format!("rb-tui-{os_name}-{arch}.{extension}"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Ident {
    Number(u64),
    Text(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Semver {
    major: u64,
    minor: u64,
    patch: u64,
    prerelease: Vec<Ident>,
}

fn version_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?$").expect("шаблон версии")
    })
}

/// SemVer в структуру для сравнения. Ведущая `v` не мешает.
fn parse_version(value: &str) -> Result<Semver, UpdateError> {
    let text = value.trim();
    let text = text.strip_prefix('v').unwrap_or(text);
    let captures = version_re().captures(text).ok_or_else(|| {
        let shown = if text.is_empty() { "пусто" } else { text };
        UpdateError::new(format!("непонятная версия: {shown}"))
    })?;
    let number = |index: usize| -> Result<u64, UpdateError> {
        captures[index]
            .parse::<u64>()
            .map_err(|_| UpdateError::new(format!("непонятная версия: {}", &captures[index])))
    };
    let prerelease = captures
        .get(4)
        .map(|part| {
            part.as_str()
                .split('.')
                .map(|item| match item.parse::<u64>() {
                    Ok(number) => Ident::Number(number),
                    Err(_) => Ident::Text(item.to_string()),
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(Semver {
        major: number(1)?,
        minor: number(2)?,
        patch: number(3)?,
        prerelease,
    })
}

fn compare_prerelease(left: &[Ident], right: &[Ident]) -> std::cmp::Ordering {
    use std::cmp::Ordering;

    for (a, b) in left.iter().zip(right.iter()) {
        let order = match (a, b) {
            (Ident::Number(x), Ident::Number(y)) => x.cmp(y),
            // Числовой идентификатор всегда младше буквенного, как в SemVer.
            (Ident::Number(_), Ident::Text(_)) => Ordering::Less,
            (Ident::Text(_), Ident::Number(_)) => Ordering::Greater,
            (Ident::Text(x), Ident::Text(y)) => x.cmp(y),
        };
        if order != Ordering::Equal {
            return order;
        }
    }
    left.len().cmp(&right.len())
}

/// `true`, если `latest` новее `current`. Релиз выше pre-release.
pub fn is_newer(latest: &str, current: &str) -> Result<bool, UpdateError> {
    let left = parse_version(latest)?;
    let right = parse_version(current)?;
    let left_core = (left.major, left.minor, left.patch);
    let right_core = (right.major, right.minor, right.patch);
    if left_core != right_core {
        return Ok(left_core > right_core);
    }
    match (left.prerelease.is_empty(), right.prerelease.is_empty()) {
        (true, true) => Ok(false),
        (true, false) => Ok(true),
        (false, true) => Ok(false),
        (false, false) => {
            Ok(compare_prerelease(&left.prerelease, &right.prerelease)
                == std::cmp::Ordering::Greater)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub archive_url: String,
    pub checksum_url: String,
}

fn https_only(url: &str) -> Result<(), UpdateError> {
    let text = url.trim();
    let scheme = text
        .split_once("://")
        .map(|(scheme, _)| scheme.to_lowercase())
        .unwrap_or_default();
    if scheme != "https" {
        return Err(UpdateError::new(format!(
            "разрешён только https, а не {text:?}"
        )));
    }
    http::check_url(text)
        .map_err(|error| UpdateError::new(format!("некорректный адрес: {error}")))?;
    Ok(())
}

/// Последний релиз: версия, адрес архива и адрес контрольной суммы.
pub fn fetch_latest(timeout: Duration) -> Result<Release, UpdateError> {
    let headers = [("Accept", GITHUB_ACCEPT)];
    let latest_url = format!("https://api.github.com/repos/{}/releases/latest", repo());
    let data: Value = match http::get_json(&latest_url, &headers, timeout) {
        Ok(value) => value,
        Err(error) if error.is_status(404) => {
            // Проект с одними бетами не имеет /latest: берём первый из списка.
            let list_url = format!(
                "https://api.github.com/repos/{}/releases?per_page=1",
                repo()
            );
            let releases: Value =
                http::get_json(&list_url, &headers, timeout).map_err(|error| {
                    UpdateError::new(format!("не удалось получить список релизов: {error}"))
                })?;
            match releases.as_array().and_then(|items| items.first()).cloned() {
                Some(value) => value,
                None => {
                    return Err(UpdateError::new(format!(
                        "у {} нет опубликованных релизов",
                        repo()
                    )))
                }
            }
        }
        Err(error) => {
            if let Some(code) = error.status {
                return Err(UpdateError::new(format!("GitHub API ответил HTTP {code}")));
            }
            return Err(UpdateError::new(format!(
                "не удалось проверить обновления: {error}"
            )));
        }
    };

    let release_version = data
        .get("tag_name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let mut assets: BTreeMap<String, String> = BTreeMap::new();
    if let Some(items) = data.get("assets").and_then(Value::as_array) {
        for asset in items {
            if let (Some(name), Some(url)) = (
                asset.get("name").and_then(Value::as_str),
                asset.get("browser_download_url").and_then(Value::as_str),
            ) {
                assets.insert(name.to_string(), url.to_string());
            }
        }
    }

    let name = asset_name(None, None)?;
    let Some(archive_url) = assets.get(&name) else {
        return Err(UpdateError::new(format!(
            "в релизе {release_version} нет файла {name}"
        )));
    };
    let checksum_name = format!("{name}.sha256");
    let Some(checksum_url) = assets.get(&checksum_name) else {
        return Err(UpdateError::new(format!(
            "в релизе {release_version} нет {checksum_name} – обновление отменено"
        )));
    };
    https_only(archive_url)?;
    https_only(checksum_url)?;
    Ok(Release {
        version: release_version,
        archive_url: archive_url.clone(),
        checksum_url: checksum_url.clone(),
    })
}

fn read_cache(path: &Path) -> Map<String, Value> {
    let Ok(text) = fs::read_to_string(path) else {
        return Map::new();
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

fn save_cache(path: &Path, payload: &Value) -> io::Result<()> {
    let text = serde_json::to_string(payload)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    utils::atomic_write(path, &text)
}

fn now_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs_f64())
        .unwrap_or(0.0)
}

fn ttl_from_env() -> u64 {
    match env::var("RB_TUI_UPDATE_TTL") {
        Ok(raw) if !raw.trim().is_empty() => match raw.trim().parse::<i64>() {
            Ok(value) => value.max(0) as u64,
            Err(_) => DEFAULT_CHECK_TTL,
        },
        _ => DEFAULT_CHECK_TTL,
    }
}

/// Проверить обновление с кешем. `None` – обновлений нет или сеть недоступна.
///
/// Результат живёт TTL (по умолчанию час), чтобы не упираться в лимит GitHub
/// API при частых запусках. Неудачная проверка тоже кешируется: офлайн-запуск
/// не должен каждый раз ждать таймаут. `RB_TUI_UPDATE_TTL=0` проверяет каждый
/// раз, `RB_TUI_NO_UPDATE_CHECK=1` отключает проверку полностью.
pub fn check_cached(paths: &AppPaths, ttl: Option<u64>, timeout: Duration) -> Option<String> {
    let disabled = env::var("RB_TUI_NO_UPDATE_CHECK")
        .map(|value| !value.is_empty())
        .unwrap_or(false);
    check_cached_with(paths, ttl, timeout, disabled)
}

fn check_cached_with(
    paths: &AppPaths,
    ttl: Option<u64>,
    timeout: Duration,
    disabled: bool,
) -> Option<String> {
    if disabled {
        return None;
    }
    let ttl = ttl.unwrap_or_else(ttl_from_env);
    let path = paths.update_check();
    let data = read_cache(&path);
    let checked_at = data.get("checked_at").and_then(Value::as_f64);
    let same_version = data.get("current").and_then(Value::as_str) == Some(version());
    let fresh = checked_at
        .map(|stamp| now_seconds() - stamp < ttl as f64)
        .unwrap_or(false)
        && same_version;
    if fresh {
        let newer = data.get("newer").and_then(Value::as_bool).unwrap_or(false);
        return if newer {
            data.get("latest")
                .and_then(Value::as_str)
                .map(str::to_string)
        } else {
            None
        };
    }

    match fetch_latest(timeout) {
        Ok(release) => {
            let latest = release.version.trim_start_matches('v').to_string();
            let newer = match is_newer(&release.version, version()) {
                Ok(newer) => newer,
                Err(error) => {
                    debug::warn(
                        "update",
                        "версия релиза не разобрана",
                        &[("error", &error.to_string())],
                    );
                    false
                }
            };
            let payload = serde_json::json!({
                "checked_at": now_seconds(),
                "current": version(),
                "latest": latest,
                "newer": newer,
            });
            if let Err(error) = save_cache(&path, &payload) {
                debug::warn(
                    "update",
                    "кеш проверки не записан",
                    &[("error", &error.to_string())],
                );
            }
            if newer {
                Some(latest)
            } else {
                None
            }
        }
        Err(error) => {
            debug::warn(
                "update",
                "проверка обновления не удалась",
                &[("error", &error.to_string())],
            );
            let payload = serde_json::json!({
                "checked_at": now_seconds(),
                "current": version(),
                "latest": if same_version {
                    data.get("latest").cloned().unwrap_or(Value::Null)
                } else {
                    Value::Null
                },
                "newer": same_version
                    && data.get("newer").and_then(Value::as_bool).unwrap_or(false),
                "error": error.message.chars().take(200).collect::<String>(),
            });
            if let Err(error) = save_cache(&path, &payload) {
                debug::warn(
                    "update",
                    "кеш неудачной проверки не записан",
                    &[("error", &error.to_string())],
                );
            }
            None
        }
    }
}

/// Скачать url в dest, вернуть количество байт.
pub fn download(url: &str, dest: &Path) -> Result<u64, UpdateError> {
    https_only(url)?;
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(TIMEOUT_SECS))
        .user_agent(http::USER_AGENT)
        .build();
    let response = agent
        .get(url)
        .call()
        .map_err(|error| UpdateError::new(format!("не удалось скачать {url}: {error}")))?;
    let mut reader = response.into_reader();
    let mut file = fs::File::create(dest)
        .map_err(|error| UpdateError::new(format!("не удалось скачать {url}: {error}")))?;
    let bytes = io::copy(&mut reader, &mut file)
        .map_err(|error| UpdateError::new(format!("не удалось скачать {url}: {error}")))?;
    Ok(bytes)
}

fn hex_lower(bytes: &[u8]) -> String {
    use std::fmt::Write as _;

    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut text, "{byte:02x}");
    }
    text
}

fn is_hex64(text: &str) -> bool {
    text.len() == 64 && text.chars().all(|ch| ch.is_ascii_hexdigit())
}

/// Проверить архив по содержимому `.sha256` из релиза.
pub fn verify_sha256(archive: &Path, checksum_text: &str, asset: &str) -> Result<(), UpdateError> {
    let first = checksum_text.split_whitespace().next().unwrap_or("");
    if !is_hex64(first) {
        return Err(UpdateError::new("файл контрольной суммы повреждён"));
    }
    let mut file = fs::File::open(archive).map_err(|error| {
        UpdateError::new(format!(
            "не удалось прочитать {}: {error}",
            archive.display()
        ))
    })?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|error| {
            UpdateError::new(format!(
                "не удалось прочитать {}: {error}",
                archive.display()
            ))
        })?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let digest = hex_lower(&hasher.finalize());
    if digest != first.to_lowercase() {
        return Err(UpdateError::new(format!(
            "контрольная сумма не совпала для {asset}"
        )));
    }
    Ok(())
}

fn extract_zip(archive: &Path, dest: &Path) -> Result<(), UpdateError> {
    let file = fs::File::open(archive).map_err(|error| {
        UpdateError::new(format!("не удалось открыть {}: {error}", archive.display()))
    })?;
    let mut zip = zip::ZipArchive::new(file)
        .map_err(|error| UpdateError::new(format!("архив повреждён: {error}")))?;
    let mut member = zip
        .by_name("rb-tui.exe")
        .map_err(|error| UpdateError::new(format!("в архиве нет rb-tui.exe: {error}")))?;
    let mut out = fs::File::create(dest).map_err(|error| {
        UpdateError::new(format!("не удалось записать {}: {error}", dest.display()))
    })?;
    io::copy(&mut member, &mut out)
        .map_err(|error| UpdateError::new(format!("архив повреждён: {error}")))?;
    Ok(())
}

fn extract_tar_gz(archive: &Path, dest: &Path) -> Result<(), UpdateError> {
    let file = fs::File::open(archive).map_err(|error| {
        UpdateError::new(format!("не удалось открыть {}: {error}", archive.display()))
    })?;
    let decoder = flate2::read::GzDecoder::new(file);
    let mut tar = tar::Archive::new(decoder);
    let mut matches: Vec<Vec<u8>> = Vec::new();
    let entries = tar
        .entries()
        .map_err(|error| UpdateError::new(format!("архив повреждён: {error}")))?;
    for entry in entries {
        let mut entry =
            entry.map_err(|error| UpdateError::new(format!("архив повреждён: {error}")))?;
        let path = entry
            .path()
            .map_err(|error| UpdateError::new(format!("архив повреждён: {error}")))?;
        let name = path.to_string_lossy().replace('\\', "/");
        let is_file = entry.header().entry_type().is_file();
        if is_file && (name == "rb-tui" || name == "./rb-tui") {
            let mut data = Vec::new();
            entry
                .read_to_end(&mut data)
                .map_err(|error| UpdateError::new(format!("архив повреждён: {error}")))?;
            matches.push(data);
        }
    }
    if matches.len() != 1 {
        return Err(UpdateError::new("в архиве нет ровно одного файла rb-tui"));
    }
    fs::write(dest, &matches[0]).map_err(|error| {
        UpdateError::new(format!("не удалось записать {}: {error}", dest.display()))
    })?;
    Ok(())
}

/// Достать исполняемый файл из tar.gz или zip, не распаковывая всё.
pub fn extract_binary(
    archive: &Path,
    dest: &Path,
    asset: Option<&str>,
) -> Result<PathBuf, UpdateError> {
    let asset = asset
        .map(str::to_string)
        .unwrap_or_else(|| archive.display().to_string());
    if asset.ends_with(".zip") {
        extract_zip(archive, dest)?;
    } else {
        extract_tar_gz(archive, dest)?;
    }
    Ok(dest.to_path_buf())
}

/// Путь к исполняемому файлу. Rust-версия всегда собрана бинарником.
pub fn current_binary() -> Result<PathBuf, UpdateError> {
    let exe = std::env::current_exe()
        .map_err(|error| UpdateError::new(format!("не удалось найти бинарник: {error}")))?;
    Ok(real_path(exe))
}

#[cfg(unix)]
fn real_path(path: PathBuf) -> PathBuf {
    fs::canonicalize(&path).unwrap_or(path)
}

#[cfg(not(unix))]
fn real_path(path: PathBuf) -> PathBuf {
    // canonicalize на Windows добавляет префикс \\?\, который пугает в выводе.
    path
}

fn unique_staged(target: &Path) -> PathBuf {
    let directory = match target.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_nanos())
        .unwrap_or(0);
    directory.join(format!(".rb-tui-new-{}-{nanos}", std::process::id()))
}

fn unique_temp_dir() -> PathBuf {
    let base = env::temp_dir();
    for attempt in 0..100 {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|value| value.as_nanos())
            .unwrap_or(0);
        let directory = base.join(format!(
            "rb-tui-update-{}-{nanos}-{attempt}",
            std::process::id()
        ));
        if fs::create_dir_all(&directory).is_ok() {
            return directory;
        }
    }
    base.join(format!("rb-tui-update-{}", std::process::id()))
}

/// Проверить, что новый бинарник запускается и отвечает нулём.
fn check_binary(path: &Path) -> Result<(), UpdateError> {
    let mut child = std::process::Command::new(path)
        .arg("--version")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|error| UpdateError::new(format!("новый бинарник не запускается: {error}")))?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let output = child.wait_with_output().map_err(|error| {
                    UpdateError::new(format!("новый бинарник не запускается: {error}"))
                })?;
                if status.success() {
                    return Ok(());
                }
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                let text = if stderr.is_empty() {
                    String::from_utf8_lossy(&output.stdout).trim().to_string()
                } else {
                    stderr
                };
                let code = status
                    .code()
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| "?".to_string());
                return Err(UpdateError::new(format!(
                    "новый бинарник завершился с кодом {code}: {}",
                    text.chars().take(200).collect::<String>()
                )));
            }
            Ok(None) => {
                if started.elapsed() > Duration::from_secs(20) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(UpdateError::new("новый бинарник не ответил за 20 секунд"));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(error) => {
                return Err(UpdateError::new(format!(
                    "новый бинарник не запускается: {error}"
                )))
            }
        }
    }
}

/// Заменить файл после выхода процесса: Windows не даёт перезаписать exe.
#[cfg(windows)]
fn schedule_windows_replace(staged: &Path, target: &Path) -> Result<(), UpdateError> {
    use std::os::windows::process::CommandExt;

    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

    let script = env::temp_dir().join(format!("rb-tui-update-{}.cmd", std::process::id()));
    let lines = [
        "@echo off",
        "set \"src=%~1\"",
        "set \"dst=%~2\"",
        "set /a tries=0",
        "ping -n 3 127.0.0.1 >nul",
        ":retry",
        "move /Y \"%src%\" \"%dst%\" >nul 2>&1",
        "if not errorlevel 1 goto done",
        "set /a tries+=1",
        "if %tries% geq 30 goto done",
        "ping -n 2 127.0.0.1 >nul",
        "goto retry",
        ":done",
        "del \"%~f0\" >nul 2>&1",
    ];
    fs::write(&script, lines.join("\r\n"))
        .map_err(|error| UpdateError::new(format!("не удалось запустить замену файла: {error}")))?;
    let result = std::process::Command::new("cmd")
        .arg("/c")
        .arg(&script)
        .arg(staged)
        .arg(target)
        .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    match result {
        Ok(_) => Ok(()),
        Err(error) => Err(UpdateError::new(format!(
            "не удалось запустить замену файла: {error}"
        ))),
    }
}

#[cfg(not(windows))]
fn schedule_windows_replace(_staged: &Path, _target: &Path) -> Result<(), UpdateError> {
    Err(UpdateError::new(
        "отложенная замена работает только на Windows",
    ))
}

/// Заменить target на temp_binary, сохранив права и проверив запуск.
pub fn replace_binary(temp_binary: &Path, target: &Path) -> Result<(), UpdateError> {
    let staged = unique_staged(target);
    let mut keep_staged = false;
    let result = (|| -> Result<(), UpdateError> {
        fs::copy(temp_binary, &staged).map_err(|error| {
            UpdateError::new(format!(
                "не удалось подготовить {}: {error}",
                staged.display()
            ))
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&staged, fs::Permissions::from_mode(0o700));
        }
        check_binary(&staged)?;
        if cfg!(windows) {
            schedule_windows_replace(&staged, target)?;
            keep_staged = true;
        } else {
            fs::rename(&staged, target).map_err(|error| {
                UpdateError::new(format!(
                    "не удалось заменить {}: {error}. Проверь права на каталог.",
                    target.display()
                ))
            })?;
        }
        Ok(())
    })();
    if !keep_staged {
        let _ = fs::remove_file(&staged);
    }
    result
}

/// Проверить наличие новой версии: `(current, latest, newer)`.
pub fn check() -> Result<(String, String, bool), UpdateError> {
    let release = fetch_latest(Duration::from_secs(TIMEOUT_SECS))?;
    let latest = release.version.trim_start_matches('v').to_string();
    let newer = is_newer(&release.version, version())?;
    Ok((version().to_string(), latest, newer))
}

/// Скачать и установить последнюю версию. Возвращает новую версию.
pub fn update<F: FnMut(&str)>(force: bool, mut progress: F) -> Result<String, UpdateError> {
    let release = fetch_latest(Duration::from_secs(TIMEOUT_SECS))?;
    let latest_clean = release.version.trim_start_matches('v').to_string();
    if !force && !is_newer(&release.version, version())? {
        progress(&format!("  уже последняя версия: v{}", version()));
        return Ok(version().to_string());
    }

    let target = current_binary()?;
    let name = asset_name(None, None)?;
    progress(&format!(
        "  текущая: v{} · новая: v{latest_clean}",
        version()
    ));
    progress(&format!("  скачиваю {name}..."));

    let temporary = unique_temp_dir();
    let result = (|| -> Result<(), UpdateError> {
        let archive = temporary.join(&name);
        let checksum = temporary.join(format!("{name}.sha256"));
        download(&release.archive_url, &archive)?;
        download(&release.checksum_url, &checksum)?;
        let checksum_text = fs::read_to_string(&checksum).map_err(|error| {
            UpdateError::new(format!(
                "не удалось прочитать {}: {error}",
                checksum.display()
            ))
        })?;
        verify_sha256(&archive, &checksum_text, &name)?;
        progress("  контрольная сумма ok");
        let binary = extract_binary(&archive, &temporary.join("rb-tui"), Some(&name))?;
        replace_binary(&binary, &target)?;
        Ok(())
    })();
    let _ = fs::remove_dir_all(&temporary);
    result?;

    if cfg!(windows) {
        progress(&format!(
            "  v{latest_clean} заменит файл после выхода (пара секунд)"
        ));
    } else {
        progress(&format!("  обновлено: v{} → v{latest_clean}", version()));
    }
    progress(&format!("  файл: {}", target.display()));
    Ok(latest_clean)
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;

    fn paths_in(directory: &Path) -> AppPaths {
        AppPaths::new(directory.join("opencode.json"), directory.to_path_buf())
    }

    fn make_tar_gz(path: &Path, name: &str, data: &[u8]) {
        let file = fs::File::create(path).unwrap();
        let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
        let mut builder = tar::Builder::new(encoder);
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        builder.append_data(&mut header, name, data).unwrap();
        builder.into_inner().unwrap().finish().unwrap();
    }

    fn make_zip(path: &Path, name: &str, data: &[u8]) {
        let file = fs::File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        writer.start_file(name, options).unwrap();
        writer.write_all(data).unwrap();
        writer.finish().unwrap();
    }

    #[test]
    fn asset_names_follow_platform() {
        assert_eq!(
            asset_name(Some("linux"), Some("x86_64")).unwrap(),
            "rb-tui-linux-x86_64.tar.gz"
        );
        assert_eq!(
            asset_name(Some("darwin"), Some("arm64")).unwrap(),
            "rb-tui-darwin-arm64.tar.gz"
        );
        assert_eq!(
            asset_name(Some("macos"), Some("aarch64")).unwrap(),
            "rb-tui-darwin-arm64.tar.gz"
        );
        assert_eq!(
            asset_name(Some("Windows"), Some("AMD64")).unwrap(),
            "rb-tui-windows-x86_64.zip"
        );
        // Windows на ARM получает x64-сборку через эмуляцию.
        assert_eq!(
            asset_name(Some("windows"), Some("arm64")).unwrap(),
            "rb-tui-windows-x86_64.zip"
        );
        assert!(asset_name(None, None).unwrap().starts_with("rb-tui-"));
    }

    #[test]
    fn unsupported_platforms_are_reported() {
        let os_error = asset_name(Some("plan9"), Some("x86_64")).unwrap_err();
        assert!(os_error.to_string().contains("неподдерживаемая ОС"));
        let arch_error = asset_name(Some("linux"), Some("mips")).unwrap_err();
        assert!(arch_error
            .to_string()
            .contains("неподдерживаемая архитектура"));
    }

    #[test]
    fn semver_compares_core_and_prerelease() {
        assert!(is_newer("0.8.0", "0.7.9").unwrap());
        assert!(!is_newer("v0.8.0", "0.8.0").unwrap());
        assert!(!is_newer("0.7.0", "0.8.0").unwrap());
        // Релиз выше pre-release.
        assert!(is_newer("1.0.0", "1.0.0-beta.2").unwrap());
        assert!(!is_newer("1.0.0-beta.2", "1.0.0").unwrap());
        // Числа сравниваются как числа, а не строки.
        assert!(is_newer("1.0.0-beta.10", "1.0.0-beta.2").unwrap());
        assert!(is_newer("1.0.0-beta", "1.0.0-alpha").unwrap());
        // Числовой идентификатор младше буквенного.
        assert!(is_newer("1.0.0-alpha", "1.0.0-1").unwrap());
        // Длинный pre-release новее своего префикса.
        assert!(is_newer("1.0.0-alpha.1", "1.0.0-alpha").unwrap());
        assert!(!is_newer("1.0.0-alpha", "1.0.0-alpha.1").unwrap());
    }

    #[test]
    fn bad_version_is_a_user_error() {
        for value in ["", "v", "0.8", "0.8.0.1", "latest", "0.8.0+build"] {
            let error = parse_version(value).unwrap_err();
            assert!(
                error.to_string().contains("непонятная версия"),
                "значение {value:?}: {error}"
            );
        }
        assert_eq!(parse_version("v1.2.3").unwrap().major, 1);
        assert_eq!(
            parse_version(" v1.2.3-beta.1 ").unwrap().prerelease.len(),
            2
        );
    }

    #[test]
    fn sha256_is_verified() {
        let tmp = tempfile::tempdir().unwrap();
        let archive = tmp.path().join("rb-tui-linux-x86_64.tar.gz");
        fs::write(&archive, b"archive-bytes").unwrap();
        let digest = hex_lower(&Sha256::digest(b"archive-bytes"));
        assert!(verify_sha256(
            &archive,
            &format!("{digest}  rb-tui-linux-x86_64.tar.gz\n"),
            "rb-tui-linux-x86_64.tar.gz"
        )
        .is_ok());
        let wrong = "0".repeat(64);
        let error = verify_sha256(&archive, &wrong, "asset").unwrap_err();
        assert!(error.to_string().contains("не совпала"));
        let error = verify_sha256(&archive, "не hex", "asset").unwrap_err();
        assert!(error.to_string().contains("повреждён"));
    }

    #[test]
    fn tar_gz_binary_is_extracted() {
        let tmp = tempfile::tempdir().unwrap();
        let archive = tmp.path().join("rb-tui-linux-x86_64.tar.gz");
        make_tar_gz(&archive, "rb-tui", b"binary-tar");
        let dest = tmp.path().join("out");
        let path = extract_binary(&archive, &dest, Some("rb-tui-linux-x86_64.tar.gz")).unwrap();
        assert_eq!(path, dest);
        assert_eq!(fs::read(&dest).unwrap(), b"binary-tar");
    }

    #[test]
    fn tar_gz_without_binary_is_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let archive = tmp.path().join("rb-tui-linux-x86_64.tar.gz");
        make_tar_gz(&archive, "README.md", b"docs");
        let error = extract_binary(&archive, &tmp.path().join("out"), None).unwrap_err();
        assert!(error.to_string().contains("ровно одного файла rb-tui"));
    }

    #[test]
    fn zip_binary_is_extracted() {
        let tmp = tempfile::tempdir().unwrap();
        let archive = tmp.path().join("rb-tui-windows-x86_64.zip");
        make_zip(&archive, "rb-tui.exe", b"binary-zip");
        let dest = tmp.path().join("rb-tui.exe.new");
        extract_binary(&archive, &dest, Some("rb-tui-windows-x86_64.zip")).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"binary-zip");
    }

    #[test]
    fn zip_without_exe_is_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let archive = tmp.path().join("rb-tui-windows-x86_64.zip");
        make_zip(&archive, "README.md", b"docs");
        let error = extract_binary(&archive, &tmp.path().join("out"), None).unwrap_err();
        assert!(error.to_string().contains("нет rb-tui.exe"));
    }

    #[test]
    fn download_requires_https() {
        let tmp = tempfile::tempdir().unwrap();
        let error = download("http://127.0.0.1/x", &tmp.path().join("x")).unwrap_err();
        assert!(error.to_string().contains("только https"));
        let error = download("file:///etc/passwd", &tmp.path().join("x")).unwrap_err();
        assert!(error.to_string().contains("только https"));
    }

    #[test]
    fn fresh_cache_skips_network() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        let payload = serde_json::json!({
            "checked_at": now_seconds(),
            "current": version(),
            "latest": "9.9.9",
            "newer": true,
        });
        fs::write(
            paths.update_check(),
            serde_json::to_string(&payload).unwrap(),
        )
        .unwrap();
        assert_eq!(
            check_cached_with(&paths, Some(3600), Duration::from_millis(10), false),
            Some("9.9.9".to_string())
        );
        // Выключенная проверка не читает кеш и не идёт в сеть.
        assert_eq!(
            check_cached_with(&paths, Some(3600), Duration::from_millis(10), true),
            None
        );
    }

    #[test]
    fn wrong_cache_shape_is_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("update-check.json");
        fs::write(&path, "[1, 2, 3]").unwrap();
        assert!(read_cache(&path).is_empty());
        fs::write(&path, "{битый").unwrap();
        assert!(read_cache(&path).is_empty());
    }

    #[test]
    fn cache_payload_is_written_atomically() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("update-check.json");
        let payload = serde_json::json!({"checked_at": 1.5, "newer": false});
        save_cache(&path, &payload).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.starts_with('{'));
        assert!(serde_json::from_str::<Value>(&text).is_ok());
    }
}
