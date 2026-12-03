"""python -m rb_tui"""

from rb_tui import crash, debug

# Ставим перехват до импорта CLI: иначе ошибка при импорте останется без отчёта.
# Сначала журнал, потом отчёт: так падение попадает в CACHE/debug ровно один
# раз, а не дважды (оба перехватчика пишут в один и тот же журнал).
debug.install()
crash.install()

from rb_tui.cli import main  # noqa: E402

main()
