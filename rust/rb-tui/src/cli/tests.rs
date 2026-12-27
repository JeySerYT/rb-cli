//! Тесты разбора, проверки и помощников CLI по мотивам `tests/test_cli.py`.

use super::helpers;
use super::parser::{self, Args};
use super::validate::validate_args;
use crate::app::AppPaths;
use crate::utils;

fn parse_strs(argv: &[&str]) -> Result<Args, String> {
    let owned: Vec<String> = argv.iter().map(|item| (*item).to_string()).collect();
    parser::parse(&owned)
}

fn parse(argv: &[&str]) -> Args {
    parse_strs(argv).expect("аргументы должны разобраться")
}

fn assert_invalid(argv: &[&str]) {
    let args = parse(argv);
    assert!(
        validate_args(&args).is_err(),
        "ожидалась ошибка проверки для {argv:?}"
    );
}

#[test]
fn legacy_verbs_still_work() {
    assert!(parse(&["sync"]).sync);
    assert!(parse(&["report"]).report);
    assert_eq!(
        parse(&["schedule", "install"]).schedule.as_deref(),
        Some("install")
    );
    let args = parse(&["daemon", "--every", "60"]);
    assert!(args.daemon);
    assert_eq!(args.every, Some(60));
    assert_eq!(parse(&["top", "5"]).top, Some(5));
    assert!(parse(&["config-check"]).config_check);
    assert!(parse(&["watch"]).watch);
}

#[test]
fn commands_reach_the_same_attributes() {
    assert!(parse(&["sync"]).sync);
    assert_eq!(
        parse(&["probe", "gpt-5"]).probe_model.as_deref(),
        Some("gpt-5")
    );
    let args = parse(&["stats", "top", "5", "--sort", "tps"]);
    assert_eq!((args.top, args.sort.as_deref()), (Some(5), Some("tps")));
    let args = parse(&["agent", "install", "--every", "600"]);
    assert_eq!(
        (args.schedule.as_deref(), args.every),
        (Some("install"), Some(600))
    );
    let args = parse(&["config", "settings", "backups_keep=5"]);
    assert_eq!(args.settings, Some(vec!["backups_keep=5".to_string()]));
    let args = parse(&["bench", "a", "b"]);
    assert_eq!(args.compare, Some(vec!["a".to_string(), "b".to_string()]));
    assert!(parse(&["update", "--check"]).update_check);
    let args = parse(&["serve", "stop"]);
    assert!(args.serve);
    assert_eq!(args.serve_action.as_deref(), Some("stop"));
    assert_eq!(
        parse(&["serve", "status"]).serve_action.as_deref(),
        Some("status")
    );
    assert_eq!(parse(&["agent", "log"]).agent_log, Some(20));
    assert_eq!(parse(&["agent", "log", "5"]).agent_log, Some(5));
    assert_eq!(parse(&["agent", "log", "--lines", "7"]).agent_log, Some(7));
    assert_eq!(parse(&["debug"]).debug_log, Some(40));
    assert!(parse(&["debug", "--clear"]).debug_clear);
    assert_eq!(parse(&["debug", "10"]).debug_log, Some(10));
    assert!(parse(&["version"]).version);
}

#[test]
fn flags_work_on_both_sides_of_the_command() {
    assert_eq!(
        parse(&["--base-url", "X", "serve"]).base_url.as_deref(),
        Some("X")
    );
    assert_eq!(
        parse(&["serve", "--base-url", "Y"]).base_url.as_deref(),
        Some("Y")
    );
    assert_eq!(parse(&["stats", "--source", "api"]).source.as_str(), "api");
}

#[test]
fn export_alone_is_not_a_summary() {
    let args = parse(&["stats", "--json", "m.json"]);
    assert_eq!(args.json.as_deref(), Some("m.json"));
    assert!(!args.stats);
}

#[test]
fn help_lists_commands_not_flags() {
    let text = parser::help_text();
    for name in ["sync", "serve", "agent", "config", "stats"] {
        assert!(text.contains(name), "в справке нет {name}");
    }
    assert!(!text.contains("--probe-model MODEL"));
    assert!(!text.contains("--serve-port SERVE_PORT"));
    assert!(!text.contains("[--sync]"));
    assert!(text.lines().count() <= 55);
}

#[test]
fn telemetry_commands_and_flag() {
    assert!(parse(&["config", "telemetry-dump"]).telemetry_dump);
    assert!(parse(&["config", "telemetry-send"]).telemetry_send);
    assert!(parse(&["--no-telemetry", "sync"]).no_telemetry);
    assert!(parse(&["sync", "--no-telemetry"]).no_telemetry);
    assert!(!parse(&["sync"]).no_telemetry);
}

#[test]
fn unknown_command_fails() {
    assert!(parse_strs(&["nope"]).is_err());
}

#[test]
fn unknown_is_untouched() {
    let argv = vec!["nope".to_string()];
    assert_eq!(parser::expand_subcommands(&argv), argv);
}

#[test]
fn telemetry_action_rejects_other_options() {
    assert_invalid(&["config", "telemetry-dump", "--backups", "3"]);
    assert_invalid(&["config", "telemetry-send", "лишнее"]);
    assert_invalid(&["config", "telemetry-dump", "--model", "gpt-5"]);
}

#[test]
fn two_actions_conflict() {
    assert_invalid(&["--sync", "--report"]);
}

#[test]
fn every_requires_daemon_or_schedule() {
    assert_invalid(&["--every", "60"]);
    let args = parse(&["--daemon", "--every", "60", "--probe-budget", "1"]);
    validate_args(&args).unwrap();
    let args = parse(&[
        "--schedule",
        "install",
        "--every",
        "300",
        "--probe-budget",
        "1",
    ]);
    validate_args(&args).unwrap();
}

#[test]
fn probe_budget_requires_a_probe_action() {
    assert_invalid(&["--probe-budget", "5"]);
}

#[test]
fn command_scoped_conflicts() {
    assert_invalid(&["stats", "top", "abc"]);
    assert_invalid(&["stats", "search"]);
    assert_invalid(&["stats", "history"]);
    assert_invalid(&["stats", "filter"]);
    assert_invalid(&["stats", "--sort", "tps"]);
    assert_invalid(&["agent", "--lines", "5"]);
    assert_invalid(&["agent", "status", "5"]);
    assert_invalid(&["agent", "status", "--every", "60"]);
    assert_invalid(&["config", "--backups", "7"]);
    assert_invalid(&["config", "tag", "only-model"]);
    assert_invalid(&["bench", "a", "b", "--speed"]);
    assert_invalid(&["debug", "10", "--clear"]);
}

#[test]
fn prune_both_kinds_is_one_action() {
    let args = parse(&["config", "prune"]);
    assert_eq!(
        (args.prune_backups, args.prune_metrics),
        (Some(30), Some(90))
    );
    validate_args(&args).unwrap();
}

#[test]
fn config_prune_split() {
    let args = parse(&["config", "prune", "--backups", "7"]);
    assert_eq!((args.prune_backups, args.prune_metrics), (Some(7), None));
    validate_args(&args).unwrap();
}

#[test]
fn optional_config_missing_is_empty() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = AppPaths::new(tmp.path().join("missing.jsonc"), tmp.path().join("cache"));
    let (settings, models) = helpers::optional_config(&paths);
    assert!(settings.is_empty());
    assert!(models.is_empty());
}

#[test]
fn tags_are_set_and_removed() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = AppPaths::new(tmp.path().join("opencode.json"), tmp.path().join("cache"));
    paths.ensure_cache().unwrap();
    helpers::set_tag(&paths, "gpt-5", "work");
    let tags = utils::load_tags(&paths.cache);
    assert_eq!(tags.get("gpt-5").map(String::as_str), Some("work"));
    helpers::set_tag(&paths, "gpt-5", "");
    let tags = utils::load_tags(&paths.cache);
    assert!(tags.is_empty());
}

#[test]
fn python_number_formatting() {
    assert_eq!(helpers::py_opt(None), "None");
    assert_eq!(helpers::py_opt(Some(1.0)), "1.0");
    assert_eq!(helpers::py_opt(Some(0.25)), "0.25");
    assert_eq!(helpers::py_number(2.0), "2.0");
}
