import contextlib
import io
from datetime import datetime

from rb_tui import __version__, console, debug, utils
from rb_tui import update as updater
from rb_tui.alerts import notify_hint, test_notify
from rb_tui.commands import hide_weak_models, run_probe_cycle
from rb_tui.config import (
    apply_edits, append_log, config_check, diff_with_last_backup, load_config,
)
from rb_tui.metrics import load_metrics
from rb_tui.render import (
    render_compact, render_home, render_menu, print_test_table, print_top,
    print_stats, print_info, print_trend, print_anomalies, print_filtered,
)
from rb_tui.utils import cy, dim, g, r, y, fzf_multi, set_tag


def _ask(prompt):
    """Опрос меню; None при EOF/Ctrl+C."""
    try:
        return input(prompt)
    except (EOFError, KeyboardInterrupt):
        print()
        return None


def _capture(fn, *args, **kwargs):
    """Собрать вывод функции в строку, чтобы отдать кадр одним write."""
    buf = io.StringIO()
    with contextlib.redirect_stdout(buf):
        fn(*args, **kwargs)
    return buf.getvalue()


def _pause():
    """Дать прочитать результат перед очисткой экрана."""
    if not utils.INTERACTIVE:
        return
    try:
        input(dim("  Enter - дальше... "))
    except (EOFError, KeyboardInterrupt):
        pass


def _menu_items(new, gone):
    items = []
    if new:
        items.append(("Каталог", "1", f"добавить ({len(new)})"))
    if gone:
        items.append(("Каталог", "2", f"убрать ({len(gone)})"))
    items += [
        ("Каталог", "o", "обновить каталог"),
        ("Каталог", "3", "проба"),
        ("Каталог", "4", "в лог"),
        ("Каталог", "h", "спрятать слабые"),
        ("Метрики", "5", "метрики"),
        ("Метрики", "6", "аномалии"),
        ("Метрики", "7", "тренд"),
        ("Инструменты", "c", "конфиг"),
        ("Инструменты", "d", "diff"),
        ("Инструменты", "t", "тег"),
        ("Инструменты", "f", "фильтр"),
        ("Инструменты", "r", "отчёт"),
        ("Инструменты", "a", "агент"),
        ("Инструменты", "s", "настройки"),
        ("Инструменты", "x", "отладка"),
        ("Инструменты", "n", "уведомления"),
        ("Инструменты", "u", "обновление"),
        ("Выход", "q", "выход"),
    ]
    return items


def run(*, base, key, live, new, gone, prev_date, appeared, disappeared,
        cfg_models, probe_budget, source_meta=None, refresh=None):
    """Показать компактный экран и обрабатывать выбор до выхода."""
    last_results = None

    def redraw(full=False):
        """Компактная шапка; полный отчёт - только по явному запросу.

        Экран очищается, а кадр пишется одной строкой: иначе на Windows
        каждый print() перерисовывает консоль и всё «печатается» на глазах.
        """
        console.clear_screen()
        metrics = load_metrics()
        if full:
            text = _capture(
                render_home, cfg_models, live, new, gone, metrics, prev_date,
                appeared, disappeared, base, __version__,
                source_meta=source_meta,
            )
        else:
            text = _capture(
                render_compact, cfg_models, live, new, gone, metrics,
                __version__, source_meta=source_meta, prev_date=prev_date,
                appeared=appeared, disappeared=disappeared,
            )
        console.write_frame(text)

    redraw()
    while True:
        console.write_frame(_capture(render_menu, _menu_items(new, gone)))
        answer = _ask(cy("  выбор: "))
        if answer is None:
            break
        choice = answer.strip().lower()

        if choice == "q":
            break

        elif choice == "o":
            if refresh is None:
                print(y("  обновление каталога недоступно"))
            else:
                try:
                    state = refresh()
                except Exception as e:
                    debug.error("catalog", "обновить каталог", exc=e)
                    print(r(f"  каталог недоступен: {e}"))
                else:
                    live = state["live"]
                    new = state["new"]
                    gone = state["gone"]
                    cfg_models = state["cfg_models"]
                    prev_date = state["prev_date"]
                    appeared = state["appeared"]
                    disappeared = state["disappeared"]
                    source_meta = state["source_meta"]
                    print(g(f"  каталог обновлён: {len(live)} моделей, "
                            f"новых {len(new)}, лишних {len(gone)}"))

        elif choice == "1" and new:
            picked = fzf_multi(new, "Tab - выбрать, Enter - подтвердить, Esc - отмена",
                               "добавить> ")
            if picked:
                ok, msg = apply_edits(adds=picked, comment_out=[], deletes=[],
                                      note_date=datetime.now().strftime("%d.%m.%Y"))
                if ok:
                    print(g(f"добавлено {len(picked)}, бэкап: {msg}"))
                    _, _, cfg_models = load_config()
                    new = [m for m in live if m not in cfg_models]
                    gone = [m for m in cfg_models if m not in live]
                else:
                    print(r(msg))

        elif choice == "2" and gone:
            picked = fzf_multi(gone, "Tab - выбрать, Enter - подтвердить, Esc - отмена",
                               "убрать> ")
            if picked:
                print(f"  действие: {utils.c('c', '1')} закомментировать · "
                      f"{utils.c('d', '1')} удалить · Enter отмена")
                answer = _ask(cy("  выбор: "))
                if answer is None:
                    break
                act = answer.strip().lower()
                if act in ("c", "d"):
                    ok, msg = apply_edits(
                        adds=[], comment_out=picked if act == "c" else [],
                        deletes=picked if act == "d" else [],
                        note_date=datetime.now().strftime("%d.%m.%Y"))
                    if ok:
                        verb = "закомментировано" if act == "c" else "удалено"
                        print(g(f"{verb} {len(picked)}, бэкап: {msg}"))
                        _, _, cfg_models = load_config()
                        new = [m for m in live if m not in cfg_models]
                        gone = [m for m in cfg_models if m not in live]
                    else:
                        print(r(msg))

        elif choice == "3":
            if not key:
                print(y("  для проб нужен apiKey: каталог из IDE-кеша доступен и без него"))
            else:
                results, _throttled = run_probe_cycle(
                    base, key, live, budget=probe_budget)
                if results:
                    print_test_table(results, load_metrics())
                    last_results = results
                elif results is not None:
                    print(y("  нет результатов для таблицы"))

        elif choice == "4" and (last_results or new or gone):
            lines = []
            ts = datetime.now().strftime("%d.%m.%Y %H:%M")
            if last_results:
                oks = [m for m, s, *_ in last_results if s == "OK"]
                errs = [m for m, s, *_ in last_results if s == "ERR"]
                nos = [m for m, s, *_ in last_results if s == "NO"]
                if oks:
                    lines.append(f"OK ({len(oks)}): {', '.join(oks)}")
                if errs:
                    lines.append(f"ERR ({len(errs)}): {', '.join(errs)}")
                if nos:
                    lines.append(f"без ответа ({len(nos)}): {', '.join(nos)}")
            if new:
                lines.append(f"появились в каталоге: {', '.join(new)}")
            if gone:
                lines.append(f"пропали из каталога: {', '.join(gone)}")
            ok, msg = append_log(lines)
            print(g(f"сводка записана в конфиг, бэкап: {msg}") if ok else r(msg))

        elif choice == "h":
            ok, hidden = hide_weak_models(cfg_models, metrics=load_metrics(),
                                          ask=_ask)
            if ok and hidden:
                _, _, cfg_models = load_config()
                new = [m for m in live if m not in cfg_models]
                gone = [m for m in cfg_models if m not in live]

        elif choice == "5":
            metrics = load_metrics()
            print_stats(metrics)
            print_top(metrics, n=10)

        elif choice == "6":
            print_anomalies(load_metrics())

        elif choice == "7":
            mid = _ask(cy("  модель: "))
            if mid is not None and mid.strip():
                mid = mid.strip()
                metrics = load_metrics()
                if mid in metrics:
                    print_trend(mid)
                    print_info(mid, metrics)
                else:
                    print(y(f"  нет данных по модели {mid}"))

        elif choice == "c":
            for issue in config_check():
                print(f"  {issue}")

        elif choice == "d":
            print(diff_with_last_backup())

        elif choice == "t":
            mid = _ask(cy("  модель: "))
            if mid is None:
                break
            tag = _ask(cy("  тег (пусто - снять): "))
            if tag is not None:
                set_tag(mid.strip(), tag.strip())
                print(g(f"  тег '{tag.strip()}' установлен для {mid.strip()}"))

        elif choice == "f":
            tag = _ask(cy("  тег: "))
            if tag is not None:
                print_filtered(live, tag=tag.strip() or None,
                               metrics=load_metrics())

        elif choice == "r":
            redraw(full=True)

        elif choice == "a":
            from rb_tui import schedule as sched
            installed, msg = sched.status()
            print(g(f"  {msg}") if installed else y(f"  {msg}"))
            if not installed:
                answer = _ask(cy("  включить проверку раз в 5 минут? [y/N]: "))
                if answer is not None and answer.strip().lower() in ("y", "д", "yes"):
                    ok, msg = sched.install()
                    print(g(f"  {msg}") if ok else r(f"  {msg}"))

        elif choice == "s":
            from rb_tui import settings
            print("\n".join(settings.summary_lines()))

        elif choice == "x":
            print(dim("  " + debug.paths()["dir"]))
            lines = debug.tail(30)
            if lines:
                print("\n".join("  " + line for line in lines))
            else:
                print(dim("  журнал пока пуст"))

        elif choice == "n":
            report = test_notify()
            if report["ok"]:
                print(g(f"  уведомление показано: {report['detail']}"))
            else:
                print(r(f"  уведомление НЕ показано: {report['detail']}"))
                print(f"  что проверить: {notify_hint()}")

        elif choice == "u":
            try:
                latest = updater.check_cached()
                print(y(f"  доступна v{latest} (у тебя v{__version__})")
                      if latest else g("  обновлений нет"))
            except Exception as e:
                debug.error("update", "проверка обновления", exc=e)
                print(y(f"  проверить не удалось: {e}"))

        else:
            print(y("  нет такого пункта"))

        _pause()
        redraw()

    print(dim("  готово."))
