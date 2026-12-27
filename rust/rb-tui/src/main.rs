//! Точка входа Rust-версии rb-tui: тонкая обёртка над `rb_tui::cli`.

use std::process::ExitCode;

fn main() -> ExitCode {
    let code = rb_tui::cli::run_from_env();
    if code == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(code as u8)
    }
}
