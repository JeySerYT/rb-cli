"""Настройки самого rb-tui: JSON в папке кеша.

Это не конфиг OpenCode: здесь только поведение инструмента (бэкапы,
телеметрия). Файл чинить нечем - при порче читаем дефолты и пишем
предупреждение в отладку.
"""
import json
import os

from rb_tui.utils import CACHE, atomic_write

PATH = os.path.join(CACHE, "settings.json")

DEFAULTS = {
    "backups_enabled": True,   # копия конфига перед каждой правкой
    "backups_keep": 20,        # сколько последних бэкапов храним всегда
    "backups_days": 30,        # старше этого периода удаляем, если их больше keep
    "telemetry_enabled": True, # без endpoint никуда не уходит
    "telemetry_endpoint": "",  # URL для POST-пакетов, см. rb_tui.telemetry
}

_TRUTHY = {"1", "true", "yes", "on", "y", "да"}
_FALSY = {"0", "false", "no", "off", "n", "нет"}


def load():
    merged = dict(DEFAULTS)
    try:
        with open(PATH, encoding="utf-8") as f:
            data = json.load(f)
    except FileNotFoundError:
        return merged
    except OSError as e:
        from rb_tui import debug
        debug.warn("settings", "настройки не читались, беру дефолты", error=str(e))
        return merged
    except ValueError as e:
        from rb_tui import debug
        debug.warn("settings", "файл настроек битый, беру дефолты", error=str(e))
        return merged
    if not isinstance(data, dict):
        return merged
    for key, value in data.items():
        if key not in DEFAULTS:
            continue
        default = DEFAULTS[key]
        if isinstance(default, bool) and isinstance(value, bool):
            merged[key] = value
        elif (isinstance(default, int) and not isinstance(default, bool)
                and isinstance(value, int) and not isinstance(value, bool)
                and value >= 0):
            merged[key] = value
        elif isinstance(default, str) and isinstance(value, str):
            merged[key] = value
        else:
            from rb_tui import debug
            debug.warn("settings", "ключ с неверным типом проигнорирован",
                       key=key, value=str(value)[:80])
    return merged


def value(key):
    return load()[key]


def set_value(key, raw):
    """Задать одну настройку. Возвращает (ok, сообщение)."""
    if key not in DEFAULTS:
        return False, f"нет такой настройки: {key} (есть: {', '.join(DEFAULTS)})"
    default = DEFAULTS[key]
    raw = str(raw).strip()
    try:
        if isinstance(default, bool):
            low = raw.lower()
            if low in _TRUTHY:
                parsed = True
            elif low in _FALSY:
                parsed = False
            else:
                raise ValueError
        elif isinstance(default, int):
            parsed = max(0, int(raw))
            if key == "backups_keep" and parsed < 3:
                parsed = 3  # пара файлов на случай отката нужнее
        else:
            parsed = raw
    except ValueError:
        return False, f"значение для {key} не подходит: {raw!r}"
    data = load()
    data[key] = parsed
    atomic_write(PATH, json.dumps(data, ensure_ascii=False, indent=2) + "\n")
    return True, f"{key} = {parsed}"


def summary_lines():
    data = load()
    lines = [f"  {key} = {value!r}" for key, value in sorted(data.items())]
    lines.append("  менять: rb-tui config settings ключ=значение")
    return lines
