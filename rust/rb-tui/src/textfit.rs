//! Видимая ширина строк с ANSI-последовательностями и широкими символами.
//!
//! Порт `rb_tui/textfit.py` и Rust-ускорителя `rb_tui_rs`: ANSI-коды не
//! занимают колонок, иероглифы и эмодзи занимают две, переводы строк - ноль.
//! Ширина символов повторяет `unicodedata.east_asian_width` в диапазонах
//! `W`/`F`; полная таблица Unicode не тянется, потому что для консоли
//! достаточно широких блоков CJK, полноширинных форм и эмодзи.

use std::sync::OnceLock;

use regex::Regex;

fn ansi_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\x1b\[[0-9;?]*[A-Za-z]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b.")
            .expect("ANSI-шаблон")
    })
}

/// Восточноазиатская ширина `W` или `F`: символ занимает две колонки.
fn is_wide(ch: char) -> bool {
    let code = ch as u32;
    matches!(
        code,
        0x1100..=0x115F
            | 0x231A..=0x231B
            | 0x2329..=0x232A
            | 0x23E9..=0x23EC
            | 0x23F0
            | 0x23F3
            | 0x25FD..=0x25FE
            | 0x2614..=0x2615
            | 0x2648..=0x2653
            | 0x267F
            | 0x2693
            | 0x26A1
            | 0x26AA..=0x26AB
            | 0x26BD..=0x26BE
            | 0x26C4..=0x26C5
            | 0x26CE
            | 0x26D4
            | 0x26EA
            | 0x26F2..=0x26F3
            | 0x26F5
            | 0x26FA
            | 0x26FD
            | 0x2705
            | 0x270A..=0x270B
            | 0x2728
            | 0x274C
            | 0x274E
            | 0x2753..=0x2755
            | 0x2757
            | 0x2795..=0x2797
            | 0x27B0
            | 0x27BF
            | 0x2B1B..=0x2B1C
            | 0x2B50
            | 0x2B55
            | 0x2E80..=0x2E99
            | 0x2E9B..=0x2EF3
            | 0x2F00..=0x2FD5
            | 0x2FF0..=0x2FFF
            | 0x3000..=0x303E
            | 0x3041..=0x3096
            | 0x3099..=0x30FF
            | 0x3105..=0x312F
            | 0x3131..=0x318E
            | 0x3190..=0x31E3
            | 0x31F0..=0x321E
            | 0x3220..=0x3247
            | 0x3250..=0x4DBF
            | 0x4E00..=0xA48C
            | 0xA490..=0xA4C6
            | 0xA960..=0xA97C
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE19
            | 0xFE30..=0xFE52
            | 0xFE54..=0xFE66
            | 0xFE68..=0xFE6B
            | 0xFF01..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x16FE0..=0x16FE4
            | 0x17000..=0x187F7
            | 0x18800..=0x18CD5
            | 0x1B000..=0x1B2FB
            | 0x1F004
            | 0x1F0CF
            | 0x1F18E
            | 0x1F191..=0x1F19A
            | 0x1F200..=0x1F202
            | 0x1F210..=0x1F23B
            | 0x1F240..=0x1F248
            | 0x1F250..=0x1F251
            | 0x1F260..=0x1F265
            | 0x1F300..=0x1F320
            | 0x1F32D..=0x1F335
            | 0x1F337..=0x1F37C
            | 0x1F37E..=0x1F393
            | 0x1F3A0..=0x1F3CA
            | 0x1F3CF..=0x1F3D3
            | 0x1F3E0..=0x1F3F0
            | 0x1F3F4
            | 0x1F3F8..=0x1F43E
            | 0x1F440
            | 0x1F442..=0x1F4FC
            | 0x1F4FF..=0x1F53D
            | 0x1F54B..=0x1F54E
            | 0x1F550..=0x1F567
            | 0x1F57A
            | 0x1F595..=0x1F596
            | 0x1F5A4
            | 0x1F5FB..=0x1F64F
            | 0x1F680..=0x1F6C5
            | 0x1F6CC
            | 0x1F6D0..=0x1F6D2
            | 0x1F6D5..=0x1F6D7
            | 0x1F6EB..=0x1F6EC
            | 0x1F6F4..=0x1F6FC
            | 0x1F7E0..=0x1F7EB
            | 0x1F90C..=0x1F93A
            | 0x1F93C..=0x1F945
            | 0x1F947..=0x1F978
            | 0x1F97A..=0x1F9CB
            | 0x1F9CD..=0x1F9FF
            | 0x1FA70..=0x1FA74
            | 0x1FA78..=0x1FA7A
            | 0x1FA80..=0x1FA86
            | 0x1FA90..=0x1FAA8
            | 0x1FAB0..=0x1FAB6
            | 0x1FAC0..=0x1FAC2
            | 0x1FAD0..=0x1FAD6
            | 0x20000..=0x3FFFD
    )
}

/// Ширина одного символа без учёта escape-последовательностей.
pub fn char_width(ch: char) -> usize {
    if ch == '\r' || ch == '\n' {
        0
    } else if is_wide(ch) {
        2
    } else {
        1
    }
}

/// Убрать ANSI-последовательности из строки.
pub fn strip_ansi(text: &str) -> String {
    ansi_re().replace_all(text, "").to_string()
}

/// Сколько колонок занимает строка, не считая ANSI-последовательностей.
pub fn visible_width(text: &str) -> usize {
    strip_ansi(text).chars().map(char_width).sum()
}

/// Обрезать строку по видимой ширине и добавить многоточие.
pub fn truncate(text: &str, limit: usize) -> String {
    truncate_with(text, limit, "…")
}

/// Вариант `truncate` с собственным многоточием.
pub fn truncate_with(text: &str, limit: usize, ellipsis: &str) -> String {
    if limit == 0 {
        return String::new();
    }
    if visible_width(text) <= limit {
        return text.to_string();
    }
    let budget = limit.saturating_sub(visible_width(ellipsis));
    let re = ansi_re();
    let mut out = String::new();
    let mut width = 0usize;
    let mut i = 0usize;
    while i < text.len() {
        if let Some(found) = re.find_at(text, i) {
            if found.start() == i {
                out.push_str(found.as_str());
                i = found.end();
                continue;
            }
        }
        let Some(ch) = text[i..].chars().next() else {
            break;
        };
        let size = char_width(ch);
        if width + size > budget {
            break;
        }
        out.push(ch);
        width += size;
        i += ch.len_utf8();
    }
    out.push_str(ellipsis);
    out
}

/// Дополнить строку пробелами до нужной видимой ширины.
pub fn pad(text: &str, width: usize) -> String {
    let current = visible_width(text);
    if current >= width {
        return text.to_string();
    }
    let mut out = text.to_string();
    out.push_str(&" ".repeat(width - current));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_width() {
        assert_eq!(visible_width("abc"), 3);
    }

    #[test]
    fn ansi_is_invisible() {
        assert_eq!(visible_width("\x1b[31mabc\x1b[0m"), 3);
        assert_eq!(visible_width("\x1b]0;заголовок\x07abc"), 3);
    }

    #[test]
    fn wide_chars_take_two_columns() {
        assert_eq!(visible_width("模型"), 4);
        assert_eq!(visible_width("a模b"), 4);
    }

    #[test]
    fn truncate_plain() {
        assert_eq!(truncate("abcdef", 4), "abc…");
        assert_eq!(truncate("abc", 10), "abc");
        assert_eq!(truncate("abcdef", 0), "");
    }

    #[test]
    fn truncate_skips_ansi() {
        let text = truncate("\x1b[31mabcdef\x1b[0m", 4);
        assert!(text.contains('…'));
        assert_eq!(visible_width(&text), 4);
    }

    #[test]
    fn truncate_wide_chars_fits_budget() {
        let text = truncate("模型模型", 5);
        assert_eq!(visible_width(&text), 5);
        assert_eq!(text, "模型…");
    }

    #[test]
    fn pad_adds_spaces_to_visible_width() {
        assert_eq!(visible_width(&pad("ab", 5)), 5);
        assert_eq!(pad("ab", 5), "ab   ");
        assert_eq!(pad("abcdef", 3), "abcdef");
        assert_eq!(pad("模型", 5), "模型 ");
    }
}
