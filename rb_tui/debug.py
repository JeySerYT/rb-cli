"""Папка отладки: все ошибки и события в одном месте.

Пока инструмент обкатывается, жёсткие лимиты проб только мешают: непонятно,
что именно сломалось. Поэтому каждый сбой, каждая неудачная проба и каждый
цикл фонового агента пишутся в `%LOCALAPPDATA%\\rb-tui\\debug` (Linux/macOS -
`~/.cache/...`). Формат - JSON Lines: одну строку легко найти глазами и
разобрать скриптом.

Секреты вычищаются: ключи, bearer-токены и ссылки с токенами в логи не
попадают.
"""

import json
import os
import platform
import re
import sys
import threading
import time
import traceback
from datetime import datetime

from rb_tui.utils import CACHE

DEBUG_DIR = os.path.join(CACHE, "debug")
ERROR_LOG = os.path.join(DEBUG_DIR, "errors.jsonl")
EVENT_LOG = os.path.join(DEBUG_DIR, "events.jsonl")
TRACE_DIR = os.path.join(DEBUG_DIR, "tracebacks")

MAX_LOG_BYTES = 2 * 1024 * 1024
MAX_TRACES = 60
MAX_TEXT = 4000

_ANSI = re.compile(r"\x1b\[[0-9;?]*[A-Za-z]")
_SECRETS = (
    (re.compile(r"(?i)(api[_-]?key\"?\s*[:=]\s*\"?)([^\s\"',}]+)"), r"\1<скрыто>"),
    (re.compile(r"(?i)(bearer\s+)([A-Za-z0-9._\-]{8,})"), r"\1<скрыто>"),
    (re.compile(r"\bsk-[A-Za-z0-9_\-]{8,}"), "sk-<скрыто>"),
    (re.compile(r"(?i)https?://[^\s\"'<>]*(?:token|secret|webhook|hooks\.slack\.com|api\.telegram\.org/bot)[^\s\"'<>]*"),
     "<ссылка с секретом скрыта>"),
)

_lock = threading.Lock()
_installed = False


def _redact(value):
    text = _ANSI.sub("", str(value if value is not None else ""))
    for pattern, replacement in _SECRETS:
        text = pattern.sub(replacement, text)
    home = os.path.expanduser("~")
    if home and home not in ("/", "\\"):
        text = text.replace(home, "~")
    return text


def _clip(text, limit=MAX_TEXT):
    text = _redact(text)
    return text if len(text) <= limit else text[:limit] + "…"


def clean(value):
    """Текст для файлового журнала: без ANSI-цветов, секретов и домашнего пути."""
    return _redact(value)


def ensure_dir():
    """Создать каталог отладки. Ошибку не поднимаем: логи не должны ломать CLI."""
    try:
        os.makedirs(DEBUG_DIR, exist_ok=True)
        os.makedirs(TRACE_DIR, exist_ok=True)
        return True
    except OSError:
        return False


def _rotate(path, limit=MAX_LOG_BYTES):
    try:
        if os.path.getsize(path) <= limit:
            return
        os.replace(path, path + ".1")
    except OSError:
        pass


def _enabled():
    """Писать ли отладку.

    В тестах журнал только мусорит: ошибки там ожидаемые. `RB_TUI_DEBUG=1`
    включает запись принудительно, `RB_TUI_NO_DEBUG=1` выключает.
    """
    if os.environ.get("RB_TUI_DEBUG") == "1":
        return True
    if os.environ.get("RB_TUI_NO_DEBUG"):
        return False
    return "unittest" not in sys.modules


def _append(path, payload):
    if not _enabled():
        return
    if not ensure_dir():
        return
    line = json.dumps(payload, ensure_ascii=False, sort_keys=True)
    try:
        with _lock:
            _rotate(path)
            with open(path, "a", encoding="utf-8") as f:
                f.write(line + "\n")
    except (OSError, ValueError, TypeError):
        pass


def _base(level, area):
    return {
        "ts": datetime.now().isoformat(timespec="seconds"),
        "level": level,
        "area": area,
        "pid": os.getpid(),
        "version": _version(),
    }


def _version():
    try:
        from rb_tui import __version__

        return __version__
    except Exception:
        return "?"


def event(area, message="", **fields):
    """Обычное событие: цикл агента, правка конфига, смена каталога."""
    payload = _base("info", area)
    payload["message"] = _clip(message)
    payload.update({k: _clip(v, 500) for k, v in fields.items() if v is not None})
    _append(EVENT_LOG, payload)


def warn(area, message="", **fields):
    """Не ошибка, но повод посмотреть: пропавшая модель, пустой ответ."""
    payload = _base("warning", area)
    payload["message"] = _clip(message)
    payload.update({k: _clip(v, 500) for k, v in fields.items() if v is not None})
    _append(ERROR_LOG, payload)


def error(area, message="", exc=None, tb=None, **fields):
    """Ошибка. Для исключения дополнительно кладём полный traceback в файл."""
    payload = _base("error", area)
    payload["message"] = _clip(message)
    if exc is not None:
        payload["exc_type"] = type(exc).__name__
        payload["exc"] = _clip(exc, 1000)
        if tb is None:
            tb = exc.__traceback__
        if tb is not None:
            payload["traceback"] = _clip(
                "".join(traceback.format_exception(type(exc), exc, tb)),
                12000,
            )
            payload["trace_file"] = _write_trace(area, exc, tb)
    payload.update({k: _clip(v, 500) for k, v in fields.items() if v is not None})
    _append(ERROR_LOG, payload)
    return payload


def _write_trace(area, exc, tb):
    """Полный traceback отдельным файлом: его удобно приложить к Issue."""
    if not ensure_dir():
        return None
    stamp = datetime.now().strftime("%Y%m%d-%H%M%S-%f")
    safe_area = re.sub(r"[^a-z0-9_-]+", "-", str(area).lower())[:30] or "error"
    path = os.path.join(TRACE_DIR, f"{stamp}-{os.getpid()}-{safe_area}.txt")
    try:
        with open(path, "w", encoding="utf-8") as f:
            f.write(_environment())
            f.write("\n")
            f.write("".join(traceback.format_exception(type(exc), exc, tb)))
        _prune_traces()
    except OSError:
        return None
    return path


def _prune_traces(keep=MAX_TRACES):
    try:
        names = sorted(os.listdir(TRACE_DIR), reverse=True)
    except OSError:
        return
    for name in names[keep:]:
        try:
            os.unlink(os.path.join(TRACE_DIR, name))
        except OSError:
            pass


def _environment():
    argv = []
    mask = False
    for arg in sys.argv:
        if mask:
            argv.append("<скрыто>")
            mask = False
        elif arg in ("--key", "--api-key", "--webhook"):
            argv.append(arg)
            mask = True
        elif arg.startswith(("--key=", "--api-key=", "--webhook=")):
            argv.append(arg.split("=", 1)[0] + "=<скрыто>")
        else:
            argv.append(arg)
    lines = [
        f"время: {datetime.now().isoformat(timespec='seconds')}",
        f"версия: {_version()}",
        f"запуск: {'бинарник' if getattr(sys, 'frozen', False) else 'исходники'}",
        f"ОС: {platform.platform()} ({platform.machine()})",
        f"Python: {platform.python_version()}",
        f"cwd: {os.getcwd()}",
        f"команда: {' '.join(argv)}",
    ]
    try:
        from rb_tui import utils

        lines.append(f"конфиг: {utils.get_config()}")
        lines.append(f"кеш: {utils.CACHE}")
    except Exception:
        pass
    return _redact("\n".join(lines)) + "\n"


def install():
    """Перехватить всё, что не поймали: исключения, потоки, warnings."""
    global _installed
    if _installed or os.environ.get("RB_TUI_NO_DEBUG_HOOK"):
        return
    _installed = True

    previous = sys.excepthook

    def hook(exc_type, exc, tb):
        if issubclass(exc_type, (SystemExit, KeyboardInterrupt, BrokenPipeError)):
            previous(exc_type, exc, tb)
            return
        try:
            error("uncaught", message=f"{exc_type.__name__}: {exc}", exc=exc, tb=tb)
        except Exception:
            pass
        previous(exc_type, exc, tb)

    sys.excepthook = hook

    previous_unraisable = getattr(sys, "unraisablehook", None)
    if previous_unraisable is not None:
        def unraisable(args):
            try:
                error(
                    "unraisable",
                    message=str(args.err_msg or args.exc_type.__name__),
                    exc=args.exc_value,
                    obj=repr(args.object)[:300],
                )
            except Exception:
                pass
            previous_unraisable(args)

        sys.unraisablehook = unraisable

    previous_thread = getattr(threading, "excepthook", None)
    if previous_thread is not None:
        def thread_hook(args):
            try:
                error(
                    "thread",
                    message=f"{args.exc_type.__name__}: {args.exc_value}",
                    exc=args.exc_value,
                    tb=args.exc_traceback,
                    thread=getattr(args.thread, "name", ""),
                )
            except Exception:
                pass
            previous_thread(args)

        threading.excepthook = thread_hook

    import warnings

    previous_warning = warnings.showwarning

    def showwarning(message, category, filename, lineno, file=None, line=None):
        try:
            warn("warning", message=str(message),
                 category=getattr(category, "__name__", "Warning"),
                 where=f"{filename}:{lineno}")
        except Exception:
            pass
        previous_warning(message, category, filename, lineno, file=file, line=line)

    warnings.showwarning = showwarning


def paths():
    """Пути для --diag и --debug-log."""
    return {
        "dir": DEBUG_DIR,
        "errors": ERROR_LOG,
        "events": EVENT_LOG,
        "tracebacks": TRACE_DIR,
    }


def tail(limit=40):
    """Последние строки обоих журналов, уже с метками времени."""
    lines = []
    for path in (ERROR_LOG, EVENT_LOG):
        try:
            with open(path, encoding="utf-8", errors="replace") as f:
                content = f.readlines()[-limit:]
        except OSError:
            continue
        for raw in content:
            try:
                item = json.loads(raw)
            except ValueError:
                lines.append(raw.rstrip())
                continue
            level = item.get("level", "info")
            area = item.get("area", "?")
            message = item.get("message", "")
            stamp = item.get("ts", "")[11:19]
            extra = ""
            if item.get("status"):
                extra = f" [{item['status']}]"
            lines.append(f"{stamp} {level:<7} {area:<10}{extra} {message}")
    return lines[-limit:]


def clear():
    """Удалить журналы и traceback-файлы, оставив каталог."""
    removed = 0
    if not ensure_dir():
        return 0
    for name in os.listdir(DEBUG_DIR):
        path = os.path.join(DEBUG_DIR, name)
        if os.path.isdir(path):
            continue
        try:
            os.unlink(path)
            removed += 1
        except OSError:
            pass
    try:
        for name in os.listdir(TRACE_DIR):
            try:
                os.unlink(os.path.join(TRACE_DIR, name))
                removed += 1
            except OSError:
                pass
    except OSError:
        pass
    return removed


def size_bytes():
    total = 0
    for root, _dirs, files in os.walk(DEBUG_DIR):
        for name in files:
            try:
                total += os.path.getsize(os.path.join(root, name))
            except OSError:
                pass
    return total
