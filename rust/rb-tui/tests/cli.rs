//! Сквозные тесты бинарника `rb-tui`: разбор, валидация, экспорт и
//! телеметрия на временных путях, без сети.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Sandbox {
    dir: tempfile::TempDir,
    cache: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let cache = if cfg!(windows) {
            dir.path().join("rb-tui")
        } else {
            dir.path().join("reformboss-tui")
        };
        Self { dir, cache }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn config(&self) -> PathBuf {
        self.path().join("opencode.jsonc")
    }

    fn settings_file(&self) -> PathBuf {
        self.cache.join("settings.json")
    }

    fn telemetry_file(&self) -> PathBuf {
        self.cache.join("telemetry.jsonl")
    }

    fn run(&self, args: &[&str]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_rb-tui"));
        command.args(args);
        command.env("RB_TUI_CONFIG", self.config());
        command.env("RB_TUI_NO_PAUSE", "1");
        command.env("RB_TUI_TELEMETRY", "");
        command.env("RB_TUI_TELEMETRY_SILENT", "1");
        for name in [
            "RB_TUI_TELEMETRY_ENDPOINT",
            "REFORMBOSS_API_KEY",
            "REFORMBOSS_API_BASE_URL",
            "REFORMBOSS_MODEL",
            "REFORMBOSS_SMALL_MODEL",
        ] {
            command.env_remove(name);
        }
        if cfg!(windows) {
            command.env("LOCALAPPDATA", self.path());
            command.env("APPDATA", self.path().join("appdata"));
            command.env("USERPROFILE", self.path().join("home"));
            command.env("HOME", self.path().join("home"));
            command.env("ProgramData", self.path().join("programdata"));
        } else {
            command.env("XDG_CONFIG_HOME", self.path());
            command.env("HOME", self.path().join("home"));
        }
        command
            .output()
            .expect("бинарник rb-tui должен запускаться")
    }
}

fn write_catalog(path: &Path) {
    let payload = r#"{
        "key": {
            "fetchedAt": 1,
            "models": [
                {"id": "claude-sonnet-5", "name": "Claude Sonnet 5", "provider": "anthropic"},
                {"id": "deepseek-v4.1-flash", "name": "DeepSeek V4.1 Flash", "provider": "deepseek"}
            ]
        }
    }"#;
    fs::write(path, payload).unwrap();
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn code(output: &Output) -> i32 {
    output.status.code().unwrap_or(-1)
}

#[test]
fn version_and_no_args_help() {
    let sandbox = Sandbox::new();
    let out = sandbox.run(&["version"]);
    assert_eq!(code(&out), 0);
    assert_eq!(
        stdout(&out).trim(),
        format!("rb-tui v{}", env!("CARGO_PKG_VERSION"))
    );

    let out = sandbox.run(&["--help"]);
    assert_eq!(code(&out), 0);
    let text = stdout(&out);
    assert!(text.contains("usage: rb-tui"));
    assert!(text.contains("sync"));
    assert!(text.contains("stats"));
}

#[test]
fn unknown_command_fails_with_argparse_code() {
    let sandbox = Sandbox::new();
    let out = sandbox.run(&["nope"]);
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).contains("nope"));
    assert!(stderr(&out).contains("error"));
}

#[test]
fn validation_error_fails_with_code_two() {
    let sandbox = Sandbox::new();
    let out = sandbox.run(&["--sync", "--report"]);
    assert_eq!(code(&out), 2);
    assert!(stderr(&out).contains("выбери одно действие"));
}

#[test]
fn export_opencode_uses_ide_cache() {
    let sandbox = Sandbox::new();
    let cache = sandbox.path().join("models-cache.json");
    write_catalog(&cache);
    let cache_arg = cache.to_string_lossy().into_owned();
    let out = sandbox.run(&[
        "--source",
        "ide",
        "--ide-cache",
        &cache_arg,
        "--export-agent",
        "opencode",
    ]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let payload: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
    let mut models: Vec<String> = payload["providers"]["reformboss"]["models"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    models.sort();
    assert_eq!(models, ["claude-sonnet-5", "deepseek-v4.1-flash"]);
}

#[test]
fn catalog_json_outputs_meta_and_count() {
    let sandbox = Sandbox::new();
    let cache = sandbox.path().join("models-cache.json");
    write_catalog(&cache);
    let cache_arg = cache.to_string_lossy().into_owned();
    let out = sandbox.run(&[
        "--source",
        "ide",
        "--ide-cache",
        &cache_arg,
        "--catalog-json",
    ]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let payload: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(payload["source"], "ide");
    assert_eq!(payload["count"], 2);
    assert_eq!(payload["models"].as_array().unwrap().len(), 2);
}

#[test]
fn export_all_into_directory() {
    let sandbox = Sandbox::new();
    let cache = sandbox.path().join("models-cache.json");
    write_catalog(&cache);
    let out_dir = sandbox.path().join("agents");
    let cache_arg = cache.to_string_lossy().into_owned();
    let out_arg = out_dir.to_string_lossy().into_owned();
    let out = sandbox.run(&[
        "--source",
        "ide",
        "--ide-cache",
        &cache_arg,
        "--export-agent",
        "all",
        "--export-path",
        &out_arg,
    ]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let mut names: Vec<String> = fs::read_dir(&out_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert!(names.contains(&"reformboss.opencode.json".to_string()));
    assert!(names.contains(&"reformboss.codex.toml".to_string()));
    assert!(names.contains(&"reformboss.cursor.txt".to_string()));
}

#[test]
fn api_key_requires_export_path() {
    let sandbox = Sandbox::new();
    let cache = sandbox.path().join("models-cache.json");
    write_catalog(&cache);
    let cache_arg = cache.to_string_lossy().into_owned();
    let out = sandbox.run(&[
        "--source",
        "ide",
        "--ide-cache",
        &cache_arg,
        "--export-agent",
        "opencode",
        "--api-key",
        "sk-test",
    ]);
    assert_eq!(code(&out), 1);
    assert!(stdout(&out).contains("--api-key требует --path"));
}

#[test]
fn api_key_goes_to_file_not_stdout() {
    let sandbox = Sandbox::new();
    let cache = sandbox.path().join("models-cache.json");
    write_catalog(&cache);
    let target = sandbox.path().join("agent.json");
    let cache_arg = cache.to_string_lossy().into_owned();
    let target_arg = target.to_string_lossy().into_owned();
    let out = sandbox.run(&[
        "--source",
        "ide",
        "--ide-cache",
        &cache_arg,
        "--export-agent",
        "opencode",
        "--api-key",
        "sk-test",
        "--export-path",
        &target_arg,
    ]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let text = stdout(&out);
    assert!(!text.contains("sk-test"));
    assert!(text.contains(&target_arg));
    assert!(fs::read_to_string(&target).unwrap().contains("sk-test"));
}

#[test]
fn missing_cache_exits_with_code_one() {
    let sandbox = Sandbox::new();
    let missing = sandbox.path().join("nope.json");
    let missing_arg = missing.to_string_lossy().into_owned();
    let out = sandbox.run(&[
        "--source",
        "ide",
        "--ide-cache",
        &missing_arg,
        "--catalog-json",
    ]);
    assert_eq!(code(&out), 1);
    assert!(stdout(&out).contains("каталог недоступен"));
}

#[test]
fn missing_config_reports_checked_paths() {
    let sandbox = Sandbox::new();
    let out = sandbox.run(&["--report"]);
    assert_eq!(code(&out), 1);
    let text = stdout(&out);
    assert!(text.contains("конфиг не найден:"));
    assert!(text.contains("проверены пути:"));
    assert!(text.contains("без конфига OpenCode работать не с чем"));
}

#[test]
fn config_check_accepts_healthy_config() {
    let sandbox = Sandbox::new();
    let config = sandbox.config();
    fs::write(
        &config,
        r#"{"providers": {"reformboss": {
            "settings": {"apiKey": "test-key", "baseURL": "https://x"},
            "models": {"gpt-5": {"name": "GPT 5"}}}}}"#,
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&config, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let out = sandbox.run(&["config", "check"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    assert!(stdout(&out).contains("Конфиг в порядке"));
}

#[test]
fn settings_command_saves_known_key_and_ignores_bad_one() {
    let sandbox = Sandbox::new();
    let out = sandbox.run(&["config", "settings", "backups_keep=5"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let saved: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(sandbox.settings_file()).unwrap()).unwrap();
    assert_eq!(saved["backups_keep"], 5);

    let out = sandbox.run(&["config", "settings", "nope=1"]);
    assert_eq!(code(&out), 0);
    let saved_text = fs::read_to_string(sandbox.settings_file()).unwrap();
    assert!(!saved_text.contains("nope"));
}

#[test]
fn telemetry_dump_shows_queue_and_off_switch() {
    let sandbox = Sandbox::new();
    assert_eq!(code(&sandbox.run(&["version"])), 0);
    let out = sandbox.run(&["config", "telemetry-dump"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("событий в очереди: 2"), "{text}");
    assert!(text.contains("command=version"), "{text}");
    assert!(text.contains("telemetry_enabled=false"), "{text}");
    assert!(text.contains("адрес отправки: не задан"), "{text}");
}

#[test]
fn telemetry_send_without_endpoint_is_not_an_error() {
    let sandbox = Sandbox::new();
    assert_eq!(code(&sandbox.run(&["version"])), 0);
    let out = sandbox.run(&["config", "telemetry-send"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    assert!(stdout(&out).contains("адрес отправки не задан"));
    let lines = fs::read_to_string(sandbox.telemetry_file()).unwrap();
    assert_eq!(lines.lines().count(), 2);
}

#[test]
fn settings_switch_stops_collection() {
    let sandbox = Sandbox::new();
    let out = sandbox.run(&["config", "settings", "telemetry_enabled=false"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr(&out));
    let before = fs::read_to_string(sandbox.telemetry_file())
        .unwrap()
        .lines()
        .count();
    assert_eq!(code(&sandbox.run(&["version"])), 0);
    let after = fs::read_to_string(sandbox.telemetry_file())
        .unwrap()
        .lines()
        .count();
    assert_eq!(before, after);
}

#[test]
fn no_telemetry_flag_skips_this_run() {
    let sandbox = Sandbox::new();
    assert_eq!(code(&sandbox.run(&["--no-telemetry", "version"])), 0);
    assert!(!sandbox.telemetry_file().exists());
    assert_eq!(code(&sandbox.run(&["version"])), 0);
    let lines = fs::read_to_string(sandbox.telemetry_file()).unwrap();
    assert_eq!(lines.lines().count(), 1);
}
