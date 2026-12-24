//! Общие мелочи: JSONC, человеческие имена моделей, атомарная запись, бэкапы.
//!
//! Порт `rb_tui/utils.py`. Формат бэкапов и правила `pretty_name` совпадают,
//! чтобы Python- и Rust-версии читали одни и те же файлы.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

use chrono::Local;
use regex::Regex;

/// Служебный префикс шлюза ReformBoss: в имени модели он только мешает.
const MODEL_PREFIXES: [&str; 3] = ["atr-", "atr_", "atr/"];

const MODEL_UPPER: [(&str, &str); 9] = [
    ("glm", "GLM"),
    ("gpt", "GPT"),
    ("vl", "VL"),
    ("lfm", "LFM"),
    ("ai", "AI"),
    ("api", "API"),
    ("ocr", "OCR"),
    ("asr", "ASR"),
    ("tts", "TTS"),
];

const MODEL_BRANDS: [(&str, &str); 7] = [
    ("deepseek", "DeepSeek"),
    ("minimax", "MiniMax"),
    ("sensenova", "SenseNova"),
    ("thinkingmachines", "Thinking Machines"),
    ("zimage", "ZImage"),
    ("zqwen", "ZQwen"),
    ("xhigh", "XHigh"),
];

fn number_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\d+(?:\.\d+)*$").expect("числовой шаблон"))
}

fn size_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(\d+(?:\.\d+)*)([a-z]+)$").expect("шаблон размера"))
}

fn split_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^([A-Za-z]{3,})(\d.*)$").expect("шаблон версии"))
}

fn digit_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\d$").expect("шаблон цифры"))
}

fn model_word(word: &str) -> String {
    let low = word.to_lowercase();
    if let Some((_, brand)) = MODEL_BRANDS.iter().find(|(key, _)| *key == low.as_str()) {
        return (*brand).to_string();
    }
    if let Some((_, upper)) = MODEL_UPPER.iter().find(|(key, _)| *key == low.as_str()) {
        return (*upper).to_string();
    }
    if number_re().is_match(word) {
        return word.to_string();
    }
    // 8b, 1.7b -> 8B, 1.7B: суффикс размера пишется капсом.
    if let Some(captures) = size_re().captures(&low) {
        return format!("{}{}", &captures[1], captures[2].to_uppercase());
    }
    let mut chars = low.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// Человеческое имя модели из id: `atr-glm5.3` -> `GLM 5.3`.
pub fn pretty_name(mid: &str) -> String {
    let mut text = mid.trim().to_string();
    let low = text.to_lowercase();
    for prefix in MODEL_PREFIXES {
        if low.starts_with(prefix) {
            text = text[prefix.len()..].to_string();
            break;
        }
    }
    let text = text.replace(|ch: char| matches!(ch, '/' | '_' | ':'), "-");
    let mut words: Vec<String> = Vec::new();
    for chunk in text.split('-') {
        let chunk = chunk.trim();
        if chunk.is_empty() {
            continue;
        }
        // glm5.3, qwen3.8 -> glm 5.3, qwen 3.8; k3 и v4 остаются одним словом.
        if let Some(captures) = split_re().captures(chunk) {
            words.push(captures[1].to_string());
            words.push(captures[2].to_string());
        } else {
            words.push(chunk.to_string());
        }
    }
    let mut parts: Vec<String> = Vec::new();
    for word in words {
        let pretty = model_word(&word);
        // claude-haiku-5-5 -> Claude Haiku 5.5: две цифры через дефис - версия.
        let join_version = match parts.last() {
            Some(last) => {
                last.chars().last().is_some_and(|ch| ch.is_ascii_digit())
                    && digit_re().is_match(&pretty)
            }
            None => false,
        };
        if join_version {
            let last = parts.pop().unwrap_or_default();
            parts.push(format!("{last}.{pretty}"));
        } else {
            parts.push(pretty);
        }
    }
    if parts.is_empty() {
        mid.to_string()
    } else {
        parts.join(" ")
    }
}

/// Убрать комментарии и висячие запятые, сохранив строки как есть.
pub fn strip_jsonc(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    let mut out: Vec<char> = Vec::with_capacity(n);
    let mut i = 0;
    let mut in_string = false;
    while i < n {
        let ch = chars[i];
        if in_string {
            out.push(ch);
            if ch == '\\' && i + 1 < n {
                out.push(chars[i + 1]);
                i += 2;
                continue;
            }
            if ch == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if ch == '"' {
            in_string = true;
            out.push(ch);
            i += 1;
        } else if ch == '/' && i + 1 < n && chars[i + 1] == '/' {
            let mut j = i;
            while j < n && chars[j] != '\n' {
                j += 1;
            }
            i = j;
        } else if ch == '/' && i + 1 < n && chars[i + 1] == '*' {
            let mut j = i + 2;
            while j + 1 < n && !(chars[j] == '*' && chars[j + 1] == '/') {
                j += 1;
            }
            i = if j + 1 < n { j + 2 } else { n };
        } else {
            if ch == '}' || ch == ']' {
                let mut j = out.len();
                while j > 0 && out[j - 1].is_whitespace() {
                    j -= 1;
                }
                if j > 0 && out[j - 1] == ',' {
                    out.remove(j - 1);
                }
            }
            out.push(ch);
            i += 1;
        }
    }
    out.into_iter().collect()
}

pub fn parse_ok(text: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(&strip_jsonc(text)).is_ok()
}

fn replace_with_retry(src: &Path, dst: &Path) -> io::Result<()> {
    let mut last = None;
    for attempt in 0..3 {
        match fs::rename(src, dst) {
            Ok(()) => return Ok(()),
            Err(error) => {
                let retry = error.kind() == io::ErrorKind::PermissionDenied && attempt < 2;
                if !retry {
                    return Err(io::Error::new(
                        error.kind(),
                        format!(
                            "не удалось перезаписать {}: файл занят другой программой",
                            dst.display()
                        ),
                    ));
                }
                last = Some(error);
                std::thread::sleep(Duration::from_millis(150 * (attempt + 1) as u64));
            }
        }
    }
    Err(last.unwrap_or_else(|| io::Error::other("перезапись не удалась")))
}

fn unique_tmp(directory: &Path) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|value| value.as_nanos())
        .unwrap_or(0);
    directory.join(format!(".tmp-{}-{nanos}", std::process::id()))
}

/// Записать файл атомарно: временный файл рядом и `rename`.
pub fn atomic_write(path: &Path, text: &str) -> io::Result<()> {
    let directory = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    fs::create_dir_all(directory)?;
    let tmp = unique_tmp(directory);
    let result = (|| -> io::Result<()> {
        let mut file = fs::File::create(&tmp)?;
        file.write_all(text.as_bytes())?;
        file.flush()?;
        file.sync_all()?;
        drop(file);
        #[cfg(unix)]
        if let Ok(meta) = fs::metadata(path) {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(
                &tmp,
                fs::Permissions::from_mode(meta.permissions().mode() & 0o777),
            );
        }
        replace_with_retry(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Дописать одну JSON-строку. Используется метриками и телеметрией.
pub fn append_jsonl(path: &Path, value: &serde_json::Value) -> io::Result<()> {
    let directory = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    fs::create_dir_all(directory)?;
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    let line = serde_json::to_string(value)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    file.write_all(format!("{line}\n").as_bytes())?;
    file.flush()
}

/// Скопировать файл атомарно: временный файл рядом и `rename`.
pub fn atomic_copy(src: &Path, dst: &Path) -> io::Result<()> {
    let bytes = fs::read(src)?;
    let directory = match dst.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    fs::create_dir_all(directory)?;
    let tmp = unique_tmp(directory);
    let result = (|| -> io::Result<()> {
        let mut file = fs::File::create(&tmp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        replace_with_retry(&tmp, dst)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Ключ, сохранённый `rb-tui --setup`. BOM от Блокнота отбрасываем.
pub fn load_stored_key(cache: &Path) -> Option<String> {
    let text = fs::read_to_string(cache.join(crate::app::KEY_FILE)).ok()?;
    let text = text.trim_start_matches('\u{feff}').trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

/// Запомнить ключ и закрыть файл от других пользователей на Unix.
pub fn save_stored_key(cache: &Path, key: &str) -> io::Result<()> {
    let path = cache.join(crate::app::KEY_FILE);
    atomic_write(&path, &(key.trim().to_string() + "\n"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

pub fn load_tags(cache: &Path) -> std::collections::BTreeMap<String, String> {
    let path = cache.join(crate::app::TAGS_FILE);
    let Ok(text) = fs::read_to_string(path) else {
        return std::collections::BTreeMap::new();
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return std::collections::BTreeMap::new();
    };
    let mut tags = std::collections::BTreeMap::new();
    if let Some(object) = value.as_object() {
        for (model, tag) in object {
            if let Some(tag) = tag.as_str() {
                tags.insert(model.clone(), tag.to_string());
            }
        }
    }
    tags
}

pub fn save_tags(
    cache: &Path,
    tags: &std::collections::BTreeMap<String, String>,
) -> io::Result<()> {
    let value = serde_json::to_string_pretty(tags)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    atomic_write(&cache.join(crate::app::TAGS_FILE), &(value + "\n"))
}

/// Копия конфига перед правкой. `None`, если бэкапы выключены в настройках.
pub fn backup_config(config: &Path, enabled: bool) -> io::Result<Option<PathBuf>> {
    if !enabled {
        return Ok(None);
    }
    let stamp = Local::now().format("%Y%m%d-%H%M%S-%6f");
    let backup = PathBuf::from(format!("{}.bak-{stamp}", config.display()));
    fs::copy(config, &backup)?;
    Ok(Some(backup))
}

pub fn backup_prefix(config: &Path) -> String {
    match config.file_name() {
        Some(name) => format!("{}.bak-", name.to_string_lossy()),
        None => "opencode.json.bak-".to_string(),
    }
}

/// Удалить старые бэкапы: старше `days` дней или сверх `keep` последних.
pub fn prune_backups(config: &Path, days: u64, keep: u64) -> io::Result<usize> {
    let directory = match config.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    if !directory.is_dir() {
        return Ok(0);
    }
    let prefix = backup_prefix(config);
    let mut names: Vec<String> = fs::read_dir(directory)?
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| entry.file_name().to_str().map(|name| name.to_string()))
        .filter(|name| name.starts_with(&prefix))
        .collect();
    names.sort();

    let over_cap: Vec<String> = if keep > 0 && names.len() > keep as usize {
        names[..names.len() - keep as usize].to_vec()
    } else {
        Vec::new()
    };
    let cutoff = SystemTime::now()
        .checked_sub(Duration::from_secs(days.saturating_mul(86_400)))
        .unwrap_or(SystemTime::UNIX_EPOCH);

    let mut removed = 0;
    for name in names {
        let path = directory.join(&name);
        let too_old = match fs::metadata(&path).and_then(|meta| meta.modified()) {
            Ok(modified) => modified < cutoff,
            Err(_) => false,
        };
        if over_cap.contains(&name) || too_old {
            if fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        }
    }
    Ok(removed)
}

/// Цвета для консоли. Включаются только в терминале и без `NO_COLOR`.
#[derive(Clone, Copy)]
pub struct Paint {
    pub enabled: bool,
}

impl Paint {
    pub fn new(enabled: bool) -> Self {
        Self { enabled }
    }

    fn wrap(&self, text: &str, code: &str) -> String {
        if self.enabled {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }

    pub fn green(&self, text: &str) -> String {
        self.wrap(text, "32")
    }

    pub fn red(&self, text: &str) -> String {
        self.wrap(text, "31")
    }

    pub fn yellow(&self, text: &str) -> String {
        self.wrap(text, "33")
    }

    pub fn dim(&self, text: &str) -> String {
        self.wrap(text, "2")
    }

    pub fn bold(&self, text: &str) -> String {
        self.wrap(text, "1")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pretty_names_match_python_examples() {
        let cases = [
            ("atr-glm5.3", "GLM 5.3"),
            ("atr-glm-5.3", "GLM 5.3"),
            ("swe-2.1", "Swe 2.1"),
            ("atr-kimi-k3", "Kimi K3"),
            ("claude-haiku-5-5", "Claude Haiku 5.5"),
            ("deepseek-v4-1-flash", "DeepSeek V4.1 Flash"),
            ("DeepSeek-V4-Flash", "DeepSeek V4 Flash"),
            ("zqwen-vl-8b", "ZQwen VL 8B"),
            ("liquid/lfm-3-1.7b:free", "Liquid LFM 3 1.7B Free"),
            (
                "thinkingmachines/Inkling-2-Mini",
                "Thinking Machines Inkling 2 Mini",
            ),
            ("api-model", "API Model"),
            ("atr-gpt-6.2-astra-fast", "GPT 6.2 Astra Fast"),
            ("zimage-edit", "ZImage Edit"),
            ("minimax-m3", "MiniMax M3"),
            ("", ""),
        ];
        for (input, expected) in cases {
            assert_eq!(pretty_name(input), expected, "вход: {input}");
        }
    }

    #[test]
    fn strip_jsonc_keeps_strings_and_drops_comments() {
        let text = r#"{
            // строка с // внутри не должна ломаться
            "url": "https://example.test//path",
            /* блок */
            "list": [1, 2, 3,],
        }"#;
        let clean = strip_jsonc(text);
        assert!(clean.contains("https://example.test//path"));
        assert!(!clean.contains("// строка"));
        assert!(!clean.contains("/* блок */"));
        assert!(parse_ok(text));
        assert!(serde_json::from_str::<serde_json::Value>(&clean).is_ok());
    }

    #[test]
    fn atomic_write_creates_and_replaces() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("nested").join("file.json");
        atomic_write(&path, "{\"a\": 1}").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "{\"a\": 1}");
        atomic_write(&path, "{\"a\": 2}").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "{\"a\": 2}");
    }

    #[test]
    fn prune_keeps_only_last_files() {
        let tmp = tempfile::tempdir().unwrap();
        let config = tmp.path().join("opencode.json");
        fs::write(&config, "{}").unwrap();
        for index in 0..5 {
            fs::write(
                tmp.path()
                    .join(format!("opencode.json.bak-2026010{index}-000000-000000")),
                "{}",
            )
            .unwrap();
        }
        let removed = prune_backups(&config, 30, 2).unwrap();
        assert_eq!(removed, 3);
        let left = fs::read_dir(tmp.path())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("opencode.json.bak-")
            })
            .count();
        assert_eq!(left, 2);
    }
}
