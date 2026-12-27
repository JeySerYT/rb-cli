//! Ядро Rust-версии rb-tui.
//!
//! Python-реализация остаётся эталоном поведения: модули переносятся по одному
//! и сверяются с `rb_tui/*.py` и тестами из `tests/`.

pub mod agent;
pub mod agents;
pub mod alerts;
pub mod api;
pub mod app;
pub mod catalog;
pub mod cli;
pub mod commands;
pub mod config;
pub mod console;
pub mod crash;
pub mod dashboard;
pub mod dashboard_view;
pub mod debug;
pub mod export;
pub mod guard;
pub mod http;
pub mod ide;
pub mod interactive;
pub mod metrics;
pub mod paths;
pub mod picker;
pub mod probe;
pub mod redact;
pub mod refs;
pub mod render;
pub mod schedule;
pub mod settings;
pub mod setup;
pub mod status;
pub mod sync;
pub mod telemetry;
pub mod textfit;
pub mod uninstall;
pub mod update;
pub mod utils;
