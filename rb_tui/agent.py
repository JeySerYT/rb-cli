import contextlib
import io
import os
import sys
import time
from datetime import datetime

from rb_tui import catalog, debug, probe, status_page
from rb_tui.api import base_and_key
from rb_tui.commands import run_probe_cycle
from rb_tui.config import load_config
from rb_tui.sync import auto_rollback, auto_sync
from rb_tui.utils import CACHE

AGENT_LOG = os.path.join(CACHE, "agent.log")
AGENT_LOCK = os.path.join(CACHE, "agent.lock")
DEFAULT_EVERY = 300
DEFAULT_PROBE = 1
MAX_LOG_BYTES = 1024 * 1024
KEEP_LOG_LINES = 800


def _rotate_log():
    try:
        if os.path.getsize(AGENT_LOG) <= MAX_LOG_BYTES:
            return
        with open(AGENT_LOG, encoding="utf-8", errors="replace") as f:
            tail = f.readlines()[-KEEP_LOG_LINES:]
        with open(AGENT_LOG, "w", encoding="utf-8") as f:
            f.writelines(tail)
    except OSError as e:
        debug.warn("agent", "ротация agent.log не удалась", error=str(e))


def tail(limit=20):
    """Последние N строк agent.log: этим пользуется `rb-tui agent log`."""
    try:
        with open(AGENT_LOG, encoding="utf-8", errors="replace") as f:
            return f.readlines()[-max(1, limit):]
    except FileNotFoundError:
        return []
    except OSError as e:
        debug.warn("agent", "agent.log не читается", error=str(e))
        return []


def log_line(message, echo=False):
    """Одна строка в agent.log и событие в папке отладки."""
    text = debug.clean(message)
    line = f"{datetime.now().strftime('%Y-%m-%d %H:%M:%S')} {text}"
    try:
        os.makedirs(CACHE, exist_ok=True)
        _rotate_log()
        with open(AGENT_LOG, "a", encoding="utf-8") as f:
            f.write(line + "\n")
    except OSError as e:
        debug.warn("agent", "строка не легла в agent.log", error=str(e))
    debug.event("agent", text)
    if echo:
        print(line)


def acquire_lock():
    """Не дать запустить второй агент: при входе и вручную одновременно.

    Возвращает открытый файл-замок или None, если агент уже работает.
    """
    try:
        os.makedirs(CACHE, exist_ok=True)
        handle = open(AGENT_LOCK, "a+")
    except OSError:
        return None
    try:
        if os.name == "nt":
            import msvcrt

            handle.seek(0)
            msvcrt.locking(handle.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl

            fcntl.flock(handle.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        handle.close()
        return None
    try:
        handle.seek(0)
        handle.truncate()
        handle.write(str(os.getpid()))
        handle.flush()
    except OSError:
        pass
    return handle


def _load():
    """Конфиг, baseURL и ключ; битый конфиг сначала откатываем из бэкапа."""
    try:
        _raw, settings, cfg_models = load_config()
    except Exception as e:
        debug.error("agent", "конфиг не читается, пробую бэкап", exc=e)
        ok, _msg = auto_rollback()
        if not ok:
            raise
        _raw, settings, cfg_models = load_config()
    base, key = base_and_key(settings)
    return base, key, cfg_models


def weird_notes(results, report=None):
    """Строки о странных ответах: пустые reasoning-only и ошибки апстрима.

    Если страница статуса считает модель живой, а проба говорит обратное,
    это отдельно отмечается: статус врёт или модель сломана.
    """
    notes = []
    for item in results or []:
        if len(item) < 8:
            continue
        mid, status, _ttft, _tts, _total, _tokens, _fp, msg = item
        reason = probe.weird_reason(status, msg)
        if not reason:
            continue
        note = f"{mid}: {reason}"
        info = status_page.model_status(report, mid) if report else None
        if status_page.is_up(info):
            note += " (а статус пишет, что жива)"
        notes.append(note)
    return notes


def _probe_summary(results):
    if not results:
        return None
    ok = sum(1 for item in results if item[1] == "OK")
    parts = [f"проба {ok}/{len(results)}"]
    for mid, status, ttft, _tts, _total, _tokens, _fp, msg in results:
        detail = f"{mid}={status}"
        if ttft is not None:
            detail += f" {ttft:.2f}s"
        if status != "OK" and msg:
            detail += f" ({msg[:80]})"
        parts.append(detail)
    return ", ".join(parts)


def one_cycle(base, key, cfg_models, probe=DEFAULT_PROBE, source=None, fetch=None):
    """Один цикл: каталог → правки конфига → пробы.

    Возвращает (краткая строка для лога, результаты проб). Исключения не
    глотает: их обрабатывает run(), чтобы упавший цикл не убил агент.
    """
    fetch = fetch or catalog.fetch
    source = source or ("api" if key else "auto")
    live, _owned, err, meta, _details = fetch(source, base, key, None)
    if live is None:
        debug.error("agent", f"каталог недоступен: {err}", source=source)
        return f"каталог недоступен: {err}", None

    new = [m for m in live if m not in cfg_models]
    gone = [m for m in cfg_models if m not in live]
    # auto_sync сам решает, нужны ли правки; вызываем его всегда, иначе
    # фоновый агент никогда не чистит бэкапы и логи на спокойном каталоге.
    with contextlib.redirect_stdout(io.StringIO()):
        if not auto_sync(new, gone, live, source_meta=meta):
            parts = ["конфиг не изменён: ошибка правки"]
            return ", ".join(parts), None

    parts = [f"каталог={len(live)}"]
    if new:
        parts.append(f"новых={len(new)}")
    if gone:
        parts.append(f"пропало={len(gone)}")

    results = None
    if key and probe > 0:
        captured = io.StringIO()
        with contextlib.redirect_stdout(captured):
            results, _throttled = run_probe_cycle(
                base, key, live, budget=probe, progress=False, verbose=False,
            )
        for line in captured.getvalue().splitlines():
            if line.strip():
                log_line("  " + line.strip())
        summary = _probe_summary(results)
        if summary:
            parts.append(summary)
        elif results == []:
            parts.append("проба: нечего проверять")
    elif not key:
        parts.append("без ключа: только каталог")

    if status_page.enabled():
        notes = weird_notes(results, status_page.load())
        if notes:
            parts.append("странные ответы: " + "; ".join(notes))
        parts.append(status_page.short_status())

    return ", ".join(parts), results


def run(every=DEFAULT_EVERY, probe=DEFAULT_PROBE, once=False, echo=False):
    """Бесконечный цикл агента. `once=True` - один цикл (для проверки)."""
    every = max(5, int(every))
    probe = max(0, int(probe))

    lock = acquire_lock()
    if lock is None:
        log_line("агент уже запущен, второй экземпляр не нужен", echo=echo)
        return 0

    log_line(f"старт: интервал {every} с, проб за цикл {probe}", echo=echo)
    known = []
    next_cycle = 0.0
    first = True
    try:
        while True:
            status_tick = None
            if status_page.enabled() and not first:
                # Просыпаемся на границе 10 минут (19:10, 19:20, ...), даже
                # если сам цикл агента длиннее: свежий статус нужен раньше.
                status_page.refresh_if_due(known_models=known)
                status_tick = status_page.next_tick().timestamp()

            if first or time.time() + 0.001 >= next_cycle:
                started = time.time()
                first = False
                try:
                    base, key, cfg_models = _load()
                    known = list(cfg_models)
                    summary, _results = one_cycle(
                        base, key, cfg_models, probe=probe,
                    )
                except KeyboardInterrupt:
                    raise
                except Exception as exc:
                    debug.error("agent", "цикл упал", exc=exc)
                    summary = f"ошибка: {type(exc).__name__}: {exc}"
                log_line(summary, echo=echo)
                if once:
                    return 0
                next_cycle = started + every

            deadline = next_cycle
            if status_tick is not None:
                deadline = min(deadline, status_tick)
            time.sleep(max(1.0, deadline - time.time()))
    except KeyboardInterrupt:
        log_line("остановлен", echo=echo)
        return 0
    finally:
        try:
            lock.close()
        except OSError:
            pass


if __name__ == "__main__":  # pragma: no cover - ручной запуск
    sys.exit(run(echo=True))
