//! Пути одного запуска: конфиг OpenCode и каталог кеша rb-tui.
//!
//! Python-версия держит их в глобальных переменных `utils.CONFIG` и
//! `utils.CACHE`. В Rust пути передаются явно, чтобы тесты не зависели от
//! домашнего каталога пользователя.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::paths::{self, Platform};

pub const STATE_FILE: &str = "catalog-state.json";
pub const MISSING_FILE: &str = "missing.json";
pub const AUTO_LOG_FILE: &str = "auto-sync.log";
pub const METRICS_HISTORY_FILE: &str = "metrics-history.json";
pub const METRICS_LOG_FILE: &str = "metrics-history.jsonl";
pub const TAGS_FILE: &str = "tags.json";
pub const KEY_FILE: &str = "key.txt";
pub const PROBE_STATE_FILE: &str = "probe-state.json";
pub const AGENT_LOG_FILE: &str = "agent.log";
pub const AGENT_LOCK_FILE: &str = "agent.lock";
pub const SETTINGS_FILE: &str = "settings.json";
pub const TELEMETRY_FILE: &str = "telemetry.jsonl";
pub const INSTALL_ID_FILE: &str = "install-id";
pub const TELEMETRY_NOTICE_FILE: &str = "telemetry-notice";
pub const UPDATE_CHECK_FILE: &str = "update-check.json";
pub const SERVE_STATE_FILE: &str = "serve.json";
pub const ALERTS_STATE_FILE: &str = "alerts-state.json";
pub const STATUS_FILE: &str = "status.json";
pub const STATUS_HIDDEN_FILE: &str = "status-hidden.json";
pub const AGENT_LAUNCHER_FILE: &str = "agent.vbs";
pub const DEBUG_DIR_NAME: &str = "debug";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppPaths {
    pub config: PathBuf,
    pub cache: PathBuf,
}

impl AppPaths {
    /// Найти конфиг так же, как Python-версия, и каталог кеша для платформы.
    pub fn discover(config_override: Option<&Path>) -> Self {
        let env = paths::env_map();
        let home = paths::home_dir(&env);
        let platform = Platform::current();
        let config = match config_override {
            Some(path) => paths::expand_path(&path.to_string_lossy(), &home, &env),
            None => paths::discover_config(&env, &home, platform),
        };
        let cache = paths::cache_dir(&env, &home, platform);
        Self { config, cache }
    }

    pub fn new(config: PathBuf, cache: PathBuf) -> Self {
        Self { config, cache }
    }

    pub fn ensure_cache(&self) -> io::Result<()> {
        fs::create_dir_all(&self.cache)
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.cache.join(name)
    }

    pub fn state(&self) -> PathBuf {
        self.file(STATE_FILE)
    }

    pub fn missing(&self) -> PathBuf {
        self.file(MISSING_FILE)
    }

    pub fn auto_log(&self) -> PathBuf {
        self.file(AUTO_LOG_FILE)
    }

    pub fn metrics_history(&self) -> PathBuf {
        self.file(METRICS_HISTORY_FILE)
    }

    pub fn metrics_log(&self) -> PathBuf {
        self.file(METRICS_LOG_FILE)
    }

    pub fn tags(&self) -> PathBuf {
        self.file(TAGS_FILE)
    }

    pub fn stored_key(&self) -> PathBuf {
        self.file(KEY_FILE)
    }

    pub fn probe_state(&self) -> PathBuf {
        self.file(PROBE_STATE_FILE)
    }

    pub fn agent_log(&self) -> PathBuf {
        self.file(AGENT_LOG_FILE)
    }

    pub fn agent_lock(&self) -> PathBuf {
        self.file(AGENT_LOCK_FILE)
    }

    pub fn settings(&self) -> PathBuf {
        self.file(SETTINGS_FILE)
    }

    pub fn telemetry(&self) -> PathBuf {
        self.file(TELEMETRY_FILE)
    }

    pub fn install_id(&self) -> PathBuf {
        self.file(INSTALL_ID_FILE)
    }

    pub fn telemetry_notice(&self) -> PathBuf {
        self.file(TELEMETRY_NOTICE_FILE)
    }

    pub fn update_check(&self) -> PathBuf {
        self.file(UPDATE_CHECK_FILE)
    }

    pub fn serve_state(&self) -> PathBuf {
        self.file(SERVE_STATE_FILE)
    }

    pub fn alerts_state(&self) -> PathBuf {
        self.file(ALERTS_STATE_FILE)
    }

    pub fn status_cache(&self) -> PathBuf {
        self.file(STATUS_FILE)
    }

    pub fn status_hidden(&self) -> PathBuf {
        self.file(STATUS_HIDDEN_FILE)
    }

    pub fn agent_launcher(&self) -> PathBuf {
        self.file(AGENT_LAUNCHER_FILE)
    }

    pub fn debug_dir(&self) -> PathBuf {
        self.cache.join(DEBUG_DIR_NAME)
    }

    pub fn debug_errors(&self) -> PathBuf {
        self.debug_dir().join("errors.jsonl")
    }

    pub fn debug_events(&self) -> PathBuf {
        self.debug_dir().join("events.jsonl")
    }

    pub fn debug_traces(&self) -> PathBuf {
        self.debug_dir().join("tracebacks")
    }

    pub fn agent_configs(&self) -> PathBuf {
        self.cache.join("agent-configs")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_files_follow_python_names() {
        let paths = AppPaths::new(
            PathBuf::from("/tmp/opencode.json"),
            PathBuf::from("/tmp/cache"),
        );
        assert_eq!(paths.state(), Path::new("/tmp/cache/catalog-state.json"));
        assert_eq!(paths.missing(), Path::new("/tmp/cache/missing.json"));
        assert_eq!(
            paths.metrics_log(),
            Path::new("/tmp/cache/metrics-history.jsonl")
        );
        assert_eq!(
            paths.debug_errors(),
            Path::new("/tmp/cache/debug/errors.jsonl")
        );
        assert_eq!(paths.status_cache(), Path::new("/tmp/cache/status.json"));
    }

    #[test]
    fn ensure_cache_creates_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = AppPaths::new(tmp.path().join("opencode.json"), tmp.path().join("cache"));
        paths.ensure_cache().unwrap();
        assert!(paths.cache.is_dir());
    }
}
