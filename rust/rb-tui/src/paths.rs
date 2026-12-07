//! Пути: конфиг OpenCode и каталог кеша.
//!
//! Повторяет `rb_tui/paths.py`: на Windows конфиг ищется в `%APPDATA%`,
//! `~/.config` и `%ProgramData%`, кеш живёт в `%LOCALAPPDATA%\rb-tui`.
//! На Linux и macOS пути прежние, чтобы не потерять накопленные метрики.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

pub const APP: &str = "opencode";
pub const CACHE_NAME: &str = "reformboss-tui";
pub const WINDOWS_CACHE_NAME: &str = "rb-tui";
/// `.jsonc` важнее `.json`: OpenCode загружает его вторым.
pub const CONFIG_NAMES: [&str; 2] = ["opencode.jsonc", "opencode.json"];
pub const PROVIDER: &str = "reformboss";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Platform {
    Windows,
    Darwin,
    Linux,
}

impl Platform {
    pub fn current() -> Self {
        if cfg!(windows) {
            Platform::Windows
        } else if cfg!(target_os = "macos") {
            Platform::Darwin
        } else {
            Platform::Linux
        }
    }
}

pub fn env_map() -> HashMap<String, String> {
    std::env::vars().collect()
}

pub fn home_dir(env: &HashMap<String, String>) -> PathBuf {
    if cfg!(windows) {
        if let Some(value) = non_empty(env.get("USERPROFILE")) {
            return PathBuf::from(value);
        }
        let drive = env.get("HOMEDRIVE").cloned().unwrap_or_default();
        let path = env.get("HOMEPATH").cloned().unwrap_or_default();
        if !drive.is_empty() || !path.is_empty() {
            return PathBuf::from(format!("{drive}{path}"));
        }
    } else if let Some(value) = non_empty(env.get("HOME")) {
        return PathBuf::from(value);
    }
    PathBuf::from(".")
}

fn non_empty(value: Option<&String>) -> Option<&str> {
    value
        .map(|text| text.trim())
        .filter(|text| !text.is_empty())
}

/// Развернуть `$VAR`, `${VAR}` и `%VAR%`; неизвестные переменные не трогаем.
fn expand_vars(text: &str, env: &HashMap<String, String>) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '$' && i + 1 < chars.len() {
            let mut j = i + 1;
            let braced = chars[j] == '{';
            if braced {
                j += 1;
            }
            let start = j;
            while j < chars.len() && (chars[j].is_ascii_alphanumeric() || chars[j] == '_') {
                j += 1;
            }
            let name: String = chars[start..j].iter().collect();
            if braced {
                if j < chars.len() && chars[j] == '}' && !name.is_empty() {
                    match env.get(&name) {
                        Some(value) => out.push_str(value),
                        None => out.extend(&chars[i..=j]),
                    }
                    i = j + 1;
                    continue;
                }
            } else if !name.is_empty() {
                match env.get(&name) {
                    Some(value) => out.push_str(value),
                    None => out.extend(&chars[i..j]),
                }
                i = j;
                continue;
            }
            out.push(ch);
            i += 1;
            continue;
        }
        if ch == '%' {
            if let Some(end) = chars[i + 1..].iter().position(|&c| c == '%') {
                let end = i + 1 + end;
                let name: String = chars[i + 1..end].iter().collect();
                if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                    match env.get(&name) {
                        Some(value) => out.push_str(value),
                        None => out.extend(&chars[i..=end]),
                    }
                    i = end + 1;
                    continue;
                }
            }
        }
        out.push(ch);
        i += 1;
    }
    out
}

pub fn expand_path(path: &str, home: &Path, env: &HashMap<String, String>) -> PathBuf {
    let expanded = expand_vars(path, env);
    if expanded == "~" {
        return home.to_path_buf();
    }
    if let Some(rest) = expanded.strip_prefix("~/") {
        return home.join(rest);
    }
    if let Some(rest) = expanded.strip_prefix("~\\") {
        return home.join(rest);
    }
    PathBuf::from(expanded)
}

/// Каталоги глобального конфига OpenCode в порядке приоритета.
pub fn config_dirs(env: &HashMap<String, String>, home: &Path, platform: Platform) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(explicit) = non_empty(env.get("OPENCODE_CONFIG_DIR")) {
        dirs.push(expand_path(explicit, home, env));
    }

    match platform {
        Platform::Windows => {
            let appdata = match non_empty(env.get("APPDATA")) {
                Some(value) => PathBuf::from(value),
                None => home.join("AppData").join("Roaming"),
            };
            dirs.push(appdata.join(APP));
            dirs.push(home.join(".config").join(APP));
            if let Some(value) =
                non_empty(env.get("ProgramData")).or_else(|| non_empty(env.get("PROGRAMDATA")))
            {
                dirs.push(PathBuf::from(value).join(APP));
            }
        }
        Platform::Darwin => {
            dirs.push(home.join("Library").join("Application Support").join(APP));
            dirs.push(home.join(".config").join(APP));
            dirs.push(Path::new("/Library").join("Application Support").join(APP));
        }
        Platform::Linux => {
            let base = match non_empty(env.get("XDG_CONFIG_HOME")) {
                Some(value) => expand_path(value, home, env),
                None => home.join(".config"),
            };
            dirs.push(base.join(APP));
            dirs.push(home.join(".config").join(APP));
            dirs.push(Path::new("/etc").join(APP));
        }
    }

    let mut seen = HashSet::new();
    let mut unique = Vec::new();
    for dir in dirs {
        if seen.insert(normalize_key(&dir)) {
            unique.push(dir);
        }
    }
    unique
}

fn normalize_key(path: &Path) -> String {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let text = absolute.to_string_lossy().to_string();
    if cfg!(windows) {
        text.to_lowercase()
    } else {
        text
    }
}

/// Все пути, где может лежать конфиг, в порядке приоритета.
pub fn candidate_files(
    env: &HashMap<String, String>,
    home: &Path,
    platform: Platform,
) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for directory in config_dirs(env, home, platform) {
        for name in CONFIG_NAMES {
            files.push(directory.join(name));
        }
    }
    files
}

fn mentions_provider(path: &Path) -> bool {
    match fs::read_to_string(path) {
        Ok(text) => text.contains(&format!("\"{PROVIDER}\"")),
        Err(_) => false,
    }
}

/// Путь к конфигу, который использует OpenCode.
pub fn discover_config(env: &HashMap<String, String>, home: &Path, platform: Platform) -> PathBuf {
    if let Some(explicit) = non_empty(env.get("RB_TUI_CONFIG")) {
        return expand_path(explicit, home, env);
    }

    let files = candidate_files(env, home, platform);
    let existing: Vec<PathBuf> = files.into_iter().filter(|path| path.is_file()).collect();
    for path in &existing {
        if mentions_provider(path) {
            return path.clone();
        }
    }
    if let Some(first) = existing.first() {
        return first.clone();
    }
    config_dirs(env, home, platform)
        .into_iter()
        .next()
        .unwrap_or_else(|| home.to_path_buf())
        .join("opencode.json")
}

/// Каталог кеша rb-tui.
pub fn cache_dir(env: &HashMap<String, String>, home: &Path, platform: Platform) -> PathBuf {
    if platform == Platform::Windows {
        let base = match non_empty(env.get("LOCALAPPDATA")) {
            Some(value) => PathBuf::from(value),
            None => home.join("AppData").join("Local"),
        };
        return base.join(WINDOWS_CACHE_NAME);
    }
    let base = match non_empty(env.get("XDG_CONFIG_HOME")) {
        Some(value) => expand_path(value, home, env),
        None => home.join(".config"),
    };
    base.join(CACHE_NAME)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    #[test]
    fn windows_dirs_follow_python_order() {
        let env = env(&[("APPDATA", r"C:\Users\me\AppData\Roaming")]);
        let home = Path::new(r"C:\Users\me");
        let dirs = config_dirs(&env, home, Platform::Windows);
        assert_eq!(dirs[0], Path::new(r"C:\Users\me\AppData\Roaming").join(APP));
        assert_eq!(dirs[1], home.join(".config").join(APP));
    }

    #[test]
    fn explicit_config_dir_wins() {
        let env = env(&[("OPENCODE_CONFIG_DIR", "/tmp/opencode-test")]);
        let dirs = config_dirs(&env, Path::new("/home/me"), Platform::Linux);
        assert_eq!(dirs[0], Path::new("/tmp/opencode-test"));
    }

    #[test]
    fn cache_dir_matches_platform() {
        let local = env(&[("LOCALAPPDATA", r"C:\Cache")]);
        let cache = cache_dir(&local, Path::new(r"C:\Users\me"), Platform::Windows);
        assert_eq!(cache, Path::new(r"C:\Cache").join(WINDOWS_CACHE_NAME));

        let empty = env(&[]);
        let cache = cache_dir(&empty, Path::new("/home/me"), Platform::Linux);
        assert_eq!(
            cache,
            Path::new("/home/me").join(".config").join(CACHE_NAME)
        );
    }

    #[test]
    fn expand_path_handles_home_and_vars() {
        let env = env(&[("XDG_CONFIG_HOME", "/tmp/xdg")]);
        let home = Path::new("/home/me");
        assert_eq!(expand_path("~", home, &env), home);
        assert_eq!(expand_path("~/a/b", home, &env), home.join("a").join("b"));
        assert_eq!(
            expand_path("$XDG_CONFIG_HOME/opencode", home, &env),
            Path::new("/tmp/xdg/opencode")
        );
    }

    #[test]
    fn discover_prefers_config_that_mentions_provider() {
        let tmp = tempfile::tempdir().unwrap();
        let first = tmp.path().join("opencode.jsonc");
        let second = tmp.path().join("opencode.json");
        fs::write(&first, "{\"providers\": {}}").unwrap();
        fs::write(&second, "{\"providers\": {\"reformboss\": {}}}").unwrap();
        let env = env(&[("OPENCODE_CONFIG_DIR", tmp.path().to_str().unwrap())]);
        let found = discover_config(&env, Path::new("/home/me"), Platform::Linux);
        assert_eq!(found, second);
    }
}
