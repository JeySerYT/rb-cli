"""Кроссплатформенная консоль: UTF-8, ANSI и пауза перед закрытием окна."""

import os
import sys

from rb_tui import textfit

# ENABLE_VIRTUAL_TERMINAL_PROCESSING
_VT_FLAG = 0x0004
_STD_HANDLES = (-11, -12)  # STD_OUTPUT_HANDLE, STD_ERROR_HANDLE
_ANSI_OK = False


def _reconfigure(stream):
    """Перевести поток в UTF-8, чтобы эмодзи не падали на cp1251/cp866."""
    reconfigure = getattr(stream, "reconfigure", None)
    if not callable(reconfigure):
        return False
    try:
        reconfigure(encoding="utf-8", errors="replace")
        return True
    except (AttributeError, OSError, ValueError):
        return False


def enable_ansi():
    """Включить VT-последовательности в консоли Windows. Best-effort."""
    if os.name != "nt":
        return True
    try:
        import ctypes

        kernel32 = ctypes.windll.kernel32
        ok = False
        for handle_id in _STD_HANDLES:
            handle = kernel32.GetStdHandle(handle_id)
            mode = ctypes.c_uint32()
            if not kernel32.GetConsoleMode(handle, ctypes.byref(mode)):
                continue
            if kernel32.SetConsoleMode(handle, mode.value | _VT_FLAG):
                ok = True
        return ok
    except Exception:
        return False


def setup():
    """Подготовить потоки. Вызывается один раз при импорте utils.

    Возвращает True, если цветной вывод поддерживается на этой платформе.
    """
    global _ANSI_OK
    for stream in (sys.stdout, sys.stderr, sys.stdin):
        _reconfigure(stream)
    if os.name == "nt":
        _ANSI_OK = enable_ansi()
        return _ANSI_OK
    _ANSI_OK = True
    return True


def can_color(stream=None):
    stream = stream or sys.stdout
    try:
        return bool(stream.isatty())
    except Exception:
        return False


def terminal_width(default=80, minimum=40, maximum=120):
    """Ширина терминала с разумными границами.

    В пайпах `shutil.get_terminal_size` возвращает 80, и это нормально:
    компактный экран должен помещаться и туда.
    """
    try:
        import shutil

        width = shutil.get_terminal_size((default, 24)).columns
    except Exception:
        width = default
    return max(minimum, min(maximum, int(width or default)))


def fit(text, limit):
    """Обрезать строку по видимой ширине, добавив многоточие."""
    if limit <= 0:
        return ""
    return textfit.truncate(text, limit)


def clear_screen():
    """Очистить экран и историю прокрутки, если это живой терминал.

    В пайпах и CI ничего не делаем: там очистка только мусорит в логах.
    """
    if not can_color() or not _ANSI_OK:
        return False
    try:
        sys.stdout.write("\033[2J\033[3J\033[H")
        sys.stdout.flush()
        return True
    except (OSError, ValueError):
        return False


def write_frame(text, stream=None):
    """Вывести готовый кадр одним write.

    На Windows консоль перерисовывается на каждый print(), поэтому кадр
    собирают в строку и отдают одной записью: так вывод не «печатается»
    построчно на глазах.
    """
    if not text:
        return
    stream = stream or sys.stdout
    if not text.endswith("\n"):
        text += "\n"
    try:
        stream.write(text)
        stream.flush()
    except (OSError, ValueError):
        pass


def wait_before_exit(message="\nНажми Enter, чтобы закрыть окно..."):
    """Не дать окну консоли закрыться сразу после ошибки.

    Актуально для Windows, где бинарник запускают двойным кликом. В пайпах,
    CI и OpenCode stdin не терминал – ничего не спрашиваем.
    """
    if os.name != "nt":
        return
    if os.environ.get("RB_TUI_NO_PAUSE"):
        return
    try:
        if not sys.stdin or not sys.stdin.isatty():
            return
        input(message)
    except (EOFError, KeyboardInterrupt):
        pass