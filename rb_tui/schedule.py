import os
import shlex
import shutil
import subprocess
import sys
import time
from datetime import datetime

from rb_tui import debug
from rb_tui.utils import CACHE

TASK_NAME = "rb-tui-agent"
SYSTEMD_UNIT = "rb-tui-agent"
LAUNCHD_LABEL = "com.rb-tui.agent"
DEFAULT_EVERY = 300
DEFAULT_PROBE = 1
AGENT_LOG = os.path.join(CACHE, "agent.log")
WINDOWS_LAUNCHER = os.path.join(CACHE, "agent.vbs")
WINDOWS_RUN_KEY = r"Software\Microsoft\Windows\CurrentVersion\Run"


def human_every(seconds):
    seconds = int(seconds)
    if seconds % 3600 == 0 and seconds >= 3600:
        return f"{seconds // 3600} ч"
    if seconds % 60 == 0 and seconds >= 60:
        return f"{seconds // 60} мин"
    return f"{seconds} с"


def installed_binary():
    """Постоянный путь установленного `rb-tui`, если он есть.

    Автозапуск не должен зависеть от интерпретатора: uv и обычный Python
    переезжают при обновлении, и VBScript молча перестаёт запускаться.
    """
    name = "rb-tui.exe" if os.name == "nt" else "rb-tui"
    local = os.path.join(CACHE, "bin", name)
    if os.path.isfile(local):
        return local
    return shutil.which("rb-tui")


def agent_command(every=DEFAULT_EVERY, probe=DEFAULT_PROBE):
    """Команда фонового агента для текущей установки.

    В frozen-сборке это сам бинарник. Иначе - установленный `rb-tui`, чтобы
    автозапуск не зависел от версии Python и рабочего каталога. Запуск из
    исходников остаётся последним вариантом для разработки.
    """
    args = ["agent", "run", "--every", str(int(every)),
            "--probe-budget", str(int(probe))]
    if getattr(sys, "frozen", False):
        return [sys.executable, *args]
    installed = installed_binary()
    if installed:
        return [installed, *args]
    return [sys.executable, "-m", "rb_tui", *args]


def windows_run_value(cmd=None):
    """Командная строка для ключа Run."""
    return subprocess.list2cmdline(cmd if cmd is not None else agent_command())


def windows_launcher_text(cmd):
    """VBScript, который запускает агент без окна консоли.

    `sh.Run` с кодом 0 прячет окно. Кавычки внутри строки VBScript
    удваиваются, иначе путь с пробелом ломает скрипт.
    """
    command = subprocess.list2cmdline(cmd).replace('"', '""')
    return (
        "' rb-tui: скрытый запуск фонового агента\r\n"
        "Set sh = CreateObject(\"WScript.Shell\")\r\n"
        f"sh.Run \"{command}\", 0, False\r\n"
    )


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


def systemd_dir():
    base = os.environ.get("XDG_CONFIG_HOME") or os.path.join(
        os.path.expanduser("~"), ".config")
    return os.path.join(base, "systemd", "user")


def systemd_service_text(cmd):
    return (
        "[Unit]\n"
        "Description=rb-tui probe agent\n"
        "After=network-online.target\n\n"
        "[Service]\n"
        "Type=simple\n"
        f"ExecStart={shlex.join(cmd)}\n"
        "Restart=on-failure\n"
        "RestartSec=30\n\n"
        "[Install]\n"
        "WantedBy=default.target\n"
    )


def _xml_escape(text):
    return (str(text).replace("&", "&amp;").replace("<", "&lt;")
            .replace(">", "&gt;").replace('"', "&quot;"))


def launchd_plist_text(cmd):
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
        "    <key>KeepAlive</key><true/>\n"
        f"    <key>StandardOutPath</key><string>{_xml_escape(AGENT_LOG)}</string>\n"
        f"    <key>StandardErrorPath</key><string>{_xml_escape(AGENT_LOG)}</string>\n"
        "</dict>\n"
        "</plist>\n"
    )


def launchd_plist_path():
    return os.path.join(os.path.expanduser("~"), "Library", "LaunchAgents",
                        f"{LAUNCHD_LABEL}.plist")


def _run(argv, timeout=30):
    try:
        p = subprocess.run(argv, capture_output=True, timeout=timeout)
    except Exception as e:
        return False, str(e)
    out = ((p.stdout or b"") + (p.stderr or b"")).decode("utf-8", "replace").strip()
    return p.returncode == 0, out


def _write(path, text, encoding="utf-8"):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding=encoding, newline="") as f:
        f.write(text)


def _start_now(argv):
    """Запустить агент сразу, не дожидаясь следующего входа в систему."""
    try:
        subprocess.Popen(argv, stdout=subprocess.DEVNULL,
                         stderr=subprocess.DEVNULL)
        return True
    except Exception:
        return False


def _stop_windows_agent():
    """Погасить уже запущенный фоновый агент перед удалением автозапуска."""
    exe = shutil.which("powershell") or shutil.which("pwsh")
    if not exe:
        return
    script = (
        "Get-CimInstance Win32_Process | "
        "Where-Object { $_.CommandLine -match "
        "'(?i)rb[-_]tui(\\.exe)?.*\\bagent\\s+run\\b' } | "
        "ForEach-Object { $_.ProcessId }"
    )
    ok, out = _run(
        [exe, "-NoProfile", "-NonInteractive", "-Command", script], timeout=30,
    )
    if not ok:
        return
    for line in out.splitlines():
        line = line.strip()
        if not line.isdigit() or int(line) == os.getpid():
            continue
        try:
            subprocess.run(["taskkill", "/f", "/pid", line],
                           capture_output=True, timeout=20)
        except (OSError, subprocess.SubprocessError) as e:
            debug.warn("schedule", "не остановил агент", pid=line, exc=e)


def install(every=DEFAULT_EVERY, probe=DEFAULT_PROBE, system=None):
    """Поставить агент в автозапуск. Возвращает (успех, сообщение)."""
    system = (system or sys.platform).lower()
    every = max(5, int(every or DEFAULT_EVERY))
    probe = max(0, int(probe))
    cmd = agent_command(every, probe)

    if system.startswith("win"):
        try:
            _write(WINDOWS_LAUNCHER, windows_launcher_text(cmd), encoding="utf-16")
            _registry_set(windows_run_value(
                ["wscript.exe", WINDOWS_LAUNCHER]))
        except OSError as e:
            return False, f"не записал автозапуск: {e}"
        started = _start_now(["wscript.exe", WINDOWS_LAUNCHER])
        suffix = ", агент запущен" if started else ", запустится при входе"
        return True, (f"автозапуск добавлен: проверка каждые "
                      f"{human_every(every)}{suffix}")

    if system == "darwin":
        path = launchd_plist_path()
        try:
            _write(path, launchd_plist_text(cmd))
        except OSError as e:
            return False, f"не записал {path}: {e}"
        _run(["launchctl", "unload", path])
        ok, out = _run(["launchctl", "load", "-w", path])
        return (True, f"launchd-агент установлен: проверка каждые "
                      f"{human_every(every)}") if ok else (
            False, f"launchctl: {out}")

    # Linux: systemd user service, иначе cron.
    service = os.path.join(systemd_dir(), f"{SYSTEMD_UNIT}.service")
    if shutil.which("systemctl"):
        try:
            _write(service, systemd_service_text(cmd))
        except OSError as e:
            return False, f"не записал unit-файл: {e}"
        _run(["systemctl", "--user", "daemon-reload"])
        ok, out = _run(["systemctl", "--user", "enable", "--now",
                        f"{SYSTEMD_UNIT}.service"])
        if ok:
            return True, (f"systemd-сервис {SYSTEMD_UNIT}.service включён "
                          f"(проверка каждые {human_every(every)})")
        return False, f"systemctl: {out}"

    cron = shutil.which("crontab")
    if not cron:
        return False, "нет ни systemctl, ни crontab: поставь задачу вручную"
    line = f"@reboot {shlex.join(cmd)} >>{shlex.quote(AGENT_LOG)} 2>&1"
    ok, current = _run([cron, "-l"])
    lines = [ln for ln in current.splitlines() if SYSTEMD_UNIT not in ln]
    lines.append(line)
    p = subprocess.run([cron, "-"], input=("\n".join(lines) + "\n").encode(),
                       capture_output=True)
    if p.returncode == 0:
        return True, (f"cron: автозапуск добавлен (проверка каждые "
                      f"{human_every(every)})")
    return False, (p.stderr or b"").decode("utf-8", "replace").strip()


def uninstall(system=None):
    """Убрать агент из автозапуска. Возвращает (успех, сообщение)."""
    system = (system or sys.platform).lower()

    if system.startswith("win"):
        removed = _registry_delete()
        try:
            os.remove(WINDOWS_LAUNCHER)
        except FileNotFoundError:
            pass
        except OSError as e:
            return False, f"не удалил {WINDOWS_LAUNCHER}: {e}"
        _stop_windows_agent()
        return ((True, "автозапуск удалён") if removed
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

    service = os.path.join(systemd_dir(), f"{SYSTEMD_UNIT}.service")
    removed = False
    if shutil.which("systemctl"):
        _run(["systemctl", "--user", "disable", "--now",
              f"{SYSTEMD_UNIT}.service"])
    try:
        os.remove(service)
        removed = True
    except FileNotFoundError:
        pass
    except OSError as e:
        return False, f"не удалил {service}: {e}"
    if shutil.which("systemctl"):
        _run(["systemctl", "--user", "daemon-reload"])

    cron = shutil.which("crontab")
    if cron:
        _ok, current = _run([cron, "-l"])
        lines = [ln for ln in current.splitlines() if SYSTEMD_UNIT not in ln]
        subprocess.run([cron, "-"], input=("\n".join(lines) + "\n").encode(),
                       capture_output=True)
        removed = True
    return ((True, "автозапуск удалён") if removed
            else (True, "автозапуск не был установлен"))


def _last_log_note():
    """Свежесть agent.log: автозапуск в реестре ещё не значит, что агент жив."""
    try:
        stamp = os.path.getmtime(AGENT_LOG)
    except OSError:
        return "агент ещё не запускался"
    age = max(0.0, time.time() - stamp)
    when = datetime.fromtimestamp(stamp).strftime("%d.%m %H:%M")
    if age > 1800:
        return f"агент молчит с {when} (переустанови: rb-tui agent install)"
    return f"последний цикл: {when}"


def status(system=None):
    """Проверить автозапуск. Возвращает (установлено, сообщение)."""
    system = (system or sys.platform).lower()

    if system.startswith("win"):
        value = _registry_get()
        result = ((True, f"автозапуск: {value}") if value
                  else (False, "автозапуск не установлен"))
    elif system == "darwin":
        path = launchd_plist_path()
        if os.path.exists(path):
            result = True, f"launchd-агент установлен: {path}"
        else:
            result = False, "launchd-агент не установлен"
    else:
        service = os.path.join(systemd_dir(), f"{SYSTEMD_UNIT}.service")
        if os.path.exists(service):
            result = True, f"systemd-сервис установлен: {service}"
        else:
            cron = shutil.which("crontab")
            if cron:
                _ok, current = _run([cron, "-l"])
                if any(SYSTEMD_UNIT in ln for ln in current.splitlines()):
                    result = True, "cron: автозапуск установлен"
                else:
                    result = False, "автозапуск не установлен"
            else:
                result = False, "автозапуск не установлен"
    ok, message = result
    return ok, f"{message} · {_last_log_note()}"
