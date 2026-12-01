"""Удаление rb-tui: кеш, сохранённый ключ и, если можно, сам бинарник.

`rb-tui --uninstall` чистит только то, что принадлежит rb-tui: каталог кеша
(метрики, ключ, теги, состояние каталога, фрагменты агентов, логи падений).
Чужие конфиги не трогаются, если явно не задан `--restore-config`: тогда
восстанавливается последний бэкап конфига OpenCode, снятый перед `--setup`.
"""

import os
import shutil
import subprocess
import sys

from rb_tui import utils
from rb_tui.utils import dim, g, r, y

# `bin` - каталог бинарника из install.ps1; его удаляет сам установщик.
CACHE_SAFE_KEEP = {"bin"}


def cache_targets(cache=None):
    """Файлы и каталоги кеша, которые можно удалить без риска."""
    cache = utils.CACHE if cache is None else cache
    try:
        names = sorted(os.listdir(cache))
    except OSError:
        return []
    return [
        os.path.join(cache, name)
        for name in names
        if name not in CACHE_SAFE_KEEP and not name.startswith(".tmp-")
    ]


def config_backups(config_path):
    """Бэкапы `<конфиг>.bak-*`, от самого свежего к старому."""
    directory = os.path.dirname(config_path) or "."
    prefix = os.path.basename(config_path) + ".bak-"
    try:
        names = [n for n in os.listdir(directory) if n.startswith(prefix)]
    except OSError:
        return []
    return [os.path.join(directory, n) for n in sorted(names, reverse=True)]


def restore_config(config_path, dry_run=False):
    """Вернуть конфиг из последнего бэкапа. Возвращает `(ok, сообщение)`."""
    backups = config_backups(config_path)
    if not backups:
        return False, f"бэкапов для {config_path} нет"
    newest = backups[0]
    if dry_run:
        return True, f"восстановил бы {config_path} из {os.path.basename(newest)}"
    shutil.copy2(newest, config_path)
    return True, f"{config_path} восстановлен из {os.path.basename(newest)}"


def _remove_path(path):
    try:
        if os.path.isdir(path) and not os.path.islink(path):
            shutil.rmtree(path)
        else:
            os.unlink(path)
        return True
    except OSError:
        return False


def self_path():
    """Путь запущенного бинарника, если rb-tui собран как standalone."""
    if not getattr(sys, "frozen", False):
        return None
    name = os.path.basename(sys.executable).lower()
    if name.startswith("rb-tui"):
        return sys.executable
    return None


def _schedule_self_remove(path, dry_run=False):
    """Отложить удаление запущенного exe: Windows не даёт удалить его сразу."""
    if dry_run:
        return True
    directory = os.path.dirname(path)
    script = (
        f'timeout /t 2 /nobreak >nul & del /f /q "{path}" '
        f'& rmdir /q "{directory}" 2>nul'
    )
    try:
        subprocess.Popen(
            ["cmd", "/c", script],
            creationflags=getattr(subprocess, "DETACHED_PROCESS", 0)
            | getattr(subprocess, "CREATE_NEW_PROCESS_GROUP", 0),
            close_fds=True,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        return True
    except OSError:
        return False


def _confirm(question, yes, out):
    if yes:
        return True
    if not sys.stdin.isatty():
        print(dim("  без --yes в неинтерактивном режиме ничего не удаляю"), file=out)
        return False
    print(f"  {y(question)} [y/N] ", end="", file=out, flush=True)
    try:
        return input().strip().lower() in ("y", "yes", "д", "да")
    except (EOFError, KeyboardInterrupt):
        return False


def run(restore=False, keep_cache=False, dry_run=False, yes=False,
        config_path=None, out=None):
    """Удалить rb-tui. Возвращает `(строки вывода, код возврата)`."""
    out = sys.stdout if out is None else out
    lines = []

    def say(line=""):
        print(line, file=out)
        lines.append(line)

    say()
    say(f"  удаление rb-tui {dim('v' + _version())}")
    say()

    config_path = utils.get_config() if config_path is None else config_path

    if restore:
        ok, message = restore_config(config_path, dry_run=dry_run)
        say(f"  {g('OK') if ok else r('!!')}  {message}")

    targets = [] if keep_cache else cache_targets()
    if targets:
        say(f"  {dim('кеш:')} {len(targets)} объектов в {utils.CACHE}")
        for path in targets:
            say(dim(f"    {path}"))
    else:
        say(dim(f"  кеш пуст или пропущен: {utils.CACHE}"))

    binary = self_path()
    if binary:
        say(f"  {dim('бинарник:')} {binary}")

    if dry_run:
        say()
        say(dim("  --dry-run: ничего не удалено"))
        return lines, 0

    if not _confirm("удалить перечисленное?", yes, out):
        say()
        say(dim("  отменено, ничего не удалено"))
        return lines, 0

    removed, failed = 0, []
    for path in targets:
        if _remove_path(path):
            removed += 1
        else:
            failed.append(path)

    say()
    say(f"  {g('OK')}  удалено объектов: {removed}")
    if failed:
        say(r(f"  !!  не удалось удалить: {len(failed)}"))
        for path in failed:
            say(dim(f"      {path}"))

    if binary:
        if _schedule_self_remove(binary):
            say(dim(f"  бинарник {binary} будет удалён через секунду"))
        else:
            say(y(f"  удали бинарник вручную: {binary}"))
            say(dim("  или запусти uninstall.ps1 / uninstall.sh"))
    else:
        say(dim("  rb-tui запущен из исходников: сам себя не удаляет"))

    if restore:
        say(dim("  бэкапы конфига оставлены рядом с файлом: *.bak-*"))
    say()
    say(dim("  если бинарник пропал из PATH не сразу - перезапусти терминал"))
    return lines, 0


def _version():
    try:
        from rb_tui import __version__
        return __version__
    except Exception:
        return "?"