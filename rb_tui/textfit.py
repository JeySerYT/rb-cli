"""Раскладка текста: ширина с учётом ANSI и широких символов.

Основная реализация - в Rust (`rust/rb_tui_rs`). Если модуль не собран, работает
та же логика на Python: для обычного терминала разницы нет, а сборка остаётся
необязательной.
"""

import re
import unicodedata

try:  # необязательный ускоритель
    import rb_tui_rs as _rs
except ImportError:  # pragma: no cover - зависит от сборки
    _rs = None

_ANSI = re.compile(r"\x1b\[[0-9;?]*[A-Za-z]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b.")


def backend():
    """Какая реализация используется: `rust` или `python`."""
    return "rust" if _rs is not None else "python"


def _char_width(ch):
    if unicodedata.east_asian_width(ch) in ("W", "F"):
        return 2
    if ch in ("\r", "\n"):
        return 0
    return 1


def _python_width(text):
    plain = _ANSI.sub("", str(text))
    return sum(_char_width(ch) for ch in plain)


def visible_width(text):
    """Сколько колонок занимает строка, не считая ANSI-последовательностей."""
    if _rs is not None:
        return _rs.visible_width(str(text))
    return _python_width(text)


def _python_truncate(text, limit, ellipsis="…"):
    text = str(text)
    if limit <= 0:
        return ""
    if _python_width(text) <= limit:
        return text
    budget = max(0, limit - _python_width(ellipsis))
    out = []
    width = 0
    i = 0
    while i < len(text):
        match = _ANSI.match(text, i)
        if match:
            out.append(match.group(0))
            i = match.end()
            continue
        ch = text[i]
        size = _char_width(ch)
        if width + size > budget:
            break
        out.append(ch)
        width += size
        i += 1
    out.append(ellipsis)
    return "".join(out)


def truncate(text, limit, ellipsis="…"):
    """Обрезать строку по видимой ширине и добавить многоточие."""
    if _rs is not None:
        return _rs.truncate(str(text), int(limit), ellipsis)
    return _python_truncate(text, int(limit), ellipsis)


def _python_pad(text, width):
    current = _python_width(text)
    if current >= width:
        return str(text)
    return str(text) + " " * (width - current)


def pad(text, width):
    """Дополнить строку пробелами до нужной видимой ширины."""
    if _rs is not None:
        return _rs.pad(str(text), int(width))
    return _python_pad(text, int(width))
