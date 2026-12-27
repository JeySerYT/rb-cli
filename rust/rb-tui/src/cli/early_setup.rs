//! Офлайн-команды после notify_update: расписание, агенты, setup и doctor.

use std::io;

use chrono::Local;

use super::helpers::{self, WAIT_MESSAGE};
use super::parser::Args;
use crate::agents;
use crate::app::AppPaths;
use crate::console;
use crate::debug;
use crate::paths;
use crate::schedule;
use crate::setup;
use crate::status;
use crate::utils::Paint;

/// Продолжение ранней части `main()` после `notify_update_available`.
pub fn dispatch(paint: &Paint, paths: &AppPaths, args: &Args) -> Option<i32> {
    if let Some(action) = &args.schedule {
        let every = args
            .every
            .filter(|value| *value != 0)
            .unwrap_or(schedule::DEFAULT_EVERY as i64)
            .max(0) as u64;
        let probe = args
            .probe_budget
            .map(|value| value.max(0) as u64)
            .unwrap_or(schedule::DEFAULT_PROBE);
        let (ok, message) = match action.as_str() {
            "install" => {
                let result = schedule::install(every, probe, None);
                let (every_s, probe_s, ok_s) = (
                    every.to_string(),
                    probe.to_string(),
                    if result.0 { "true" } else { "false" },
                );
                debug::event(
                    "schedule",
                    "install",
                    &[
                        ("every", &every_s),
                        ("probe", &probe_s),
                        ("ok", ok_s),
                        ("detail", result.1.as_str()),
                    ],
                );
                result
            }
            "remove" => {
                let result = schedule::uninstall(None);
                let ok_s = if result.0 { "true" } else { "false" };
                debug::event(
                    "schedule",
                    "remove",
                    &[("ok", ok_s), ("detail", result.1.as_str())],
                );
                result
            }
            _ => schedule::status(None),
        };
        println!(
            "{}",
            if ok {
                paint.green(&format!("  {message}"))
            } else {
                paint.red(&format!("  {message}"))
            }
        );
        if action == "status" && status::enabled() {
            let report = status::load(&paths.status_cache());
            let line = status::status_line(report.as_ref(), Local::now());
            println!("{}", paint.dim(&format!("  {line}")));
        }
        if !ok && action != "status" {
            return Some(1);
        }
        return Some(0);
    }

    if args.list_agents {
        for name in agents::targets() {
            println!("  {:<10} {}", name, agents::label(name));
        }
        return Some(0);
    }

    if args.setup {
        let (settings_map, _models) = helpers::optional_config(paths);
        let env = paths::env_map();
        let home = paths::home_dir(&env);
        let ctx = setup::Context::from_paths(paths, env, home, *paint);
        let options = setup::RunOptions {
            key: args.key.clone(),
            base_url: args.base_url.clone(),
            agents: args.agents.clone(),
            dry_run: args.dry_run,
            interactive: None,
        };
        let mut out = io::stdout();
        let (_lines, code) = setup::run(options, &ctx, &settings_map, &mut out);
        if code != 0 {
            console::wait_before_exit(WAIT_MESSAGE);
        }
        return Some(code);
    }

    if args.doctor {
        let (settings_map, _models) = helpers::optional_config(paths);
        let env = paths::env_map();
        let home = paths::home_dir(&env);
        let ctx = setup::Context::from_paths(paths, env, home, *paint);
        let mut out = io::stdout();
        let code = setup::doctor(&settings_map, &ctx, &mut out);
        if code != 0 {
            console::wait_before_exit(WAIT_MESSAGE);
        }
        return Some(code);
    }

    None
}
