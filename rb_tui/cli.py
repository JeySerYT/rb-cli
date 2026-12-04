import argparse
import json
import os
import sys

from rb_tui import __version__
from rb_tui import agents, catalog, console, crash, debug, guard, interactive, paths, utils
from rb_tui import commands
from rb_tui.alerts import (
    build_webhook_payload, console_alert, notify_anomalies, notify_hint,
    notify_new_models, notify_stable_to_dead, send_webhook, test_notify,
    webhook_format,
)
from rb_tui.api import base_and_key
from rb_tui.config import config_check, diff_with_last_backup, load_config
from rb_tui.dashboard import serve
from rb_tui.export import export_csv, export_html, export_json
from rb_tui.metrics import (
    load_metrics, prune_history, record_metric, save_metrics,
)
from rb_tui.probe import ProbeThrottled, probe_with_metrics
from rb_tui.render import (
    print_anomalies, print_filtered, print_grouped_by_owner,
    print_history_ascii, print_info, print_lifetime, print_stats, print_test_table,
    print_top, print_trend, render_report,
)
from rb_tui.sync import (
    auto_cleanup, auto_rollback, auto_sync, load_catalog_owned,
    load_prev_catalog, log_auto, save_catalog,
)
from rb_tui.utils import bold, dim, g, prune_backups, r, set_tag, y


def fail(message, code=1):
    """Показать ошибку и выйти, не закрывая окно на Windows мгновенно."""
    debug.error("cli", message)
    print(r(message))
    console.wait_before_exit()
    sys.exit(code)


def _build_parser():
    parser = argparse.ArgumentParser(
        prog="rb-tui",
        description="ReformBoss model catalog manager – sync, test, benchmark, dashboard",
    )
    parser.add_argument("--version", action="store_true", help="Показать версию")
    parser.add_argument("--sync", action="store_true",
                        help="Автосинхронизация каталога + проверка порции моделей")
    parser.add_argument("--report", action="store_true", help="Показать отчёт о каталоге")
    parser.add_argument("--test", action="store_true",
                        help="Проверить порцию моделей (бюджет + ротация)")
    parser.add_argument("--probe-model", type=str, default=None, metavar="MODEL",
                        help="Проверить одну модель (с учётом cooldown)")
    parser.add_argument("--probe-budget", nargs="?", const=guard.DEFAULT_BUDGET,
                        type=int, default=None, metavar="N",
                        help=f"Сколько моделей проверять за прогон (по умолч. {guard.DEFAULT_BUDGET})")
    parser.add_argument("--probe-reset", action="store_true",
                        help="Снять паузу проб (cooldown)")

    parser.add_argument("--top", nargs="?", const=10, type=int, default=None,
                        help="Топ N моделей (по умолч. 10)")
    parser.add_argument("--sort", choices=["ttft", "tps", "rate", "combined"],
                        default=None,
                        help="Сортировка для --top: ttft, tps, rate, combined")
    parser.add_argument("--trend", type=str, default=None, metavar="MODEL",
                        help="Тренд TTFT/TTS/TPS по полной истории")
    parser.add_argument("--stats", action="store_true", help="Общая статистика")
    parser.add_argument("--json", nargs="?", const="", type=str, default=None,
                        help="Экспорт метрик в JSON (без пути – в stdout)")
    parser.add_argument("--export-html", nargs="?", const="", type=str, default=None,
                        help="Экспорт HTML-отчёта (без пути – в stdout)")
    parser.add_argument("--export-csv", nargs="?", const="", type=str, default=None,
                        help="Экспорт CSV (без пути – в stdout)")
    parser.add_argument("--history", type=str, default=None, metavar="MODEL",
                        help="История TTFT модели (ASCII-график)")
    parser.add_argument("--diff", action="store_true", help="Diff с последним бэкапом")
    parser.add_argument("--bench", type=str, default=None, metavar="MODEL",
                        help="Бенчмарк модели на задачах")
    parser.add_argument("--compare", nargs=2, type=str, default=None, metavar=("A", "B"),
                        help="A/B сравнение двух моделей")
    parser.add_argument("--speed", type=str, default=None, metavar="MODEL",
                        help="Тест скорости генерации (tokens/s)")
    parser.add_argument("--serve", action="store_true", help="Запустить HTTP-дашборд")
    parser.add_argument("--serve-host", type=str, default=None,
                        help="Хост дашборда (по умолч. 127.0.0.1)")
    parser.add_argument("--serve-port", type=int, default=None,
                        help="Порт дашборда (по умолч. 9090)")
    parser.add_argument("--config-check", action="store_true", help="Проверить конфиг")
    parser.add_argument("--prune-backups", nargs="?", const=30, type=int, default=None,
                        help="Удалить бэкапы старше N дней (по умолч. 30)")
    parser.add_argument("--settings", nargs="*", default=None, metavar="KEY=VALUE",
                        help="Показать или изменить настройки rb-tui "
                             "(backups_enabled, backups_keep, telemetry_endpoint …)")
    parser.add_argument("--prune-metrics", nargs="?", const=90, type=int, default=None,
                        help="Удалить историю метрик старше N дней (по умолч. 90)")
    parser.add_argument("--test-notify", action="store_true",
                        help="Проверить desktop-уведомления")
    parser.add_argument("--debug-log", nargs="?", const=40, type=int, default=None,
                        metavar="N",
                        help="Показать папку отладки и последние N записей")
    parser.add_argument("--debug-clear", action="store_true",
                        help="Очистить журналы отладки")
    parser.add_argument("--schedule", choices=("install", "status", "remove"),
                        default=None, metavar="ACTION",
                        help="Автозапуск агента: install, status, remove")
    parser.add_argument("--fuzzy", type=str, default=None, metavar="QUERY",
                        help="Поиск/рекомендация модели")
    parser.add_argument("--filter", type=str, default=None, metavar="TAG",
                        help="Фильтр по тегу")
    parser.add_argument("--info", type=str, default=None, metavar="MODEL",
                        help="Информация о модели")
    parser.add_argument("--lifetime", action="store_true", help="Время жизни моделей")
    parser.add_argument("--tag", nargs=2, type=str, default=None, metavar=("MODEL", "TAG"),
                        help="Установить тег модели")
    parser.add_argument("--watch", action="store_true", help="Режим наблюдения (каждые N сек)")
    parser.add_argument("--watch-interval", type=int, default=None, metavar="SEC",
                        help="Интервал --watch в секундах (по умолч. 300)")
    parser.add_argument("--watch-runs", type=int, default=None, metavar="N",
                        help="Сколько циклов --watch выполнить (0 - бесконечно)")
    parser.add_argument("--daemon", action="store_true",
                        help="Фоновый агент: сверять каталог и проверять модели по расписанию")
    parser.add_argument("--every", type=int, default=None, metavar="SEC",
                        help="С --daemon/--schedule: интервал в секундах (по умолч. 300)")
    parser.add_argument("--once", action="store_true",
                        help="С --daemon: один цикл и выход (для проверки)")
    parser.add_argument("--anomalies", action="store_true", help="Найти аномалии")
    parser.add_argument("--group-by-owner", action="store_true", help="Группировка по провайдеру")
    parser.add_argument("--webhook", type=str, default=None, metavar="URL",
                        help="URL вебхука для отправки сводки")
    parser.add_argument("--update", action="store_true",
                        help="Обновить standalone-бинарник до последнего релиза")
    parser.add_argument("--update-check", action="store_true",
                        help="Проверить, есть ли новая версия")
    parser.add_argument("--config", type=str, default=None, metavar="PATH",
                        help="Путь к opencode.json/jsonc (иначе ищется по ОС)")
    parser.add_argument("--source", choices=("auto", "api", "ide"), default="auto",
                        help="Откуда брать каталог: auto (IDE-кеш, иначе API), "
                             "ide (только локальный кеш ИИШКО IDE), api")
    parser.add_argument("--ide-cache", type=str, default=None, metavar="PATH",
                        help="Путь к models-cache.json ИИШКО IDE или к JSON-выгрузке API")
    parser.add_argument("--catalog-json", nargs="?", const="", type=str, default=None,
                        metavar="PATH",
                        help="Выгрузить каталог с метаданными в JSON (без пути - в stdout)")
    parser.add_argument("--list-agents", action="store_true",
                        help="Показать агентов, для которых есть экспорт конфига")
    parser.add_argument("--export-agent", type=str, default=None, metavar="TARGET",
                        choices=tuple(agents.targets()) + ("all",),
                        help="Собрать фрагмент конфига для агента (all - для всех)")
    parser.add_argument("--export-path", type=str, default=None, metavar="PATH",
                        help="Куда записать фрагмент (без пути - в stdout)")
    parser.add_argument("--export-model", type=str, default=None, metavar="MODEL",
                        help="Основная модель для экспорта (по умолч. первая в каталоге)")
    parser.add_argument("--api-key", type=str, default=None, metavar="KEY",
                        help="Ключ для фрагмента конфига (по умолч. плейсхолдер)")
    parser.add_argument("--setup", action="store_true",
                        help="Настроить за один шаг: ключ + конфиги агентов")
    parser.add_argument("--key", type=str, default=None, metavar="KEY",
                        help="API-ключ для любой команды (перекрывает конфиг)")
    parser.add_argument("--base-url", type=str, default=None, metavar="URL",
                        help="Base URL шлюза для любой команды "
                             "(по умолч. https://api.reformboss.com/v1)")
    parser.add_argument("--agent", action="append", default=None, metavar="TARGET",
                        dest="agents",
                        choices=tuple(agents.targets()) + ("all",),
                        help="Для --setup: настроить только эти агенты (можно несколько)")
    parser.add_argument("--dry-run", action="store_true",
                        help="Для --setup: показать план без записи в файлы")
    parser.add_argument("--doctor", action="store_true",
                        help="Проверить ключ, каталог и конфиги агентов")
    parser.add_argument("--uninstall", action="store_true",
                        help="Удалить rb-tui: кеш, ключ и (если можно) бинарник")
    parser.add_argument("--restore-config", action="store_true",
                        help="С --uninstall: вернуть конфиг OpenCode из бэкапа")
    parser.add_argument("--keep-cache", action="store_true",
                        help="С --uninstall: не трогать метрики и ключ")
    parser.add_argument("-y", "--yes", action="store_true",
                        help="С --uninstall: не спрашивать подтверждение")
    parser.add_argument("--diag", action="store_true",
                        help="Показать диагностику для отчёта об ошибке")
    parser.add_argument("--report-bug", nargs="?", const="", type=str, default=None,
                        metavar="FILE",
                        help="Открыть Issue с сохранённым отчётом о падении")
    return parser


_SUBCOMMANDS = {
    "sync": ["--sync"],
    "report": ["--report"],
    "test": ["--test"],
    "stats": ["--stats"],
    "top": ["--top"],
    "doctor": ["--doctor"],
    "setup": ["--setup"],
    "update": ["--update"],
    "uninstall": ["--uninstall"],
    "daemon": ["--daemon"],
    "watch": ["--watch"],
    "serve": ["--serve"],
    "diag": ["--diag"],
    "config-check": ["--config-check"],
    "schedule": ["--schedule"],
}

# Действия, которые нельзя совмещать: раньше лишний флаг молча игнорировался.
_ACTIONS = (
    ("version", "--version"),
    ("diag", "--diag"),
    ("report_bug", "--report-bug"),
    ("update_check", "--update-check"),
    ("update", "--update"),
    ("probe_reset", "--probe-reset"),
    ("prune_backups", "--prune-backups"),
    ("settings", "--settings"),
    ("prune_metrics", "--prune-metrics"),
    ("test_notify", "--test-notify"),
    ("debug_log", "--debug-log"),
    ("debug_clear", "--debug-clear"),
    ("schedule", "--schedule"),
    ("list_agents", "--list-agents"),
    ("setup", "--setup"),
    ("doctor", "--doctor"),
    ("uninstall", "--uninstall"),
    ("catalog_json", "--catalog-json"),
    ("export_agent", "--export-agent"),
    ("diff", "--diff"),
    ("config_check", "--config-check"),
    ("info", "--info"),
    ("history", "--history"),
    ("trend", "--trend"),
    ("lifetime", "--lifetime"),
    ("anomalies", "--anomalies"),
    ("stats", "--stats"),
    ("top", "--top"),
    ("json", "--json"),
    ("export_html", "--export-html"),
    ("export_csv", "--export-csv"),
    ("group_by_owner", "--group-by-owner"),
    ("tag", "--tag"),
    ("serve", "--serve"),
    ("fuzzy", "--fuzzy"),
    ("filter", "--filter"),
    ("bench", "--bench"),
    ("compare", "--compare"),
    ("speed", "--speed"),
    ("watch", "--watch"),
    ("daemon", "--daemon"),
    ("sync", "--sync"),
    ("report", "--report"),
    ("test", "--test"),
    ("probe_model", "--probe-model"),
)


def _expand_subcommands(argv):
    """`rb-tui sync` → `rb-tui --sync`, `rb-tui schedule install` → флаг."""
    if not argv:
        return argv
    head = argv[0].lower()
    if head in _SUBCOMMANDS:
        return _SUBCOMMANDS[head] + argv[1:]
    return argv


def _is_active(value):
    return value is not None and value is not False


def _validate_args(parser, args):
    """Не дать флагам молча игнорироваться.

    Раньше `--sync --report` показывал только синк, а `--probe-budget` без
    прогона не делал ничего. Теперь это ошибка с подсказкой.
    """
    active = [flag for attr, flag in _ACTIONS
              if _is_active(getattr(args, attr))]
    if len(active) > 1:
        names = set(active)
        allowed = (
            names <= {"--report", "--test"}
            or names <= {"--report", "--probe-model"}
        )
        if not allowed:
            parser.error("выбери одно действие: " + ", ".join(sorted(names)))

    if args.probe_budget is not None and not any(
            getattr(args, name) for name in ("sync", "test", "watch", "daemon")) \
            and args.schedule != "install":
        parser.error("--probe-budget работает с --sync, --test, --watch, "
                     "--daemon или --schedule install")
    if args.every is not None and not (
            args.daemon or args.schedule == "install"):
        parser.error("--every работает с --daemon или --schedule install")
    if args.once and not args.daemon:
        parser.error("--once работает только с --daemon")
    if args.sort is not None and args.top is None:
        parser.error("--sort работает только с --top")
    if args.watch_interval is not None and not args.watch:
        parser.error("--watch-interval работает только с --watch")
    if args.watch_runs is not None and not args.watch:
        parser.error("--watch-runs работает только с --watch")
    if (args.serve_host is not None or args.serve_port is not None) \
            and not args.serve:
        parser.error("--serve-host и --serve-port работают только с --serve")
    if (args.export_path is not None or args.export_model is not None
            or args.api_key is not None) and not args.export_agent:
        parser.error("--export-path, --export-model и --api-key работают "
                     "только с --export-agent")
    if args.agents and not args.setup:
        parser.error("--agent работает только с --setup")
    if args.dry_run and not (args.setup or args.uninstall):
        parser.error("--dry-run работает с --setup или --uninstall")
    if (args.restore_config or args.keep_cache or args.yes) \
            and not args.uninstall:
        parser.error("--restore-config, --keep-cache и --yes работают "
                     "только с --uninstall")


def _require_key(key):
    """Пробы и бенчмарки ходят в API: без ключа их не запустить."""
    if not key:
        fail("  apiKey не найден: пробы и бенчмарки обращаются к API")


def _run_probe_command(count, models, handler, *handler_args):
    """Забронировать бюджет, выполнить сценарий и списать только успех."""
    if not commands.reserve_probes(count, models):
        return
    try:
        handler(*handler_args)
    except ProbeThrottled as e:
        commands.handle_throttle(e)
    else:
        guard.commit(count, models)


def _base_and_key(settings):
    """baseURL и ключ: конфиг → переменные окружения → сохранённый ключ."""
    return base_and_key(settings)


def _optional_config():
    """Настройки OpenCode, если конфиг есть; иначе пустые (для офлайн-экспорта)."""
    if not os.path.isfile(utils.get_config()):
        return {}, []
    try:
        _raw, settings, cfg_models = load_config()
        return settings, cfg_models
    except Exception:
        return {}, []


def _refresh_catalog(source, base, key, ide_cache):
    """Перечитать каталог и заново посчитать new/gone для интерактивного экрана.

    Кнопка «обновить каталог» должна видеть свежий список моделей, а не тот,
    что был на старте: иначе новые модели не появляются до перезапуска.
    """
    live, owned, err, meta, _details = catalog.fetch(
        source, base, key, ide_cache,
    )
    if live is None:
        raise RuntimeError(err or "каталог недоступен")
    _raw, _settings, cfg_models = load_config()
    new = [m for m in live if m not in cfg_models]
    gone = [m for m in cfg_models if m not in live]
    prev_date, prev = load_prev_catalog()
    if prev is None:
        appeared, disappeared = [], []
    else:
        appeared = [m for m in live if m not in prev]
        disappeared = [m for m in prev if m not in live]
    save_catalog(live, owned)
    return {
        "live": live,
        "new": new,
        "gone": gone,
        "cfg_models": cfg_models,
        "prev_date": prev_date,
        "appeared": appeared,
        "disappeared": disappeared,
        "source_meta": meta,
    }


def main(argv=None):
    utils.ensure_setup()
    argv = _expand_subcommands(
        list(sys.argv[1:] if argv is None else argv))
    parser = _build_parser()
    args = parser.parse_args(argv)
    _validate_args(parser, args)

    # Перехват падений ставим до любой реальной работы.
    debug.install()
    crash.install()

    if args.config:
        paths.set_config_path(args.config)

    # --key/--base-url работают для любой команды, а не только для --setup.
    if args.key:
        os.environ["REFORMBOSS_API_KEY"] = args.key
    if args.base_url:
        os.environ["REFORMBOSS_API_BASE_URL"] = args.base_url

    if args.version:
        print(f"rb-tui v{__version__}")
        return

    if args.diag:
        print(crash.diagnostics_text())
        return

    if args.report_bug is not None:
        try:
            crash.send_report(args.report_bug or None)
        except (OSError, ValueError) as e:
            fail(f"  {e}")
        return

    if args.update_check:
        from rb_tui import update as updater
        try:
            current, latest, newer = updater.check()
        except updater.UpdateError as e:
            fail(f"  {e}")
        if newer:
            print(y(f"  есть новая версия: v{current} → v{latest}"))
            print(dim("  обновить: rb-tui --update"))
        else:
            print(g(f"  уже последняя версия: v{current}"))
        return

    if args.update:
        from rb_tui import update as updater
        try:
            updater.update(progress=lambda msg: print(msg))
        except updater.UpdateError as e:
            fail(f"  {e}")
        return

    if args.debug_log is not None:
        paths_ = debug.paths()
        print(f"  папка отладки: {paths_['dir']}")
        print(f"  размер: {debug.size_bytes()} байт")
        lines = debug.tail(max(1, args.debug_log))
        if lines:
            print()
            for line in lines:
                print("  " + line)
        else:
            print(dim("  журнал пока пуст"))
        return

    if args.debug_clear:
        removed = debug.clear()
        print(g(f"  журналы отладки очищены: файлов {removed}"))
        return

    if args.settings is not None:
        from rb_tui import settings
        for token in args.settings:
            key, sep, raw = token.partition("=")
            if not sep:
                fail(f"  формат ключ=значение, а не {token!r}")
            ok, msg = settings.set_value(key.strip(), raw)
            print(g(f"  {msg}") if ok else r(f"  {msg}"))
            if not ok:
                return
        print(bold("  НАСТРОЙКИ rb-tui"))
        print("\n".join(settings.summary_lines()))
        return

    if args.daemon:
        from rb_tui import agent
        every = args.every or agent.DEFAULT_EVERY
        probe = 1 if args.probe_budget is None else args.probe_budget
        return agent.run(every=every, probe=probe, once=args.once,
                         echo=args.once)

    commands.notify_update_available()

    if args.probe_reset:
        guard.clear_cooldown()
        print(g("  пауза проб снята"))
        return

    if args.prune_backups is not None:
        removed = prune_backups(days=args.prune_backups)
        print(f"  удалено {removed} бэкапов старше {args.prune_backups} дней")
        return

    if args.prune_metrics is not None:
        kept, removed = prune_history(days=args.prune_metrics)
        print(f"  история: оставлено {kept}, удалено {removed} записей "
              f"старше {args.prune_metrics} дней")
        return

    if args.test_notify:
        report = test_notify()
        if report["ok"]:
            print(g(f"  уведомление показано: {report['detail']}"))
        else:
            print(r(f"  уведомление НЕ показано: {report['detail']}"))
            console_alert("rb-tui: проверка уведомлений",
                          "Если ты это видишь - desktop-уведомления не работают.")
            print(f"  что проверить: {notify_hint()}")
            sys.exit(1)
        return

    if args.schedule:
        from rb_tui import schedule as sched
        every = args.every or sched.DEFAULT_EVERY
        probe = 1 if args.probe_budget is None else args.probe_budget
        if args.schedule == "install":
            ok, msg = sched.install(every, probe)
            debug.event("schedule", "install", every=every, probe=probe,
                        ok=ok, detail=msg)
        elif args.schedule == "remove":
            ok, msg = sched.uninstall()
            debug.event("schedule", "remove", ok=ok, detail=msg)
        else:
            ok, msg = sched.status()
        print(g(f"  {msg}") if ok else r(f"  {msg}"))
        if not ok and args.schedule != "status":
            sys.exit(1)
        return

    if args.list_agents:
        for name in agents.targets():
            print(f"  {name:<10} {agents.label(name)}")
        return

    if args.setup:
        from rb_tui import setup as setup_mod
        settings, _cfg_models = _optional_config()
        _lines, code = setup_mod.run(
            key=args.key, base_url=args.base_url, agents=args.agents,
            dry_run=args.dry_run, settings=settings,
        )
        if code:
            console.wait_before_exit()
            sys.exit(code)
        return

    if args.doctor:
        from rb_tui import setup as setup_mod
        settings, _cfg_models = _optional_config()
        code = setup_mod.doctor(settings=settings)
        if code:
            console.wait_before_exit()
            sys.exit(code)
        return

    if args.uninstall:
        from rb_tui import uninstall as uninstall_mod
        _lines, code = uninstall_mod.run(
            restore=args.restore_config, keep_cache=args.keep_cache,
            dry_run=args.dry_run, yes=args.yes,
        )
        if code:
            console.wait_before_exit()
            sys.exit(code)
        return

    if args.catalog_json is not None or args.export_agent:
        settings, _cfg_models = _optional_config()
        base, key = _base_and_key(settings)
        live, _owned, err, source_meta, details = catalog.fetch(
            args.source, base, key, args.ide_cache,
        )
        if live is None:
            fail(f"  каталог недоступен: {err}")

        if args.catalog_json is not None:
            payload = {
                "source": (source_meta or {}).get("source"),
                "path": (source_meta or {}).get("path"),
                "fetched_at": (source_meta or {}).get("fetched_at"),
                "count": len(live),
                "models": details,
            }
            text = json.dumps(payload, ensure_ascii=False, indent=2) + "\n"
            if args.catalog_json:
                agents.write_output(text, args.catalog_json)
                print(f"  экспорт: {args.catalog_json}")
            else:
                print(text, end="")
            return

        try:
            if args.export_agent == "all":
                rendered = agents.render_all(
                    details, base, args.api_key, args.export_model,
                )
                out = agents.write_many(rendered, args.export_path)
            else:
                text = agents.render(
                    args.export_agent, details, base, args.api_key, args.export_model,
                )
                out = agents.write_output(text, args.export_path)
        except ValueError as e:
            fail(f"  {e}")
        if args.export_path:
            print(f"  экспорт: {out}")
        else:
            print(out, end="" if out.endswith("\n") else "\n")
        return

    config_path = utils.get_config()
    if not os.path.isfile(config_path):
        print(r(f"конфиг не найден: {config_path}"))
        print(dim("  проверены пути:"))
        for path in paths.searched_paths():
            print(dim(f"    {path}"))
        print(dim("  укажи путь вручную: rb-tui --config <файл> "
                  "или переменной RB_TUI_CONFIG"))
        fail("  без конфига OpenCode работать не с чем")

    try:
        raw, settings, cfg_models = load_config()
    except Exception as e:
        ok, msg = auto_rollback()
        if ok:
            print(y(f"конфиг был сломан, откатился к {msg}"))
            try:
                raw, settings, cfg_models = load_config()
            except Exception as e2:
                fail(f"после отката всё ещё не читается: {e2}")
        else:
            fail(f"не смог разобрать конфиг: {e} ({msg})")

    base, key = _base_and_key(settings)

    if args.diff:
        print(diff_with_last_backup())
        return

    if args.config_check:
        for issue in config_check():
            print(f"  {issue}")
        return

    if args.info:
        print_info(args.info, load_metrics())
        return

    if args.history:
        print_history_ascii(args.history, load_metrics())
        return

    if args.trend:
        print_trend(args.trend)
        return

    if args.lifetime:
        print_lifetime(load_metrics())
        return

    if args.anomalies:
        print_anomalies(load_metrics())
        return

    if args.stats:
        print_stats(load_metrics())
        return

    if args.top is not None:
        print_top(load_metrics(), n=args.top, sort_by=args.sort or "ttft")
        return

    if args.json is not None:
        out = export_json(args.json or None)
        print(f"  экспорт: {out}" if args.json else out)
        return

    if args.export_html is not None:
        out = export_html(args.export_html or None)
        print(f"  экспорт: {out}" if args.export_html else out)
        return

    if args.export_csv is not None:
        out = export_csv(args.export_csv or None)
        print(f"  экспорт: {out}" if args.export_csv else out)
        return

    if args.group_by_owner:
        print_grouped_by_owner(load_metrics(), owned=load_catalog_owned())
        return

    if args.tag:
        set_tag(args.tag[0], args.tag[1])
        print(f"  тег '{args.tag[1]}' установлен для {args.tag[0]}")
        return

    if args.serve:
        serve(host=args.serve_host or "127.0.0.1",
              port=args.serve_port or 9090)
        return

    if args.fuzzy:
        commands.cmd_fuzzy(args.fuzzy, metrics=load_metrics())
        return

    if args.filter:
        metrics = load_metrics()
        live, _owned, err, _meta, _details = catalog.fetch(
            args.source, base, key, args.ide_cache,
        )
        if live is None:
            print(r(f"каталог недоступен: {err}"))
            return
        print_filtered(live, tag=args.filter, metrics=metrics)
        return

    if args.bench:
        _require_key(key)
        _run_probe_command(3, [args.bench], commands.cmd_bench, base, key, args.bench)
        return

    if args.compare:
        _require_key(key)
        _run_probe_command(6, args.compare, commands.cmd_compare,
                           base, key, args.compare[0], args.compare[1])
        return

    if args.speed:
        _require_key(key)
        _run_probe_command(1, [args.speed], commands.cmd_speed, base, key, args.speed)
        return

    if args.webhook:
        metrics = load_metrics()
        payload = build_webhook_payload(metrics, fmt=webhook_format(args.webhook))
        ok = send_webhook(args.webhook, payload)
        print(g("вебхук отправлен") if ok else r("ошибка вебхука"))
        return

    if args.watch:
        _require_key(key)
        commands.cmd_watch(
            base, key,
            interval=300 if args.watch_interval is None else args.watch_interval,
            runs=0 if args.watch_runs is None else args.watch_runs,
            budget=args.probe_budget,
            catalog_fetch=lambda: catalog.fetch(
                args.source, base, key, args.ide_cache,
            ),
        )
        return

    live, owned, err, source_meta, details = catalog.fetch(
        args.source, base, key, args.ide_cache,
    )
    if live is None:
        fail(f"каталог недоступен: {err}")

    new = [m for m in live if m not in cfg_models]
    gone = [m for m in cfg_models if m not in live]

    prev_date, prev = load_prev_catalog()
    if prev is None:
        appeared, disappeared = [], []
    else:
        appeared = [m for m in live if m not in prev]
        disappeared = [m for m in prev if m not in live]
    save_catalog(live, owned)

    if args.probe_model:
        _require_key(key)
        mid = args.probe_model
        line = guard.cooldown_status_line()
        if line:
            print(y("  ⏸ " + line))
            return
        if guard.daily_remaining() <= 0:
            print(y(f"  суточный лимит проб исчерпан ({guard.DEFAULT_DAILY_BUDGET}), "
                    f"продолжу завтра"))
            return
        if mid not in live:
            print(r(f"  {mid} нет в каталоге API – проверять бессмысленно"))
            return
        status, ttft, tts, total, tokens, fp, msg = probe_with_metrics(base, key, mid)
        if status == "THROTTLE":
            left = guard.set_cooldown(reason=str(msg)[:80])
            print(r(f"  ⛔ API включил защиту: {msg}"))
            print(y(f"  пробы на паузе {guard.human_left(left)}, метрика не записана"))
            return
        metrics = record_metric(
            load_metrics(), mid, status, ttft, total, tokens, fp, msg, tts=tts,
        )
        save_metrics(metrics)
        guard.commit(1, [mid])
        tts_s = f"  tts={tts}" if tts is not None else ""
        print(f"  {mid}: {status}  ttft={ttft}{tts_s}  total={total}  tokens={tokens}")
        return

    if args.sync:
        _require_key(key)
        if not auto_sync(new, gone, live, source_meta=source_meta):
            fail("  синхронизация не удалась, конфиг не изменён")
        if args.probe_budget == 0:
            notify_new_models(new)
            log_auto(f"sync: каталог={len(live)}, пробы пропущены")
            return
        results, _throttled = commands.run_probe_cycle(
            base, key, live, budget=args.probe_budget, progress=True)
        if results is None:
            return

        metrics = load_metrics()
        ok_count = sum(1 for item in results if item[1] == "OK")
        if results:
            print(f"  {g(f'✅ {ok_count}/{len(results)} доступны')}, метрики сохранены")
        else:
            print(y("  метрики не обновлялись"))

        notify_new_models(new)
        notify_stable_to_dead(metrics)
        notify_anomalies(metrics)
        auto_cleanup()
        log_auto(f"sync: тест {ok_count}/{len(results)} живых")
        return

    if args.report or args.test or not utils.INTERACTIVE:
        render_report(cfg_models, live, new, gone, bool(key), base,
                      prev_date, appeared, disappeared, source_meta=source_meta)
        if args.test:
            _require_key(key)
            results, _throttled = commands.run_probe_cycle(
                base, key, live, budget=args.probe_budget)
            if results:
                print_test_table(results, load_metrics())
            elif results is not None:
                print(y("  нет результатов для таблицы"))
        return

    interactive.run(
        base=base, key=key, live=live, new=new, gone=gone, prev_date=prev_date,
        appeared=appeared, disappeared=disappeared, cfg_models=cfg_models,
        probe_budget=args.probe_budget, source_meta=source_meta,
        refresh=lambda: _refresh_catalog(
            args.source, base, key, args.ide_cache),
    )


if __name__ == "__main__":
    main()
