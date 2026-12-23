import json
import os
from datetime import datetime

from rb_tui import debug, status_page, utils
from rb_tui.utils import (
    STATE, MISSING, LOG,
    backup_config, prune_backups, parse_ok, atomic_write, atomic_copy,
    backup_prefix,
)
from rb_tui.config import apply_edits, read_raw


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


def known_dead(models, days=7):
    """Модели, которые недавно падали: не добавлять их повторно каждый sync."""
    from rb_tui.metrics import load_metrics, recently_dead

    metrics = load_metrics()
    return [mid for mid in models if recently_dead(metrics, mid, days=days)]


def hide_failed(results, candidates, note_date=None):
    """Закомментировать новые модели, которые не ответили на пробе.

    results - кортежи probe_all: (model, status, ...). SKIP/THROTTLE не трогаем:
    это лимит ключа, а не приговор модели. Возвращает (сколько скрыто, сообщение).
    """
    candidates = set(candidates or [])
    failed = sorted({
        item[0] for item in results or []
        if item and item[0] in candidates and len(item) > 1
        and item[1] in ("ERR", "NO")
    })
    if not failed:
        return 0, "новых сбоев нет"
    date = note_date or datetime.now().strftime("%d.%m.%Y")
    ok, msg = apply_edits(adds=[], comment_out=failed, deletes=[], note_date=date,
                          note="не отвечает с")
    if not ok:
        if msg == "нечего менять":
            return 0, msg
        log_auto(f"sync: не удалось скрыть сбойные модели: {msg}")
        return 0, msg
    log_auto(f"sync: скрыто сбойных={len(failed)}: " + ", ".join(failed))
    return len(failed), msg


def _auto_model_enabled():
    value = (os.environ.get("REFORMBOSS_AUTO_MODEL") or "").strip().lower()
    return value not in ("0", "false", "off", "no", "нет")


def choose_refs(live, status=None):
    """Выбрать `(основная, малая)` для конфига.

    С живым статусом решает `rb_tui.picker` (DeepSeek, uptime, tps). Без
    статуса остаётся старый порядок предпочтений: сеть не должна ломать
    конфиг, но и выдумывать «лучшую» модель по одним именам не нужно.
    """
    live = list(live or ())
    if not live:
        return None, None
    if status is not None and getattr(status, "ok", False):
        from rb_tui import picker

        primary, small = picker.choose(live, status)
        if primary:
            return primary, small or primary
    from rb_tui.setup import primary_model

    primary = primary_model(live)
    return primary, primary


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

    # Статус шлюза обновляется не чаще раза в 10 минут и привязан к границам
    # часа. Ошибка страницы не должна мешать каталогу: решения по статусу
    # принимаются только по успешному отчёту.
    current_set = set(new)
    cfg_models = [m for m in live if m not in current_set] + list(gone)
    status_plan = {"state": {}, "hide": [], "restore": [], "skip": []}
    status = None
    try:
        status = status_page.refresh_if_due(known_models=cfg_models + list(live))
        if status is not None:
            log_auto("status: " + status_page.short_status(status))
    except Exception as exc:  # noqa: BLE001 - статус не должен ронять sync
        debug.warn("sync", "статус шлюза не обновлён",
                   error=f"{type(exc).__name__}: {exc}")

    has_up = bool(status is not None and status.ok and any(
        status_page.is_up(info) for info in status.models.values()
    ))
    auto_model = _auto_model_enabled() and has_up
    primary, small = choose_refs(live, status if auto_model else None)
    try:
        if status is not None:
            status_plan = status_page.plan(
                status, live, cfg_models, state=status_page.load_hidden(),
                keep=[m for m in (primary, small) if m],
            )
    except Exception as exc:  # noqa: BLE001 - статус не должен ронять sync
        debug.warn("sync", "план по статусу не построен",
                   error=f"{type(exc).__name__}: {exc}")

    status_skip = set(status_plan["skip"])
    if status_skip:
        new = [m for m in new if m not in status_skip]
        log_auto(f"status: недоступны, не добавляю={len(status_skip)}: "
                 + ", ".join(sorted(status_skip)))
    to_hide = list(status_plan["hide"])
    to_restore = list(status_plan["restore"])

    skip = set(known_dead(new))
    if skip:
        new = [mid for mid in new if mid not in skip]
        log_auto(f"sync: пропущено недавно мёртвых={len(skip)}: "
                 + ", ".join(sorted(skip)))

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

    # Ссылки model/small_model должны указывать на модель, которая останется
    # активной после правки: спрятанная по статусу или пропавшая не годится.
    blocked = set(to_hide) | status_skip | skip
    active = [m for m in live if m not in blocked]
    refs = None
    force_refs = False
    stale_refs = False
    if active:
        if auto_model:
            primary, small = choose_refs(active, status)
            force_refs = True
        elif primary not in active:
            primary, small = choose_refs(active, None)
        if primary:
            refs = (active, primary, small or primary)
            try:
                current = read_raw()
            except OSError as e:
                debug.warn("sync", "не прочитал конфиг для сверки model", error=str(e))
                current = None
            if current is not None:
                from rb_tui.setup import _fix_model_refs

                fixed = _fix_model_refs(
                    current, set(active), primary, small=small,
                    force=force_refs,
                )
                stale_refs = fixed != current

    if not new and not to_prune and not stale_refs and not to_hide and not to_restore:
        save_missing(missing)
        status_page.save_hidden(status_plan["state"])
        auto_cleanup()
        tail = f", пропало={len(gone)} (ждут {prune_days} дн)" if gone else ""
        model_note = f", model={primary}" if primary else ""
        log_auto(f"sync: каталог={len(live)}, новых нет{tail}{model_note}")
        return True

    date = datetime.now().strftime("%d.%m.%Y")
    notes = {mid: ("недоступна по статусу с", date) for mid in to_hide}
    ok, msg = apply_edits(
        adds=new, comment_out=to_prune + to_hide, deletes=[], note_date=date,
        refs=refs, notes=notes, restore=to_restore, force_refs=force_refs,
    )
    if ok:
        # Счётчики сохраняем только после успешной правки: иначе неудачный
        # прогон приближает удаление моделей, которые никуда не пропадали.
        for mid in to_prune:
            missing.pop(mid, None)
        save_missing(missing)
        status_page.save_hidden(status_plan["state"])
        parts = [f"каталог={len(live)}", f"добавлено={len(new)}"]
        if primary:
            parts.append(f"model={primary}")
        if small and small != primary:
            parts.append(f"small_model={small}")
        if gone:
            parts.append(f"пропало={len(gone)}")
        if to_prune:
            parts.append(f"закомментировано={len(to_prune)}")
        if to_hide:
            parts.append(f"скрыто по статусу={len(to_hide)}")
        parts.append(f"бэкап={msg}")
        log_auto("sync: " + ", ".join(parts))
        if to_prune:
            log_auto("  - " + ", ".join(to_prune))
        if to_hide:
            log_auto("  - по статусу: " + ", ".join(to_hide))
        if to_restore:
            log_auto("status: вернул в конфиг=" + ", ".join(to_restore))
        return True
    else:
        log_auto(f"sync: ошибка правки: {msg}")
        debug.error("sync", "не удалось поправить конфиг", detail=msg,
                    add=len(new), prune=len(to_prune),
                    hide=len(to_hide), restore=len(to_restore))
        return False


def auto_rollback():
    """Откатиться к последнему валидному бэкапу, если конфиг сломан."""
    bak_dir = os.path.dirname(utils.CONFIG) or "."
    prefix = backup_prefix()
    baks = sorted([f for f in os.listdir(bak_dir) if f.startswith(prefix)],
                  reverse=True)
    for bak in baks:
        bak_path = os.path.join(bak_dir, bak)
        try:
            with open(bak_path, encoding="utf-8") as f:
                raw = f.read()
        except (OSError, UnicodeDecodeError) as e:
            debug.warn("sync", "бэкап не читается, пробую следующий",
                       backup=bak, error=str(e))
            continue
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
