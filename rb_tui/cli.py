import argparse
import json
import os
import sys

from rb_tui import __version__
from rb_tui import (agents, catalog, console, crash, debug, guard, interactive,
                    paths, picker, status_page, utils)
from rb_tui import commands
from rb_tui.alerts import (
    build_webhook_payload, console_alert, notify_changes, notify_hint,
    send_webhook, test_notify, webhook_format,
)
from rb_tui.api import base_and_key
from rb_tui.config import (config_check, diff_with_last_backup, load_config,
                           normalize_names)
from rb_tui.dashboard import (DEFAULT_HOST, DEFAULT_PORT, serve, serve_status,
                              stop_serve)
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
    auto_cleanup, auto_rollback, auto_sync, hide_failed, load_catalog_owned,
    load_prev_catalog, log_auto, save_catalog,
)
from rb_tui.utils import bold, dim, g, prune_backups, r, set_tag, y


def fail(message, code=1):
    """Показать ошибку и выйти, не закрывая окно на Windows мгновенно."""
    debug.error("cli", message)
    print(r(message))
    console.wait_before_exit()
    sys.exit(code)


_S = argparse.SUPPRESS

# Плоские флаги времён «одного большого argparse». Они по-прежнему
# распознаются (README, скрипты, привычка), но спрятаны в --help: вместо
# них команды с собственными опциями, как в opencode.
_LEGACY_FLAGS = (
    (("--version",), {"action": "store_true"}),
    (("--sync",), {"action": "store_true"}),
    (("--report",), {"action": "store_true"}),
    (("--test",), {"action": "store_true"}),
    (("--probe-model",), {"type": str, "metavar": "MODEL"}),
    (("--probe-budget",), {"nargs": "?", "const": guard.DEFAULT_BUDGET,
                           "type": int, "metavar": "N"}),
    (("--probe-reset",), {"action": "store_true"}),
    (("--top",), {"nargs": "?", "const": 10, "type": int, "metavar": "N"}),
    (("--sort",), {"choices": ["ttft", "tps", "rate", "combined"]}),
    (("--trend",), {"type": str, "metavar": "MODEL"}),
    (("--stats",), {"action": "store_true"}),
    (("--json",), {"nargs": "?", "const": "", "type": str, "metavar": "PATH"}),
    (("--export-html",), {"nargs": "?", "const": "", "type": str, "metavar": "PATH"}),
    (("--export-csv",), {"nargs": "?", "const": "", "type": str, "metavar": "PATH"}),
    (("--history",), {"type": str, "metavar": "MODEL"}),
    (("--diff",), {"action": "store_true"}),
    (("--bench",), {"type": str, "metavar": "MODEL"}),
    (("--compare",), {"nargs": 2, "type": str, "metavar": ("A", "B")}),
    (("--speed",), {"type": str, "metavar": "MODEL"}),
    (("--serve",), {"action": "store_true"}),
    (("--serve-host",), {"type": str, "metavar": "HOST"}),
    (("--serve-port",), {"type": int, "metavar": "PORT"}),
    (("--config-check",), {"action": "store_true"}),
    (("--prune-backups",), {"nargs": "?", "const": 30, "type": int, "metavar": "DAYS"}),
    (("--prune-metrics",), {"nargs": "?", "const": 90, "type": int, "metavar": "DAYS"}),
    (("--test-notify",), {"action": "store_true"}),
    (("--debug-log",), {"nargs": "?", "const": 40, "type": int, "metavar": "N"}),
    (("--debug-clear",), {"action": "store_true"}),
    (("--settings",), {"nargs": "*", "metavar": "KEY=VALUE"}),
    (("--schedule",), {"choices": ("install", "status", "remove"),
                       "metavar": "ACTION"}),
    (("--fuzzy",), {"type": str, "metavar": "QUERY"}),
    (("--filter",), {"type": str, "metavar": "TAG"}),
    (("--info",), {"type": str, "metavar": "MODEL"}),
    (("--lifetime",), {"action": "store_true"}),
    (("--tag",), {"nargs": 2, "type": str, "metavar": ("MODEL", "TAG")}),
    (("--watch",), {"action": "store_true"}),
    (("--watch-interval",), {"type": int, "metavar": "SEC"}),
    (("--watch-runs",), {"type": int, "metavar": "N"}),
    (("--daemon",), {"action": "store_true"}),
    (("--every",), {"type": int, "metavar": "SEC"}),
    (("--once",), {"action": "store_true"}),
    (("--anomalies",), {"action": "store_true"}),
    (("--group-by-owner",), {"action": "store_true"}),
    (("--webhook",), {"type": str, "metavar": "URL"}),
    (("--update",), {"action": "store_true"}),
    (("--update-check",), {"action": "store_true"}),
    (("--config",), {"type": str, "metavar": "PATH"}),
    (("--source",), {"choices": ("auto", "api", "ide")}),
    (("--ide-cache",), {"type": str, "metavar": "PATH"}),
    (("--catalog-json",), {"nargs": "?", "const": "", "type": str, "metavar": "PATH"}),
    (("--list-agents",), {"action": "store_true"}),
    (("--export-agent",), {"type": str, "metavar": "TARGET",
                           "choices": tuple(agents.targets()) + ("all",)}),
    (("--export-path",), {"type": str, "metavar": "PATH"}),
    (("--export-model",), {"type": str, "metavar": "MODEL"}),
    (("--api-key",), {"type": str, "metavar": "KEY"}),
    (("--setup",), {"action": "store_true"}),
    (("--key",), {"type": str, "metavar": "KEY"}),
    (("--base-url",), {"type": str, "metavar": "URL"}),
    (("--agent",), {"action": "append", "dest": "agents", "metavar": "TARGET",
                    "choices": tuple(agents.targets()) + ("all",)}),
    (("--dry-run",), {"action": "store_true"}),
    (("--doctor",), {"action": "store_true"}),
    (("--uninstall",), {"action": "store_true"}),
    (("--restore-config",), {"action": "store_true"}),
    (("--keep-cache",), {"action": "store_true"}),
    (("-y", "--yes"), {"action": "store_true"}),
    (("--diag",), {"action": "store_true"}),
    (("--report-bug",), {"nargs": "?", "const": "", "type": str, "metavar": "FILE"}),
)

# Значения по умолчанию жив здесь, а не в add_argument: argparse иначе
# затирает значение, заданное до команды (см. _CommandParser.parse_args).
_DEFAULTS = {
    "command": None,
    "version": False, "sync": False, "report": False, "test": False,
    "probe_model": None, "probe_budget": None, "probe_reset": False,
    "top": None, "sort": None, "trend": None, "stats": False,
    "json": None, "export_html": None, "export_csv": None, "history": None,
    "diff": False, "bench": None, "compare": None, "speed": None,
    "serve": False, "serve_host": None, "serve_port": None, "serve_action": None,
    "config_check": False, "prune_backups": None, "prune_metrics": None,
    "test_notify": False, "debug_log": None, "debug_clear": False,
    "settings": None, "schedule": None, "fuzzy": None, "filter": None,
    "info": None, "lifetime": False, "tag": None, "watch": False,
    "watch_interval": None, "watch_runs": None, "daemon": False,
    "every": None, "once": False, "anomalies": False, "group_by_owner": False,
    "webhook": None, "update": False, "update_check": False, "config": None,
    "source": "auto", "ide_cache": None, "catalog_json": None,
    "list_agents": False, "export_agent": None, "export_path": None,
    "export_model": None, "api_key": None, "setup": False, "key": None,
    "base_url": None, "agents": None, "dry_run": False, "doctor": False,
    "uninstall": False, "restore_config": False, "keep_cache": False,
    "yes": False, "diag": False, "report_bug": None, "model": None,
    "other": None, "action": None, "view": None, "value": None,
    "args": None, "count": None, "speed_only": False, "check_only": False,
    "agent_log": None, "no_telemetry": False, "telemetry_dump": False,
    "telemetry_send": False, "prune_unstable": False, "dead_only": False,
    "normalize_names": False,
}

# Опции, общие у всех команд, - где они реально нужны.
_CONN = {
    "--config": {"type": str, "metavar": "PATH",
                 "help": "путь к opencode.json/jsonc (иначе по ОС)"},
    "--key": {"type": str, "metavar": "KEY",
              "help": "API-ключ (перекрывает конфиг)"},
    "--base-url": {"type": str, "metavar": "URL",
                   "help": "base URL шлюза (default: https://api.reformboss.com/v1)"},
    "--source": {"choices": ("auto", "api", "ide"),
                 "help": "источник каталога (default: auto)"},
    "--ide-cache": {"type": str, "metavar": "PATH",
                    "help": "models-cache.json IDE или JSON-выгрузка API"},
}

# Прежние глаголы: теперь это обычные флаги/команды. Нужно, чтобы
# `rb-tui daemon --every 60` и `rb-tui top 5` не умерли после рефакторинга.
_LEGACY_COMMANDS = {
    "daemon": ["agent", "run"],
    "watch": ["agent", "watch"],
    "top": ["stats", "top"],
    "schedule": ["agent"],
    "config-check": ["config", "check"],
    "autostart": ["agent", "install"],
    "hooks": ["config"],
}


_USAGE = {
    # Строка usage приходится писать руками: в 3.14 у HelpFormatter больше нет
    # _format_actions_usage, а скрывать в usage 60 легаси-флагов переопределением
    # add_usage значило бы зависеть от приватного API.
    "": "[-h] [--version] [-y] КОМАНДА ...",
    "sync": "[--probe-budget N]",
    "report": "[--diff]",
    "models": "[--json] [--all] [--limit N]",
    "config": "[ACTION] [ARG ...] [--backups D] [--metrics D] [--dead-only] "
              "[--path P] [--model M] [--api-key K]",
    "test": "[--probe-budget N] [--probe-reset] [--model MODEL] "
            "[--webhook URL]",
    "probe": "MODEL [--probe-reset]",
    "bench": "MODEL [OTHER] [--speed]",
    "stats": "[ВИД] [ARG] [--sort S] [--json PATH] [--html PATH] "
             "[--csv PATH] [--webhook URL]",
    "serve": "[start|stop|status] [--host HOST] [--port PORT]",
    "agent": "[ACTION] [N] [--every N] [--probe-budget N] [--interval SEC] "
             "[--runs N] [--lines N]",
    "setup": "[--agent NAME] [--dry-run]",
    "doctor": "",
    "update": "[--check]",
    "uninstall": "[--restore-config] [--keep-cache] [--dry-run]",
    "debug": "[N] [--clear] [--notify] [--report FILE]",
    "diag": "",
    "version": "",
}


class _Formatter(argparse.RawDescriptionHelpFormatter):
    """Только заголовки секций; %(prog)s подставляет и алиасы команд."""


class _CommandParser(argparse.ArgumentParser):
    """Парсер, который дописывает значения по умолчанию после разбора.

    Флаги объявлены с default=SUPPRESS: иначе подкоманда перезатирала бы
    значение, указанное до неё (`rb-tui --base-url X serve`).
    """

    def __init__(self, *args, **kwargs):
        kwargs.setdefault("formatter_class", _Formatter)
        super().__init__(*args, **kwargs)

    def parse_args(self, argv=None, namespace=None):
        args = super().parse_args(argv, namespace)
        for attr, value in _DEFAULTS.items():
            if getattr(args, attr, _S) is _S:
                setattr(args, attr, value)
        _normalize(args)
        return args


def _legacy(parser):
    """Добавить старые плоские флаги, не перекрывая объявленные заново."""
    known = parser._option_string_actions
    for names, kwargs in _LEGACY_FLAGS:
        if any(name in known for name in names):
            continue
        parser.add_argument(*names, default=_S, help=_S, **kwargs)


def _conn(parser, *names):
    """Показать общие опции соединения в справке команды."""
    known = parser._option_string_actions
    for name in names:
        if name in known:
            continue
        kwargs = dict(_CONN[name])
        help_text = kwargs.pop("help")
        parser.add_argument(name, default=_S, help=help_text, **kwargs)


def _build_parser():
    parser = _CommandParser(
        prog="rb-tui",
        usage=f"%(prog)s {_USAGE['']}",
        description="Каталог моделей ReformBoss для OpenCode: синк, пробы, "
                    "метрики, дашборд, фоновый агент.",
        epilog=(
            "примеры:\n"
            "  rb-tui sync                  каталог в конфиг + проверить порцию\n"
            "  rb-tui probe gpt-5           проверить одну модель\n"
            "  rb-tui stats top 5 --sort tps\n"
            "  rb-tui serve                 дашборд на 127.0.0.1:9090\n"
            "  rb-tui serve stop            остановить дашборд\n"
            "  rb-tui agent install --every 600\n"
            "  rb-tui config settings backups_keep=10\n"
            "  rb-tui config prune-unstable --dry-run\n"
            "\n"
            "общие флаги (--config, --key, --base-url, --source, --ide-cache)\n"
            "работают и до команды, и после неё.\n"
            "без аргументов - интерактивный экран; старые плоские флаги\n"
            "(--sync, --serve-port, --top 5) тоже по-прежнему действуют."
        ),
    )
    parser.add_argument("--version", action="store_true", default=_S,
                        help="версия rb-tui")
    parser.add_argument("-y", "--yes", action="store_true", default=_S,
                        help="не спрашивать подтверждение")
    parser.add_argument("--no-telemetry", action="store_true", default=_S,
                        help="не собирать телеметрию в этом запуске")
    _conn(parser, "--config", "--key", "--base-url", "--source", "--ide-cache")
    # prog задаём явно: без него argparse строит префикс подкоманд из usage,
    # и до 3.13 «rb-tui [-h] ... КОМАНДА» попадал в каждую справку команды.
    sub = parser.add_subparsers(dest="command", metavar="КОМАНДА",
                                prog=parser.prog)

    def cmd(name, help_text, aliases=()):
        sub_parser = sub.add_parser(
            name, aliases=list(aliases), help=help_text, description=help_text,
            usage=f"%(prog)s {_USAGE.get(name, '')}".rstrip())
        # Выключатель телеметрии должен работать и после команды: argparse
        # не возвращает неразобранные опции родителю.
        sub_parser.add_argument("--no-telemetry", action="store_true",
                                default=_S,
                                help="не собирать телеметрию в этом запуске")
        return sub_parser

    # --- каталог и конфиг -------------------------------------------------
    sp = cmd("sync", "синхронизировать каталог ReformBoss с конфигом OpenCode")
    sp.add_argument("--probe-budget", nargs="?", const=guard.DEFAULT_BUDGET,
                    type=int, default=_S, metavar="N",
                    help=f"сколько моделей проверить за прогон (default: {guard.DEFAULT_BUDGET})")
    _legacy(sp)

    sp = cmd("report", "отчёт по каталогу: что добавилось и пропало")
    sp.add_argument("--diff", action="store_true", default=_S,
                    help="diff конфига с последним бэкапом")
    _legacy(sp)

    sp = cmd("models", "каталог, статус, скорость и автовыбор основной модели")
    sp.add_argument("--json", dest="models_json", action="store_true",
                    default=_S, help="выгрузить JSON")
    sp.add_argument("--all", dest="models_all", action="store_true",
                    default=_S, help="показать и недоступные модели")
    sp.add_argument("--limit", type=int, default=_S, metavar="N",
                    help="сколько строк показать (default: 20)")
    _legacy(sp)

    sp = cmd("config", "конфиг и настройки rb-tui")
    sp.add_argument("action", metavar="ACTION", nargs="?",
                    choices=("check", "settings", "prune", "prune-unstable",
                             "normalize-names", "tag", "agents", "export",
                             "telemetry-dump", "telemetry-send"),
                    help="check (default) | settings | prune | prune-unstable | "
                         "normalize-names | tag | agents | export | "
                         "telemetry-dump | telemetry-send")
    sp.add_argument("args", metavar="ARG", nargs="*",
                    help="KEY=VALUE для settings, MODEL TAG для tag, "
                         "TARGET для export")
    sp.add_argument("--backups", dest="prune_backups", nargs="?", const=30,
                    type=int, default=_S, metavar="DAYS",
                    help="удалить бэкапы старше N дней (default: 30)")
    sp.add_argument("--metrics", dest="prune_metrics", nargs="?", const=90,
                    type=int, default=_S, metavar="DAYS",
                    help="удалить метрики старше N дней (default: 90)")
    sp.add_argument("--dead-only", action="store_true", default=_S,
                    help="prune-unstable: прятать только dead, unstable оставить")
    sp.add_argument("--path", dest="export_path", default=_S, metavar="PATH",
                    help="куда записать фрагмент конфига (default: stdout)")
    sp.add_argument("--model", dest="export_model", default=_S, metavar="MODEL",
                    help="основная модель для экспорта")
    sp.add_argument("--api-key", default=_S, metavar="KEY",
                    help="ключ для фрагмента; требует --path, чтобы ключ "
                         "не попал в консоль (default: плейсхолдер)")
    _legacy(sp)

    # --- пробы и замеры ---------------------------------------------------
    sp = cmd("test", "проверить порцию моделей (бюджет + ротация)")
    sp.add_argument("--probe-budget", nargs="?", const=guard.DEFAULT_BUDGET,
                    type=int, default=_S, metavar="N",
                    help="сколько моделей проверить (default: %(const)s)")
    sp.add_argument("--probe-reset", action="store_true", default=_S,
                    help="снять паузу cooldown перед прогоном")
    sp.add_argument("--model", dest="probe_model", default=_S, metavar="MODEL",
                    help="проверить только эту модель")
    sp.add_argument("--webhook", default=_S, metavar="URL",
                    help="отправить сводку в вебхук")
    _legacy(sp)

    sp = cmd("probe", "проверить одну модель (с учётом cooldown)")
    sp.add_argument("model", metavar="MODEL", help="имя модели из каталога")
    sp.add_argument("--probe-reset", action="store_true", default=_S,
                    help="забыть cooldown и проверить сейчас")
    _legacy(sp)

    sp = cmd("bench", "бенчмарк: задачи, A/B-сравнение, скорость")
    sp.add_argument("model", metavar="MODEL", help="основная модель")
    sp.add_argument("other", metavar="OTHER", nargs="?",
                    help="вторая модель для A/B-сравнения")
    sp.add_argument("--speed", dest="speed_only", action="store_true",
                    default=_S, help="только tokens/s, без задач")
    _legacy(sp)

    # --- метрики ----------------------------------------------------------
    sp = cmd("stats", "метрики: сводка, топ, история, аномалии")
    sp.add_argument("view", metavar="ВИД", nargs="?",
                    choices=("summary", "top", "history", "trend", "lifetime",
                             "anomalies", "owners", "info", "search", "filter"),
                    help="summary (default) | top | history | trend | lifetime | "
                         "anomalies | owners | info | search | filter")
    sp.add_argument("value", metavar="ARG", nargs="?",
                    help="модель для history/trend/info, тег для filter, "
                         "запрос для search, N для top")
    sp.add_argument("--sort", choices=["ttft", "tps", "rate", "combined"],
                    default=_S, help="порядок для top")
    sp.add_argument("--json", nargs="?", const="", type=str, default=_S,
                    metavar="PATH", help="выгрузить метрики в JSON")
    sp.add_argument("--html", dest="export_html", nargs="?", const="",
                    type=str, default=_S, metavar="PATH",
                    help="выгрузить HTML-отчёт")
    sp.add_argument("--csv", dest="export_csv", nargs="?", const="",
                    type=str, default=_S, metavar="PATH", help="выгрузить CSV")
    sp.add_argument("--webhook", default=_S, metavar="URL",
                    help="отправить сводку в вебхук")
    _legacy(sp)

    # --- дашборд ----------------------------------------------------------
    sp = cmd("serve", "веб-дашборд")
    sp.add_argument("action", metavar="ACTION", nargs="?",
                    choices=("start", "stop", "status"),
                    help="start (default) | stop | status")
    sp.add_argument("--stop", dest="serve_action", action="store_const",
                    const="stop", default=_S, help="остановить запущенный дашборд")
    sp.add_argument("--status", dest="serve_action", action="store_const",
                    const="status", default=_S, help="работает ли дашборд и где")
    sp.add_argument("--host", dest="serve_host", default=_S, metavar="HOST",
                    help="адрес (default: 127.0.0.1)")
    sp.add_argument("--port", dest="serve_port", type=int, default=_S,
                    metavar="PORT", help="порт (default: 9090)")
    _legacy(sp)

    # --- фоновый агент ----------------------------------------------------
    sp = cmd("agent", "фоновый агент: статус, цикл, лог, автозапуск")
    sp.add_argument("action", metavar="ACTION", nargs="?",
                    choices=("status", "cycle", "run", "watch", "log",
                             "install", "remove"),
                    help="status (default) | cycle | run | watch | log | "
                         "install | remove")
    sp.add_argument("count", metavar="N", nargs="?", type=int,
                    help="строк для action=log (как --lines)")
    sp.add_argument("--every", type=int, default=_S, metavar="SEC",
                    help="интервал цикла в секундах (default: 300)")
    sp.add_argument("--probe-budget", nargs="?", const=guard.DEFAULT_BUDGET,
                    type=int, default=_S, metavar="N",
                    help="моделей на цикл для install/run")
    sp.add_argument("--interval", dest="watch_interval", type=int, default=_S,
                    metavar="SEC", help="интервал watch (default: 300)")
    sp.add_argument("--runs", dest="watch_runs", type=int, default=_S,
                    metavar="N", help="циклов watch (0 - бесконечно)")
    sp.add_argument("--lines", dest="agent_log", nargs="?", const=20,
                    type=int, default=_S, metavar="N",
                    help="строк agent.log для action=log (default: 20)")
    _legacy(sp)

    # --- установка и диагностика -----------------------------------------
    sp = cmd("setup", "первая настройка: ключ + конфиги агентов")
    sp.add_argument("--agent", action="append", dest="agents",
                    choices=tuple(agents.targets()) + ("all",), default=_S,
                    metavar="TARGET", help="настроить только этих агентов "
                                           "(можно повторить)")
    sp.add_argument("--dry-run", action="store_true", default=_S,
                    help="показать план, ничего не записывая")
    _legacy(sp)

    sp = cmd("doctor", "проверить ключ, каталог и конфиги агентов")
    _legacy(sp)

    sp = cmd("update", "обновить standalone-бинарник")
    sp.add_argument("--check", dest="check_only", action="store_true",
                    default=_S, help="только сказать, есть ли новая версия")
    _legacy(sp)

    sp = cmd("uninstall", "удалить rb-tui: кеш, ключ и бинарник (если можно)")
    sp.add_argument("--restore-config", action="store_true", default=_S,
                    help="вернуть конфиг OpenCode из бэкапа")
    sp.add_argument("--keep-cache", action="store_true", default=_S,
                    help="не трогать метрики и ключ")
    sp.add_argument("--dry-run", action="store_true", default=_S,
                    help="показать, что будет удалено")
    _legacy(sp)

    sp = cmd("debug", "журналы отладки: показать, очистить, проверить уведомления")
    sp.add_argument("count", metavar="N", nargs="?", type=int, const=40, help="сколько записей показать (default: 40)")
    sp.add_argument("--clear", dest="debug_clear", action="store_true",
                    default=_S, help="очистить журналы")
    sp.add_argument("--notify", dest="test_notify", action="store_true",
                    default=_S, help="проверить desktop-уведомления")
    sp.add_argument("--report", dest="report_bug", nargs="?", const="",
                    type=str, default=_S, metavar="FILE",
                    help="открыть Issue с отчётом о падении")
    _legacy(sp)

    sp = cmd("diag", "собрать диагностику для отчёта об ошибке")
    _legacy(sp)

    sp = cmd("version", "показать версию")
    _legacy(sp)

    _legacy(parser)
    return parser


def _normalize(args):
    """Команда -> плоские атрибуты, которые читает main().

    main() остался на старых атрибутах: так разбор меняет только справку,
    а не поведение команд.
    """
    cmd = getattr(args, "command", None)
    if not cmd:
        return args

    if cmd in ("sync", "report", "test", "doctor", "setup", "uninstall",
               "diag", "models"):
        setattr(args, cmd, True)

    elif cmd == "probe":
        args.probe_model = args.model

    elif cmd == "bench":
        if args.speed_only:
            args.speed = args.model
        elif args.other:
            args.compare = [args.model, args.other]
        else:
            args.bench = args.model

    elif cmd == "stats":
        # Экспорт сам по себе остаётся экспортом: сводка не должна
        # перехватывать вывод раньше `--json`.
        quiet = ("json", "export_html", "export_csv", "webhook")
        view = args.view or (None if any(_is_active(getattr(args, name))
                                         for name in quiet) else "summary")
        if view == "summary":
            args.stats = True
        elif view == "top":
            try:
                args.top = int(args.value) if args.value else 10
            except (TypeError, ValueError):
                args.top = None
        elif view == "owners":
            args.group_by_owner = True
        elif view == "search":
            args.fuzzy = args.value
        elif view in ("history", "trend", "info", "filter"):
            setattr(args, view, args.value)
        elif view == "lifetime":
            args.lifetime = True
        elif view == "anomalies":
            args.anomalies = True

    elif cmd == "serve":
        args.serve = True
        if not args.serve_action:
            args.serve_action = args.action or "start"

    elif cmd == "agent":
        action = args.action or "status"
        if action == "status":
            args.schedule = "status"
        elif action == "cycle":
            args.daemon, args.once = True, True
        elif action == "run":
            args.daemon = True
        elif action == "watch":
            args.watch = True
        elif action == "log":
            if args.agent_log is None:
                args.agent_log = args.count if args.count is not None else 20
        elif action in ("install", "remove"):
            args.schedule = action

    elif cmd == "config":
        action = args.action or "check"
        if action == "check":
            args.config_check = True
        elif action == "settings":
            if args.settings is None:
                args.settings = list(args.args)
        elif action == "prune":
            if args.prune_backups is None and args.prune_metrics is None:
                args.prune_backups, args.prune_metrics = 30, 90
        elif action == "prune-unstable":
            args.prune_unstable = True
        elif action == "normalize-names":
            args.normalize_names = True
        elif action == "tag":
            args.tag = list(args.args)
        elif action == "agents":
            args.list_agents = True
        elif action == "telemetry-dump":
            args.telemetry_dump = True
        elif action == "telemetry-send":
            args.telemetry_send = True
        elif action == "export":
            args.export_agent = args.args[0] if args.args else "all"

    elif cmd == "update":
        if args.check_only:
            args.update_check = True
        else:
            args.update = True

    elif cmd == "debug":
        if not (args.debug_clear or args.test_notify
                or args.report_bug is not None):
            args.debug_log = args.count or 40

    elif cmd == "version":
        args.version = True

    return args


# Действия, которые нельзя совмещать: раньше лишний флаг молча игнорировался.
_ACTIONS = (
    ("version", "--version"),
    ("diag", "--diag"),
    ("report_bug", "--report-bug"),
    ("update_check", "--update-check"),
    ("update", "--update"),
    ("probe_reset", "--probe-reset"),
    ("prune_backups", "--prune-backups"),
    ("prune_metrics", "--prune-metrics"),
    ("test_notify", "--test-notify"),
    ("debug_log", "--debug-log"),
    ("debug_clear", "--debug-clear"),
    ("agent_log", "agent log"),
    ("settings", "--settings"),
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
    """Старые глаголы в новую форму: `rb-tui top 5` -> `rb-tui stats top 5`."""
    if not argv:
        return argv
    head = argv[0].lower()
    if head in _LEGACY_COMMANDS:
        return _LEGACY_COMMANDS[head] + argv[1:]
    return argv


def _is_active(value):
    return value is not None and value is not False


def _validate_command(parser, args, cmd):
    """Опции команды, которые повисли бы без действия.

    Подпарсер сам не знает, что `--sort` нужен только виду top, а `--lines`
    только действию log. Здесь именно эти пары и проверяются.
    """
    action = getattr(args, "action", None)
    view = getattr(args, "view", None)

    if cmd == "stats" and args.sort is not None and view != "top":
        parser.error("--sort нужен для top: rb-tui stats top 5 --sort tps")
    if cmd == "stats":
        if view == "top" and args.value is not None and args.top is None:
            parser.error("stats top: N должно быть целым числом")
        if view in ("search", "history", "trend", "info", "filter") \
                and not args.value:
            parser.error(f"stats {view}: нужен аргумент")

    if cmd == "agent":
        if args.every is not None and action not in ("run", "install", "cycle"):
            parser.error("--every работает с `rb-tui agent run|install|cycle`")
        if args.probe_budget is not None and action not in (
                "run", "install", "cycle"):
            parser.error("--probe-budget работает с `rb-tui agent "
                         "run|install|cycle`")
        if (args.watch_interval is not None or args.watch_runs is not None) \
                and action != "watch":
            parser.error("--interval и --runs работают с `rb-tui agent watch`")
        if args.agent_log is not None and action != "log":
            parser.error("--lines работает с `rb-tui agent log`")
        if args.count is not None and action != "log":
            parser.error("число строк работает с `rb-tui agent log [N]`")

    if cmd == "config":
        if (args.prune_backups is not None or args.prune_metrics is not None) \
                and action != "prune":
            parser.error("--backups и --metrics работают с `rb-tui config prune`")
        if args.dead_only and action != "prune-unstable":
            parser.error("--dead-only работает с `rb-tui config prune-unstable`")
        if args.dry_run and action != "prune-unstable":
            parser.error("--dry-run работает с `rb-tui config prune-unstable`")
        if args.yes and action != "prune-unstable":
            parser.error("--yes работает с `rb-tui config prune-unstable`")
        if (args.export_path is not None or args.export_model is not None
                or args.api_key is not None) and action != "export":
            parser.error("--path, --model и --api-key работают с `rb-tui "
                         "config export`")
        if action == "tag":
            if len(args.args or ()) != 2:
                parser.error("нужны MODEL и TAG: rb-tui config tag gpt-5 work")
        elif args.args and action in ("check", "prune", "prune-unstable",
                                      "normalize-names", "agents",
                                      "telemetry-dump", "telemetry-send"):
            parser.error(f"лишние аргументы для `rb-tui config {action}`")

    if cmd == "bench" and args.speed_only and args.other:
        parser.error("--speed измеряет одну модель: rb-tui bench MODEL --speed")

    if cmd == "debug" and args.count is not None and (
            args.debug_clear or args.test_notify
            or args.report_bug is not None):
        parser.error("число строк имеет смысл только в `rb-tui debug [N]`")


def _validate_args(parser, args):
    """Не дать флагам молча игнорироваться.

    Раньше `--sync --report` показывал только синк, а `--probe-budget` без
    прогона не делал ничего. Теперь это ошибка с подсказкой.

    С командой (`rb-tui stats top --sort tps`) набор опций уже задан
    подпарсером, поэтому проверяются только смысловые пары внутри команды.
    Плоские флаги проверяются как раньше: они могут противоречить друг другу.
    """
    cmd = getattr(args, "command", None)
    if cmd:
        _validate_command(parser, args, cmd)
        return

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

    # Телеметрия по согласию: событие о запуске и фоновая отправка очереди.
    # Ни ключа, ни адреса шлюза, ни путей к файлам здесь нет.
    from rb_tui import telemetry

    telemetry.record("cli", command=args.command or ("interactive" if not argv
                                                     else "legacy"),
                     no_telemetry=args.no_telemetry)
    telemetry.flush_async(no_telemetry=args.no_telemetry)
    if telemetry.notice_once():
        try:
            tty = sys.stderr.isatty()
        except (AttributeError, ValueError):
            tty = False
        if tty:
            print(dim("  " + telemetry.notice_text()), file=sys.stderr)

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
            print(dim("  обновить: rb-tui update"))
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

    if args.agent_log:
        from rb_tui import agent
        lines = agent.tail(max(1, args.agent_log))
        print(f"  {agent.AGENT_LOG}")
        if lines:
            print()
            for line in lines:
                print("  " + line.rstrip("\n"))
        else:
            print(dim("  агент ещё ничего не писал: запусти `rb-tui agent "
                      "install` или `rb-tui agent cycle`"))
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

    if args.telemetry_dump:
        print(telemetry.dump_text())
        return

    if args.telemetry_send:
        sent, msg = telemetry.flush(timeout=10)
        print(g(f"  {msg}") if sent else dim(f"  {msg}"))
        if not sent and telemetry.endpoint():
            sys.exit(1)
        return

    if args.prune_unstable:
        _settings, cfg_models = _optional_config()
        if not cfg_models:
            fail("  в конфиге нет моделей: прятать нечего "
                 "(rb-tui config check)")
        ok, _hidden = commands.hide_weak_models(
            cfg_models, include_unstable=not args.dead_only,
            yes=args.yes, dry_run=args.dry_run,
        )
        if not ok:
            sys.exit(1)
        return

    if args.normalize_names:
        ok, msg = normalize_names()
        print(g(f"  {msg}") if ok else r(f"  {msg}"))
        if not ok:
            sys.exit(1)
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
        if args.schedule == "status" and status_page.enabled():
            print(dim(f"  {status_page.status_line()}"))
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

    if getattr(args, "models", False):
        settings, _cfg_models = _optional_config()
        base, key = _base_and_key(settings)
        live, _owned, err, _meta, _details = catalog.fetch(
            args.source, base, key, args.ide_cache,
        )
        if live is None:
            fail(f"  каталог недоступен: {err}")
        report = None
        if status_page.enabled():
            try:
                report = status_page.refresh_if_due(
                    known_models=live, force=bool(getattr(args, "models_json", False)),
                )
            except Exception as exc:  # noqa: BLE001 - каталог важнее статуса
                debug.warn("cli", "статус шлюза не обновлён",
                           error=f"{type(exc).__name__}: {exc}")
        live_report = report if report is not None and report.ok else None
        primary, small = picker.choose(live, live_report)
        show_all = bool(getattr(args, "models_all", False))
        rows = picker.rank(live, live_report, include_down=show_all)
        if getattr(args, "models_json", False):
            payload = {
                "count": len(live),
                "primary": primary,
                "small_model": small,
                "status": report.to_dict() if report is not None else None,
                "models": [row.to_dict() for row in rows],
            }
            print(json.dumps(payload, ensure_ascii=False, indent=2))
            return
        print(bold("  МОДЕЛИ REFORMBOSS"))
        print(dim(f"  каталог: {len(live)} моделей   "
                  f"{status_page.status_line(report) if report else 'статус: нет данных'}"))
        print()
        limit = getattr(args, "limit", None)
        limit = limit if limit and limit > 0 else 20
        for line in picker.explain(live, live_report, limit=limit,
                                   include_down=show_all):
            print("  " + line)
        if not show_all and len(rows) < len(live):
            print(dim(f"  скрыто недоступных: {len(live) - len(rows)} "
                      f"(показать: rb-tui models --all)"))
        print()
        if primary:
            print(f"  {g('выбор')}  model: reformboss/{primary}")
        if small:
            print(f"  {dim('малая')}  small_model: reformboss/{small}")
        if report is None or not report.ok:
            print(dim("  статус недоступен: выбор без uptime и скорости, "
                      "только по семейству"))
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

        # С ключом пишем только в файл: консоль и логи не должны видеть
        # секрет (см. py/clear-text-logging-sensitive-data).
        if args.api_key and not args.export_path:
            fail("  --api-key требует --path: конфиг с ключом "
                 "в консоль не печатаю")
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
            # Печатаем путь, а не результат: с --api-key там был бы ключ.
            print(f"  экспорт: {args.export_path}")
        else:
            print(out, end="" if out.endswith("\n") else "\n")
        return

    # Дашборд останавливаем и смотрим без конфига: это про процесс, не про модели.
    if args.serve and args.serve_action in ("stop", "status"):
        if args.serve_action == "stop":
            ok, message = stop_serve(args.serve_host, args.serve_port)
            print((g if ok else y)("  " + message))
            if not ok:
                sys.exit(1)
            return
        info = serve_status(args.serve_host, args.serve_port)
        if info["running"]:
            mins, secs = divmod(info["uptime"] or 0, 60)
            print(g(f"  дашборд работает: {info['url']} (pid {info['pid']}, "
                    f"{mins}м {secs}с)"))
        else:
            print(y(f"  дашборд не работает: {info['url']} свободен"))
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
        serve(host=args.serve_host or DEFAULT_HOST,
              port=args.serve_port or DEFAULT_PORT)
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
        if status == "SKIP":
            print(y(f"  {mid}: rate limit, модель пропущена; метрика не записана"))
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
            notify_changes(new)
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

        hidden, _hmsg = hide_failed(results, new)
        if hidden:
            print(y(f"  скрыто сбойных новых моделей: {hidden}"))

        notify_changes(new, metrics)
        auto_cleanup()
        log_auto(f"sync: тест {ok_count}/{len(results)} живых")
        return

    if args.report or args.test or not utils.INTERACTIVE:
        try:
            status_page.refresh_if_due(
                known_models=list(dict.fromkeys(live + cfg_models)),
            )
        except Exception as exc:  # noqa: BLE001 - отчёт важнее статуса
            debug.warn("cli", "статус шлюза не обновлён",
                       error=f"{type(exc).__name__}: {exc}")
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
