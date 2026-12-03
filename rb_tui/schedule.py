"""Планировщик регулярного `rb-tui --sync` после входа в систему.

Сам по себе автосинк не запускается: `auto_sync()` вызывается только из
`--sync`. На Linux это обычно прикрывают cron или systemd-таймером, а на
Windows никто не мешает забыть, поэтому здесь есть единая команда установки
для всех трёх ОС.
"""

import os
import shlex
import shutil
import subprocess
import sys

from rb_tui.utils import CACHE

TASK_NAME = "rb-tui-sync"
SYSTEMD_UNIT = "rb-tui-sync"
LAUNCHD_LABEL = "com.rb-tui.sync"
DEFAULT_EVERY_HOURS = 6
SCHEDULE_LOG = os.path.join(CACHE, "schedule.log")

_SYNC_ARGS = ("--sync", "--probe-budget", "0")


def sync_command():
    """Команда, которую будет запускать планировщик.

    В frozen-сборке это сам бинарник, иначе - установленный `rb-tui` или
    `python -m rb_tui`. Пробы выключены: задача только сверяет каталог.
    """
    if getattr(sys, "frozen", False):
        return [sys.executable, *_SYNC_ARGS]
    exe = shutil.which("rb-tui")
    if exe:
        return [exe, *_SYNC_ARGS]
    return [sys.executable, "-m", "rb_tui", *_SYNC_ARGS]


# ── Windows: автозапуск при входе (HKCU Run, без прав администратора) ──

WINDOWS_RUN_KEY = r"Software\Microsoft\Windows\CurrentVersion\Run"


def windows_run_value(cmd=None):
    """Командная строка для ключа Run."""
    return subprocess.list2cmdline(cmd if cmd is not None else sync_command())


def _registry_set(value):
    import winreg

    with winreg.CreateKey(winreg.HKEY_CURRENT_USER, WINDOWS_RUN_KEY) as key:
        winreg.SetValueEx(key, TASK_NAME, 0, winreg.REG_SZ, value)


def _registry_get():
    import winreg

    try:
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, WINDOWS_RUN_KEY) as key:
            value, _kind = winreg.QueryValueEx(key, TASK_NAME)
            return str(value)
    except OSError:
        return None


def _registry_delete():
    import winreg

    try:
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, WINDOWS_RUN_KEY, 0,
                            winreg.KEY_SET_VALUE) as key:
            winreg.DeleteValue(key, TASK_NAME)
            return True
    except OSError:
        return False


# ── Linux: systemd user timer ──

def systemd_dir():
    base = os.environ.get("XDG_CONFIG_HOME") or os.path.join(
        os.path.expanduser("~"), ".config")
    return os.path.join(base, "systemd", "user")


def systemd_service_text(cmd):
    return (
        "[Unit]\n"
        "Description=rb-tui catalog sync\n\n"
        "[Service]\n"
        "Type=oneshot\n"
        f"ExecStart={shlex.join(cmd)}\n"
    )


def systemd_timer_text(every_hours=DEFAULT_EVERY_HOURS):
    return (
        "[Unit]\n"
        "Description=rb-tui catalog sync timer\n\n"
        "[Timer]\n"
        "OnStartupSec=2min\n"
        f"OnUnitActiveSec={every_hours}h\n"
        "Persistent=true\n\n"
        "[Install]\n"
        "WantedBy=timers.target\n"
    )


# ── macOS: launchd ──

def _xml_escape(text):
    return (str(text).replace("&", "&amp;").replace("<", "&lt;")
            .replace(">", "&gt;").replace('"', "&quot;"))


def launchd_plist_text(cmd, every_hours=DEFAULT_EVERY_HOURS):
    args = "".join(f"        <string>{_xml_escape(a)}</string>\n" for a in cmd)
    return (
        '<?xml version="1.0" encoding="UTF-8"?>\n'
        '<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" '
        '"http://www.apple.com/DTDs/PropertyList-1.0.dtd">\n'
        '<plist version="1.0">\n'
        "<dict>\n"
        f"    <key>Label</key><string>{LAUNCHD_LABEL}</string>\n"
        "    <key>ProgramArguments</key>\n"
        "    <array>\n"
        f"{args}"
        "    </array>\n"
        "    <key>RunAtLoad</key><true/>\n"
        f"    <key>StartInterval</key><integer>{every_hours * 3600}</integer>\n"
        f"    <key>StandardOutPath</key><string>{_xml_escape(SCHEDULE_LOG)}</string>\n"
        f"    <key>StandardErrorPath</key><string>{_xml_escape(SCHEDULE_LOG)}</string>\n"
        "</dict>\n"
        "</plist>\n"
    )


def launchd_plist_path():
    return os.path.join(os.path.expanduser("~"), "Library", "LaunchAgents",
                        f"{LAUNCHD_LABEL}.plist")


# ── запуск внешних команд ──

def _run(argv, timeout=30):
    try:
        p = subprocess.run(argv, capture_output=True, timeout=timeout)
    except Exception as e:
        return False, str(e)
    out = ((p.stdout or b"") + (p.stderr or b"")).decode("utf-8", "replace").strip()
    return p.returncode == 0, out


def _write(path, text):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8", newline="\n") as f:
        f.write(text)


# ── публичное API ──

def install(every_hours=DEFAULT_EVERY_HOURS, system=None):
    """Поставить регулярный автосинк. Возвращает (успех, сообщение)."""
    system = (system or sys.platform).lower()
    hours = max(1, int(every_hours or DEFAULT_EVERY_HOURS))
    cmd = sync_command()

    if system.startswith("win"):
        try:
            _registry_set(windows_run_value(cmd))
        except OSError as e:
            return False, f"не записал автозапуск: {e}"
        return True, (f"автозапуск при входе добавлен: "
                      f"{subprocess.list2cmdline(cmd)}")

    if system == "darwin":
        path = launchd_plist_path()
        try:
            _write(path, launchd_plist_text(cmd, hours))
        except OSError as e:
            return False, f"не записал {path}: {e}"
        _run(["launchctl", "unload", path])
        ok, out = _run(["launchctl", "load", "-w", path])
        return (True, f"launchd-агент установлен: {path}") if ok else (
            False, f"launchctl: {out}")

    # Linux: systemd user timer, иначе cron.
    unit_dir = systemd_dir()
    service = os.path.join(unit_dir, f"{SYSTEMD_UNIT}.service")
    timer = os.path.join(unit_dir, f"{SYSTEMD_UNIT}.timer")
    if shutil.which("systemctl"):
        try:
            _write(service, systemd_service_text(cmd))
            _write(timer, systemd_timer_text(hours))
        except OSError as e:
            return False, f"не записал unit-файлы: {e}"
        _run(["systemctl", "--user", "daemon-reload"])
        ok, out = _run(["systemctl", "--user", "enable", "--now",
                        f"{SYSTEMD_UNIT}.timer"])
        if ok:
            return True, (f"systemd-таймер {SYSTEMD_UNIT}.timer включён "
                          f"(каждые {hours} ч и при старте)")
        return False, f"systemctl: {out}"

    cron = shutil.which("crontab")
    if not cron:
        return False, "нет ни systemctl, ни crontab: поставь задачу вручную"
    line = f"@reboot {shlex.join(cmd)} >>{shlex.quote(SCHEDULE_LOG)} 2>&1"
    ok, current = _run([cron, "-l"])
    lines = [ln for ln in current.splitlines() if SYSTEMD_UNIT not in ln]
    lines.append(line)
    p = subprocess.run([cron, "-"], input=("\n".join(lines) + "\n").encode(),
                       capture_output=True)
    if p.returncode == 0:
        return True, "cron: строка @reboot добавлена"
    return False, (p.stderr or b"").decode("utf-8", "replace").strip()


def uninstall(system=None):
    """Убрать задачу автосинка. Возвращает (успех, сообщение)."""
    system = (system or sys.platform).lower()

    if system.startswith("win"):
        return ((True, "автозапуск при входе удалён") if _registry_delete()
                else (True, "автозапуск не был установлен"))

    if system == "darwin":
        path = launchd_plist_path()
        _run(["launchctl", "unload", path])
        try:
            os.remove(path)
        except FileNotFoundError:
            return True, "launchd-агент не был установлен"
        except OSError as e:
            return False, f"не удалил {path}: {e}"
        return True, f"launchd-агент удалён: {path}"

    unit_dir = systemd_dir()
    service = os.path.join(unit_dir, f"{SYSTEMD_UNIT}.service")
    timer = os.path.join(unit_dir, f"{SYSTEMD_UNIT}.timer")
    removed = False
    if shutil.which("systemctl"):
        _run(["systemctl", "--user", "disable", "--now",
              f"{SYSTEMD_UNIT}.timer"])
    for path in (service, timer):
        try:
            os.remove(path)
            removed = True
        except FileNotFoundError:
            pass
        except OSError as e:
            return False, f"не удалил {path}: {e}"
    if shutil.which("systemctl"):
        _run(["systemctl", "--user", "daemon-reload"])
    if removed:
        return True, "systemd-таймер удалён"
    cron = shutil.which("crontab")
    if cron:
        ok, current = _run([cron, "-l"])
        lines = [ln for ln in current.splitlines() if SYSTEMD_UNIT not in ln]
        subprocess.run([cron, "-"], input=("\n".join(lines) + "\n").encode(),
                       capture_output=True)
        return True, "cron: строка @reboot удалена"
    return True, "задача не была установлена"


def status(system=None):
    """Проверить, стоит ли задача. Возвращает (установлено, сообщение)."""
    system = (system or sys.platform).lower()

    if system.startswith("win"):
        value = _registry_get()
        return ((True, f"автозапуск при входе: {value}") if value
                else (False, "автозапуск не установлен"))

    if system == "darwin":
        path = launchd_plist_path()
        if os.path.exists(path):
            return True, f"launchd-агент установлен: {path}"
        return False, "launchd-агент не установлен"

    timer = os.path.join(systemd_dir(), f"{SYSTEMD_UNIT}.timer")
    if os.path.exists(timer):
        return True, f"systemd-таймер установлен: {timer}"
    cron = shutil.which("crontab")
    if cron:
        ok, current = _run([cron, "-l"])
        if any(SYSTEMD_UNIT in ln for ln in current.splitlines()):
            return True, "cron: строка @reboot установлена"
    return False, "задача не установлена"
