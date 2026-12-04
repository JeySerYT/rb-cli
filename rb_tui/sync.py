import json
import os
from datetime import datetime

from rb_tui import debug, utils
from rb_tui.utils import (
    STATE, MISSING, LOG,
    backup_config, prune_backups, parse_ok, atomic_write, atomic_copy,
    backup_prefix,
)
from rb_tui.config import apply_edits


def load_prev_catalog():
    try:
        with open(STATE, encoding="utf-8") as f:
            d = json.load(f)
        return d.get("date"), d.get("models")
    except FileNotFoundError:
        return None, None
    except Exception as e:
        debug.error("sync", "не прочитал прошлый каталог", exc=e)
        return None, None


def save_catalog(models, owned=None):
    d = {"date": datetime.now().strftime("%d.%m.%Y %H:%M"), "models": models}
    if owned:
        d["owned"] = owned
    atomic_write(STATE, json.dumps(d, ensure_ascii=False, indent=2))


def load_catalog_owned():
    """Кэш owned_by из последней синхронизации (без сети)."""
    try:
        with open(STATE, encoding="utf-8") as f:
            owned = json.load(f).get("owned") or {}
        return owned if isinstance(owned, dict) else {}
    except FileNotFoundError:
        return {}
    except Exception as e:
        debug.error("sync", "не прочитал кэш владельцев", exc=e)
        return {}


def load_missing():
    try:
        with open(MISSING, encoding="utf-8") as f:
            d = json.load(f)
        return d if isinstance(d, dict) else {}
    except FileNotFoundError:
        return {}
    except Exception as e:
        debug.error("sync", "не прочитал missing.json", exc=e)
        return {}


def save_missing(d):
    atomic_write(MISSING, json.dumps(d, ensure_ascii=False, indent=2))


def log_auto(msg):
    line = f"{datetime.now().strftime('%Y-%m-%d %H:%M:%S')} {msg}"
    try:
        with open(LOG, "a", encoding="utf-8") as f:
            f.write(line + "\n")
    except OSError as e:
        # Журнал может быть занят или недоступен: событие всё равно
        # попадёт в папку отладки.
        debug.error("sync", "не записал auto-sync.log", exc=e)
    print(line)


STALE_CACHE_HOURS = 24


def _cache_is_stale(source_meta):
    """Каталог из IDE-кеша старше суток - верить ему нельзя.

    Иначе устаревший кеш показывает живые модели как «пропавшие», и автосинк
    комментирует их в конфиге.
    """
    if not source_meta or source_meta.get("source") != "ide":
        return False
    age = source_meta.get("age_seconds")
    return age is not None and age > STALE_CACHE_HOURS * 3600


def _prune_days():
    """Сколько дней модель должна отсутствовать, чтобы её убрали."""
    try:
        return max(1, int(os.environ.get("REFORMBOSS_PRUNE_AFTER_DAYS", "3")))
    except ValueError:
        return 3


def _missing_days(item, today):
    """Сколько дней модель числится пропавшей."""
    try:
        since = datetime.strptime(item.get("since", ""), "%Y-%m-%d").date()
    except (TypeError, ValueError, AttributeError):
        return 0
    return (today - since).days


def auto_sync(new, gone, live, source_meta=None):
    """Привести конфиг к каталогу. Возвращает True, если правки не сорвались.

    Раньше здесь был `sys.exit(1)`, и фоновый агент умирал от неудачной
    правки. Теперь решение об остановке принимает вызывающий код.
    """
    prune_days = _prune_days()
    # Старый счётчик запусков оставлен для совместимости, но по умолчанию
    # удаление считается по дням: три ручных запуска подряд не должны
    # вычищать конфиг.
    legacy_runs = os.environ.get("REFORMBOSS_PRUNE_AFTER")

    if _cache_is_stale(source_meta):
        hours = int((source_meta or {}).get("age_seconds", 0) // 3600)
        log_auto(f"sync: IDE-кеш устарел ({hours} ч), правки пропущены "
                 f"(каталог={len(live)})")
        return True

    missing = load_missing()
    today_date = datetime.now().date()
    today = today_date.strftime("%Y-%m-%d")

    for mid in live:
        missing.pop(mid, None)

    for mid in gone:
        item = missing.get(mid)
        if isinstance(item, dict):
            item["count"] = int(item.get("count", 0)) + 1
            item.setdefault("since", today)
        else:
            missing[mid] = {"count": 1, "since": today}

    known = set(live) | set(gone)
    missing = {m: v for m, v in missing.items() if m in known}

    to_prune = []
    for mid, item in missing.items():
        if not isinstance(item, dict):
            continue
        if _missing_days(item, today_date) >= prune_days:
            to_prune.append(mid)
        elif legacy_runs:
            try:
                if int(item.get("count", 0)) >= max(1, int(legacy_runs)):
                    to_prune.append(mid)
            except ValueError as e:
                debug.warn("sync", "нечитаемый счётчик запусков модели", model=mid, error=str(e))

    if not new and not to_prune:
        save_missing(missing)
        auto_cleanup()
        tail = f", пропало={len(gone)} (ждут {prune_days} дн)" if gone else ""
        log_auto(f"sync: каталог={len(live)}, новых нет{tail}")
        return True

    date = datetime.now().strftime("%d.%m.%Y")
    ok, msg = apply_edits(adds=new, comment_out=to_prune, deletes=[], note_date=date)
    if ok:
        # Счётчики сохраняем только после успешной правки: иначе неудачный
        # прогон приближает удаление моделей, которые никуда не пропадали.
        for mid in to_prune:
            missing.pop(mid, None)
        save_missing(missing)
        parts = [f"каталог={len(live)}", f"добавлено={len(new)}"]
        if gone:
            parts.append(f"пропало={len(gone)}")
        if to_prune:
            parts.append(f"закомментировано={len(to_prune)}")
        parts.append(f"бэкап={msg}")
        log_auto("sync: " + ", ".join(parts))
        if to_prune:
            log_auto("  - " + ", ".join(to_prune))
        return True
    else:
        log_auto(f"sync: ошибка правки: {msg}")
        debug.error("sync", "не удалось поправить конфиг", detail=msg,
                    add=len(new), prune=len(to_prune))
        return False


def auto_rollback():
    """Откатиться к последнему валидному бэкапу, если конфиг сломан."""
    bak_dir = os.path.dirname(utils.CONFIG) or "."
    prefix = backup_prefix()
    baks = sorted([f for f in os.listdir(bak_dir) if f.startswith(prefix)],
                  reverse=True)
    for bak in baks:
        bak_path = os.path.join(bak_dir, bak)
        with open(bak_path, encoding="utf-8") as f:
            raw = f.read()
        if parse_ok(raw):
            # Делаем бэкап текущего (сломанного) и атомарно возвращаем рабочий.
            backup_config()
            atomic_copy(bak_path, utils.CONFIG)
            log_auto(f"rollback: восстановлен {bak}")
            return True, bak
    return False, "нет валидных бэкапов"


def auto_cleanup(days=None, keep=None):
    """Автоочистка бэкапов: возраст и количество из настроек rb-tui."""
    from rb_tui import settings
    days = settings.value("backups_days") if days is None else days
    keep = settings.value("backups_keep") if keep is None else keep
    pruned = prune_backups(days=days, keep=keep)
    if pruned:
        log_auto(f"cleanup: удалено {pruned} бэкапов (макс. {keep}, возраст {days} дн)")
    return pruned
