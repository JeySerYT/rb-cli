//! Консоль: VT-режим Windows, ширина терминала, очистка экрана и кадры.
//!
//! Порт `rb_tui/console.py`. В Rust потоки уже UTF-8, поэтому перекодировка
//! `reconfigure` не нужна; остаётся включить VT-последовательности на
//! Windows и не писать escape-коды в пайпы и CI.

use std::io::{self, IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::textfit;

/// `ENABLE_VIRTUAL_TERMINAL_PROCESSING` для `SetConsoleMode`.
#[cfg(windows)]
const VT_FLAG: u32 = 0x0004;
/// STD_OUTPUT_HANDLE и STD_ERROR_HANDLE в виде `u32` (DWORD).
#[cfg(windows)]
const STD_HANDLES: [u32; 2] = [(-11i32) as u32, (-12i32) as u32];

static ANSI_OK: AtomicBool = AtomicBool::new(false);

#[cfg(windows)]
fn enable_ansi_windows() -> bool {
    use std::ffi::c_void;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetStdHandle(std_handle: u32) -> *mut c_void;
        fn GetConsoleMode(handle: *mut c_void, mode: *mut u32) -> i32;
        fn SetConsoleMode(handle: *mut c_void, mode: u32) -> i32;
    }

    let mut ok = false;
    for handle_id in STD_HANDLES {
        unsafe {
            let handle = GetStdHandle(handle_id);
            let mut mode: u32 = 0;
            if GetConsoleMode(handle, &mut mode) == 0 {
                continue;
            }
            if SetConsoleMode(handle, mode | VT_FLAG) != 0 {
                ok = true;
            }
        }
    }
    ok
}

/// Включить VT-последовательности в консоли Windows. Best-effort.
pub fn enable_ansi() -> bool {
    #[cfg(windows)]
    {
        enable_ansi_windows()
    }
    #[cfg(not(windows))]
    {
        true
    }
}

/// Подготовить консоль. Возвращает `true`, если цветной вывод поддерживается.
pub fn setup() -> bool {
    let ok = enable_ansi();
    ANSI_OK.store(ok, Ordering::SeqCst);
    ok
}

/// Был ли `setup` успешным: без этого `clear_screen` молчит.
pub fn ansi_ok() -> bool {
    ANSI_OK.load(Ordering::SeqCst)
}

/// Можно ли раскрашивать вывод в переданный поток.
pub fn can_color(is_tty: bool) -> bool {
    is_tty
}

/// Цвет нужен и возможен: stdout - терминал и `NO_COLOR` не задан.
pub fn color_enabled() -> bool {
    can_color(io::stdout().is_terminal()) && std::env::var_os("NO_COLOR").is_none()
}

/// Ширина терминала с разумными границами.
///
/// В пайпах `crossterm` возвращает ошибку или 80, и это нормально:
/// компактный экран должен помещаться и туда.
pub fn terminal_width_bounds(default: usize, minimum: usize, maximum: usize) -> usize {
    let width = match crossterm::terminal::size() {
        Ok((columns, _)) => columns as usize,
        Err(_) => default,
    };
    let width = if width == 0 { default } else { width };
    maximum.min(width).max(minimum)
}

/// Ширина терминала по умолчанию: 80, от 40 до 120 колонок.
pub fn terminal_width() -> usize {
    terminal_width_bounds(80, 40, 120)
}

/// Обрезать строку по видимой ширине, добавив многоточие.
pub fn fit(text: &str, limit: i64) -> String {
    if limit <= 0 {
        String::new()
    } else {
        textfit::truncate(text, limit as usize)
    }
}

/// Очистить экран и историю прокрутки, если это живой терминал.
///
/// В пайпах и CI ничего не делаем: там очистка только мусорит в логах.
pub fn clear_screen() -> bool {
    if !can_color(io::stdout().is_terminal()) || !ansi_ok() {
        return false;
    }
    let mut out = io::stdout().lock();
    out.write_all(b"\x1b[2J\x1b[3J\x1b[H").is_ok() && out.flush().is_ok()
}

/// Вывести готовый кадр одним write и вернуть `true`, если запись удалась.
///
/// На Windows консоль перерисовывается на каждый `print()`, поэтому кадр
/// собирают в строку и отдают одной записью: так вывод не «печатается»
/// построчно на глазах.
pub fn write_frame_to<W: Write>(text: &str, stream: &mut W) -> bool {
    if text.is_empty() {
        return true;
    }
    let mut frame = text.to_string();
    if !frame.ends_with('\n') {
        frame.push('\n');
    }
    stream.write_all(frame.as_bytes()).is_ok() && stream.flush().is_ok()
}

/// `write_frame_to` в stdout.
pub fn write_frame(text: &str) -> bool {
    let mut out = io::stdout().lock();
    write_frame_to(text, &mut out)
}

/// Не дать окну консоли закрыться сразу после ошибки.
///
/// Актуально для Windows, где бинарник запускают двойным кликом. В пайпах,
/// CI и OpenCode stdin не терминал – ничего не спрашиваем.
pub fn wait_before_exit(message: &str) {
    if !cfg!(windows) {
        return;
    }
    if std::env::var_os("RB_TUI_NO_PAUSE").is_some() {
        return;
    }
    if !io::stdin().is_terminal() {
        return;
    }
    let mut line = String::new();
    let _ = {
        let mut out = io::stdout();
        let _ = out.write_all(message.as_bytes());
        let _ = out.flush();
        let _ = io::stdin().read_line(&mut line);
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_returns_bool() {
        let _ = setup();
        let _ = ansi_ok();
    }

    #[test]
    fn non_tty_has_no_color() {
        assert!(!can_color(false));
        assert!(can_color(true));
    }

    #[test]
    fn terminal_width_is_clamped() {
        let width = terminal_width();
        assert!((40..=120).contains(&width));
        let bounded = terminal_width_bounds(300, 40, 120);
        assert!((40..=120).contains(&bounded));
        let narrow = terminal_width_bounds(90, 100, 120);
        assert!((100..=120).contains(&narrow));
    }

    #[test]
    fn fit_respects_limit() {
        assert_eq!(fit("abcdef", 0), "");
        assert_eq!(fit("abcdef", -1), "");
        assert_eq!(fit("abcdef", 4), "abc…");
        assert_eq!(fit("abc", 10), "abc");
    }

    #[test]
    fn write_frame_adds_single_newline() {
        let mut out = Vec::new();
        assert!(write_frame_to("кадр", &mut out));
        assert_eq!(String::from_utf8(out).unwrap(), "кадр\n");

        let mut out = Vec::new();
        assert!(write_frame_to("кадр\n", &mut out));
        assert_eq!(String::from_utf8(out).unwrap(), "кадр\n");

        let mut out = Vec::new();
        assert!(write_frame_to("", &mut out));
        assert!(out.is_empty());
    }

    #[test]
    fn clear_screen_is_silent_without_setup() {
        ANSI_OK.store(false, Ordering::SeqCst);
        assert!(!clear_screen());
    }
}
