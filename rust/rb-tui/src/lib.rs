//! Ядро Rust-версии rb-tui.
//!
//! Python-реализация остаётся эталоном поведения: модули переносятся по одному
//! и сверяются с `rb_tui/*.py` и тестами из `tests/`.

pub mod config;
pub mod paths;
pub mod settings;
pub mod utils;
