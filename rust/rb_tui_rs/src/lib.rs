//! Необязательный ускоритель раскладки текста для rb-tui.
//!
//! Python-версия живёт в `rb_tui/textfit.py` и используется, если этот модуль
//! не собран. Здесь те же правила: ANSI-последовательности не занимают ширину,
//! широкие иероглифы и эмодзи занимают две колонки.

use pyo3::prelude::*;

fn is_wide(ch: char) -> bool {
    let code = ch as u32;
    matches!(
        code,
        0x1100..=0x115F
            | 0x2E80..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE6F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F300..=0x1F64F
            | 0x1F900..=0x1F9FF
            | 0x20000..=0x3FFFD
    )
}

/// Пропустить ANSI CSI/OSC-последовательность, начавшуюся с ESC.
fn ansi_len(chars: &[char], start: usize) -> usize {
    let mut i = start + 1;
    if i >= chars.len() {
        return 1;
    }
    match chars[i] {
        '[' => {
            i += 1;
            while i < chars.len() {
                let c = chars[i];
                i += 1;
                if ('@'..='~').contains(&c) {
                    break;
                }
            }
            i - start
        }
        ']' => {
            i += 1;
            while i < chars.len() {
                if chars[i] == '\x07' {
                    i += 1;
                    break;
                }
                if chars[i] == '\x1b' && i + 1 < chars.len() && chars[i + 1] == '\\' {
                    i += 2;
                    break;
                }
                i += 1;
            }
            i - start
        }
        _ => 2,
    }
}

fn width_chars(chars: &[char]) -> usize {
    let mut width = 0;
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\x1b' {
            i += ansi_len(chars, i);
            continue;
        }
        if chars[i] == '\r' || chars[i] == '\n' {
            i += 1;
            continue;
        }
        width += if is_wide(chars[i]) { 2 } else { 1 };
        i += 1;
    }
    width
}

#[pyfunction]
fn visible_width(text: &str) -> usize {
    let chars: Vec<char> = text.chars().collect();
    width_chars(&chars)
}

#[pyfunction]
#[pyo3(signature = (text, limit, ellipsis="…"))]
fn truncate(text: &str, limit: usize, ellipsis: &str) -> String {
    if limit == 0 {
        return String::new();
    }
    let chars: Vec<char> = text.chars().collect();
    if width_chars(&chars) <= limit {
        return text.to_string();
    }
    let ellipsis_width = {
        let e: Vec<char> = ellipsis.chars().collect();
        width_chars(&e)
    };
    let budget = limit.saturating_sub(ellipsis_width.min(limit));
    let mut out = String::new();
    let mut width = 0;
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\x1b' {
            let len = ansi_len(&chars, i);
            out.extend(&chars[i..i + len]);
            i += len;
            continue;
        }
        let w = if is_wide(chars[i]) { 2 } else { 1 };
        if width + w > budget {
            break;
        }
        out.push(chars[i]);
        width += w;
        i += 1;
    }
    out.push_str(ellipsis);
    out
}

#[pyfunction]
fn pad(text: &str, width: usize) -> String {
    let current = {
        let chars: Vec<char> = text.chars().collect();
        width_chars(&chars)
    };
    if current >= width {
        return text.to_string();
    }
    let mut out = text.to_string();
    out.push_str(&" ".repeat(width - current));
    out
}

#[pymodule]
fn rb_tui_rs(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(visible_width, m)?)?;
    m.add_function(wrap_pyfunction!(truncate, m)?)?;
    m.add_function(wrap_pyfunction!(pad, m)?)?;
    Ok(())
}
