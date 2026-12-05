"""Телеметрия: локальная очередь в кеше, отправка только по заданному адресу.

По умолчанию наружу не уходит ничего: `telemetry_endpoint` пуст, и `flush()`
молчит. Четыре способа выключить:

* `rb-tui config settings telemetry_enabled=false` - не собирать даже очередь;
* `RB_TUI_TELEMETRY=0` - то же самое через окружение, удобно для CI;
* `rb-tui --no-telemetry <команда>` - один запуск;
* `telemetry_endpoint=` - собирать, но никуда не отправлять.

Адрес можно перебить на один запуск: `RB_TUI_TELEMETRY_ENDPOINT=...`
(удобно проверить свой релей до того, как адрес попадёт в настройки).

В событии нет ключей, адресов шлюза, путей к файлам и текстов запросов:
только версия, ОС, Python, имя команды или модели и числа замеров.
"""
import hashlib
import json
import os
import platform
import sys
import threading
import uuid
from datetime import datetime

from rb_tui import __version__, debug, settings, utils
from rb_tui.utils import CACHE

PATH = os.path.join(CACHE, "telemetry.jsonl")
ID_PATH = os.path.join(CACHE, "install-id")
NOTICE_PATH = os.path.join(CACHE, "telemetry-notice")

ENV_FLAG = "RB_TUI_TELEMETRY"
ENDPOINT_ENV = "RB_TUI_TELEMETRY_ENDPOINT"
OFF_WORDS = {"0", "false", "off", "no", "нет", "выкл"}

MAX_EVENTS = 400       # очередь на диске, старое отбрасывается
MAX_BATCH = 50         # сколько событий в одном POST
MAX_TEXT = 64          # строковые поля (имя команды, модель, статус)
MAX_NUMBER = 1e6       # секунды и токены не бывают больше

# Что именно разрешено писать: всё остальное отбрасывается молча по имени поля,
# чтобы чужой msg с текстом ошибки API не уехал наружу.
FIELDS = {
    "cli": ("command", "mode"),
    "probe": ("model", "status", "ttft", "tps", "total", "tokens"),
}
STR_FIELDS = {"command", "mode", "model", "status"}
NUM_FIELDS = {"ttft", "tps", "total", "tokens"}


def enabled(no_telemetry=False):
    """Телеметрия включена? Флаг запуска и окружение перебивают настройки."""
    if no_telemetry:
        return False
    env = (os.environ.get(ENV_FLAG) or "").strip().lower()
    if env in OFF_WORDS:
        return False
    return bool(settings.value("telemetry_enabled"))


def endpoint():
    """Адрес отправки: окружение важнее настроек, чтобы проверить релей."""
    env = (os.environ.get(ENDPOINT_ENV) or "").strip()
    if env:
        return env
    return (settings.value("telemetry_endpoint") or "").strip()


def install_id():
    """Идентификатор установки: случайный, не связан с машиной и ключом.

    Наружу уходит его хеш - восстановить исходное значение по нему нельзя.
    """
    try:
        with open(ID_PATH, encoding="utf-8") as f:
            raw = f.read().strip()
    except FileNotFoundError:
        raw = uuid.uuid4().hex
        try:
            utils.atomic_write(ID_PATH, raw + "\n")
        except OSError as e:
            debug.warn("telemetry", "не удалось сохранить install-id",
                       error=str(e))
    except OSError as e:
        debug.warn("telemetry", "install-id не читается", error=str(e))
        raw = uuid.uuid4().hex
    if not raw:
        raw = uuid.uuid4().hex
    return hashlib.sha256(raw.encode("utf-8")).hexdigest()[:16]


def _clean(kind, fields):
    """Только разрешённые поля нужного типа, без переводов строк и секретов."""
    allowed = FIELDS.get(kind, ())
    out = {}
    for name, value in fields.items():
        if name not in allowed or value is None:
            continue
        if name in STR_FIELDS and isinstance(value, str):
            text = " ".join(value.split())[:MAX_TEXT]
            if text:
                out[name] = text
        elif name in NUM_FIELDS and isinstance(value, (int, float)) \
                and not isinstance(value, bool):
            if value == value and 0 <= value <= MAX_NUMBER:  # не NaN
                out[name] = round(float(value), 3)
    return out


def record(kind, no_telemetry=False, **fields):
    """Дописать событие в очередь. Никогда не ломает команду."""
    if not enabled(no_telemetry):
        return False
    event = {
        "ts": datetime.now().isoformat(timespec="seconds"),
        "kind": kind,
        "v": __version__,
        "os": platform.system(),
        "py": platform.python_version(),
        "bin": bool(getattr(sys, "frozen", False)),
        **_clean(kind, fields),
    }
    try:
        utils.append_jsonl(PATH, event)
    except OSError as e:
        debug.warn("telemetry", "очередь не пишется", error=str(e))
        return False
    trim()
    return True


def events(limit=None):
    """Очередь списком словарей; битые строки пропускаем с предупреждением."""
    try:
        with open(PATH, encoding="utf-8") as f:
            lines = f.readlines()
    except FileNotFoundError:
        return []
    except OSError as e:
        debug.warn("telemetry", "очередь не читается", error=str(e))
        return []
    bad = 0
    out = []
    for line in lines:
        try:
            event = json.loads(line)
        except ValueError:
            bad += 1
            continue
        if isinstance(event, dict):
            out.append(event)
        else:
            bad += 1
    if bad:
        debug.warn("telemetry", "битые строки в очереди пропущены", count=bad)
    return out[-limit:] if limit else out


def pending():
    return len(events())


def _rewrite(kept):
    text = "".join(json.dumps(e, ensure_ascii=False) + "\n" for e in kept)
    utils.atomic_write(PATH, text or "")


def trim():
    """Не давать очереди расти бесконечно, если отправка выключена."""
    try:
        size = os.path.getsize(PATH)
    except FileNotFoundError:
        return 0
    except OSError as e:
        debug.warn("telemetry", "размер очереди не прочитан", error=str(e))
        return 0
    if size <= MAX_EVENTS * 80:  # событие не короче 80 байт - дешёвый порог
        return 0
    items = events()
    if len(items) <= MAX_EVENTS:
        return 0
    try:
        _rewrite(items[-MAX_EVENTS:])
    except OSError as e:
        debug.warn("telemetry", "очередь не обрезалась", error=str(e))
        return 0
    return len(items) - MAX_EVENTS


def clear():
    try:
        if os.path.exists(PATH):
            _rewrite([])
    except OSError as e:
        debug.warn("telemetry", "очередь не очистилась", error=str(e))
        return False
    return True


def dump_text(limit=20):
    """Что лежит в очереди: видно до отправки, без похода в файлы вручную."""
    items = events()
    status = "включена" if enabled() else "выключена"
    url = endpoint() or "не задан (наружу ничего не уходит)"
    lines = [
        f"телеметрия: {status}",
        f"адрес отправки: {url}",
        f"событий в очереди: {len(items)} (лимит {MAX_EVENTS})",
        f"файл: {PATH}",
        f"установка: {install_id()}",
    ]
    if items:
        kinds = {}
        for event in items:
            kinds[event.get("kind", "?")] = kinds.get(event.get("kind", "?"), 0) + 1
        lines.append("по видам: " + ", ".join(f"{k} {v}"
                                              for k, v in sorted(kinds.items())))
        lines.append(f"последние {min(limit, len(items))}:")
        for event in items[-limit:]:
            tail = " ".join(f"{k}={v}" for k, v in event.items()
                            if k not in ("ts", "kind", "v", "os", "py", "bin"))
            lines.append(f"  {event.get('ts', '?')} {event.get('kind', '?')} "
                         f"{tail}".rstrip())
    else:
        lines.append("очередь пуста")
    lines.append("выключить: rb-tui config settings telemetry_enabled=false")
    return "\n".join(lines)


def flush(no_telemetry=False, timeout=5):
    """Отправить очередь пачками. Возвращает (отправлено, сообщение).

    Сеть здесь best-effort: сбой пишется в отладку, очередь остаётся на диске
    и уезжает в следующий раз. Команду отправка не останавливает.
    """
    if not enabled(no_telemetry):
        return 0, "телеметрия выключена"
    url = endpoint()
    if not url:
        return 0, "адрес отправки не задан"
    pending_events = events()
    if not pending_events:
        return 0, "очередь пуста"
    import urllib.error
    import urllib.request

    sent = 0
    batch = pending_events[:MAX_BATCH]
    payload = json.dumps({"install": install_id(), "events": batch},
                         ensure_ascii=False).encode("utf-8")
    try:
        url = utils.check_url(url)
    except ValueError as e:
        debug.warn("telemetry", "некорректный адрес отправки", error=str(e))
        return 0, f"некорректный адрес: {e}"
    request = urllib.request.Request(url, data=payload, headers={
        "Content-Type": "application/json",
        "User-Agent": f"rb-tui/{__version__}",
    })
    try:
        # Схема проверена utils.check_url выше.
        # nosemgrep
        with urllib.request.urlopen(request, timeout=timeout) as resp:
            resp.read()
        sent = len(batch)
    except (urllib.error.URLError, OSError, ValueError) as e:
        debug.warn("telemetry", "отправка не удалась", error=str(e))
        return 0, f"отправка не удалась: {e}"
    if sent:
        try:
            # Пришедшие за время запроса события не теряем: срезаем только пачку.
            _rewrite(events()[sent:])
        except OSError as e:
            debug.warn("telemetry", "отправленное не убрано из очереди",
                       error=str(e))
    return sent, f"отправлено {sent}"


def flush_async(no_telemetry=False, timeout=5):
    """Отправить очередь в фоне: команда не ждёт сеть.

    Поток демон: при выходе процесса отправка обрывается, событие остаётся
    в очереди и уедет в следующий раз. Файл перезаписывается атомарно, так что
    обрыв не оставляет половину очереди.
    """
    if not enabled(no_telemetry) or not endpoint():
        return None
    thread = threading.Thread(
        target=flush, kwargs={"no_telemetry": no_telemetry, "timeout": timeout},
        name="rb-tui-telemetry", daemon=True)
    thread.start()
    return thread


def notice_once():
    """Один раз за установку сказать о телеметрии и как её выключить."""
    silent = (os.environ.get("RB_TUI_TELEMETRY_SILENT") or "").strip().lower()
    if silent in {"1", "true", "yes", "on", "да"}:
        return False
    if os.path.exists(NOTICE_PATH):
        return False
    try:
        utils.atomic_write(NOTICE_PATH, datetime.now().isoformat() + "\n")
    except OSError as e:
        debug.warn("telemetry", "заметка о телеметрии не записана", error=str(e))
        return False
    return True


def notice_text():
    return ("Телеметрия rb-tui: локально копятся версия, ОС, имя команды или "
            "модели и числа замеров - без ключей и адресов. Отправка выключена, "
            "пока не задан адрес (config settings telemetry_endpoint=URL). "
            "Выключить совсем: rb-tui config settings telemetry_enabled=false")
