import json
import os
import platform
import shutil
import subprocess
import time
import urllib.request
from urllib.parse import urlsplit

from rb_tui import __version__, debug
from rb_tui.metrics import (
    load_metrics, model_status, find_anomalies, health_score,
)
from rb_tui.utils import CACHE, atomic_write, check_url

ALERTS_STATE = os.path.join(CACHE, "alerts-state.json")
DEDUP_HOURS = 12
MAX_DIGEST_LINES = 8
NEW_MODEL_DEDUP_HOURS = 7 * 24


def _run(cmd, timeout=5, env=None):
    ok, _out = _run_capture(cmd, timeout=timeout, env=env)
    return ok


def _run_capture(cmd, timeout=5, env=None):
    """Запустить команду и вернуть (успех, stdout как текст).

    Кодировку не угадываем: нам нужен только ASCII-маркер в выводе, поэтому
    остальное декодируем с заменами и не падаем на cp866/cp1251.
    """
    try:
        p = subprocess.run(cmd, timeout=timeout, capture_output=True, env=env)
    except Exception:
        return False, ""
    out = (p.stdout or b"").decode("utf-8", "replace")
    return p.returncode == 0, out


def _notify_linux(title, message, urgency):
    if shutil.which("notify-send") is None:
        return False
    return _run(["notify-send", "--urgency", urgency, title, message])


def _notify_macos(title, message, urgency):
    if shutil.which("osascript") is None:
        return False
    # Аргументы через `--`: не нужно экранировать кавычки в тексте.
    script = (
        "on run argv\n"
        "display notification (item 2 of argv) with title (item 1 of argv)\n"
        "end run"
    )
    return _run(["osascript", "-e", script, "--", title, message])


_TOAST_SCRIPT = (
    "$ErrorActionPreference = 'Stop'\n"
    "try {\n"
    "[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, "
    "ContentType = WindowsRuntime] | Out-Null\n"
    "[Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, "
    "ContentType = WindowsRuntime] | Out-Null\n"
    "$app = 'rb-tui'\n"
    "$xml = New-Object Windows.Data.Xml.Dom.XmlDocument\n"
    "$title = [System.Security.SecurityElement]::Escape($env:RB_TUI_NOTIFY_TITLE)\n"
    "$text = [System.Security.SecurityElement]::Escape($env:RB_TUI_NOTIFY_MESSAGE)\n"
    "$xml.LoadXml('<toast><visual><binding template=\"ToastText02\"><text id=\"1\">' + "
    "$title + '</text><text id=\"2\">' + $text + '</text></binding></visual>' + "
    "$env:RB_TUI_NOTIFY_AUDIO + '</toast>')\n"
    "$toast = New-Object Windows.UI.Notifications.ToastNotification $xml\n"
    "$manager = [Windows.UI.Notifications.ToastNotificationManager]\n"
    "$before = 0\n"
    "try { $before = @($manager::History.GetHistory($app)).Count } catch { }\n"
    "$manager::CreateToastNotifier($app).Show($toast)\n"
    "Start-Sleep -Milliseconds 700\n"
    "$after = 0\n"
    "try { $after = @($manager::History.GetHistory($app)).Count } catch { }\n"
    "if ($after -gt $before) { 'RB_TUI_TOAST=DELIVERED' }\n"
    "else { 'RB_TUI_TOAST=DROPPED' }\n"
    "} catch { 'RB_TUI_TOAST=ERROR ' + $_.Exception.Message }\n"
)

# Настройки, при которых Windows гарантированно выбрасывает тост.
_NOTIFY_OFF_KEYS = (
    (r"Software\Microsoft\Windows\CurrentVersion\PushNotifications", "ToastEnabled"),
    (r"Software\Microsoft\Windows\CurrentVersion\Notifications\Settings",
     "NOC_GLOBAL_SETTING_TOASTS_ENABLED"),
)


def windows_notifications_disabled():
    """True, если пользователь выключил уведомления в настройках Windows."""
    try:
        import winreg
    except ImportError:
        return False
    for path, name in _NOTIFY_OFF_KEYS:
        try:
            with winreg.OpenKey(winreg.HKEY_CURRENT_USER, path) as key:
                value, _kind = winreg.QueryValueEx(key, name)
        except OSError:
            continue
        try:
            if int(value) == 0:
                return True
        except (TypeError, ValueError):
            continue
    return False


def notify_sound_enabled():
    """Звук тоста выключен по умолчанию: пачка алертов не должна звенеть."""
    value = (os.environ.get("RB_TUI_NOTIFY_SOUND") or "").strip().lower()
    return value in ("1", "true", "yes", "on")


def _windows_report(title, message, urgency):
    """Показать тост и проверить, что Windows его действительно принял."""
    exe = shutil.which("powershell") or shutil.which("pwsh")
    if not exe:
        return {"ok": False, "channel": "none",
                "detail": "PowerShell не найден"}
    if windows_notifications_disabled():
        return {"ok": False, "channel": "none",
                "detail": "уведомления Windows выключены в настройках"}
    env = dict(os.environ)
    env["RB_TUI_NOTIFY_TITLE"] = title
    env["RB_TUI_NOTIFY_MESSAGE"] = message
    env["RB_TUI_NOTIFY_AUDIO"] = (
        "" if notify_sound_enabled() else '<audio silent="true"/>'
    )
    ok, out = _run_capture(
        [exe, "-NoProfile", "-NonInteractive", "-Command", _TOAST_SCRIPT],
        timeout=10, env=env,
    )
    if "RB_TUI_TOAST=DELIVERED" in out:
        return {"ok": True, "channel": "toast", "detail": "тост показан"}
    if "RB_TUI_TOAST=ERROR" in out:
        detail = out.split("RB_TUI_TOAST=ERROR", 1)[1].strip().splitlines()
        return {"ok": False, "channel": "none",
                "detail": detail[0] if detail else "ошибка PowerShell"}
    return {"ok": False, "channel": "none",
            "detail": "Windows не подтвердил показ тоста"}


def _notify_windows(title, message, urgency):
    return _windows_report(title, message, urgency)["ok"]


def _notify_windows_report(title, message, urgency):
    return _windows_report(title, message, urgency)


def desktop_notify_report(title, message, urgency="normal", system=None):
    """Как desktop_notify, но с причиной: {"ok", "channel", "detail"}."""
    name = (system or platform.system()).lower()
    if name == "windows":
        return _notify_windows_report(title, message, urgency)
    if name == "darwin":
        ok = _notify_macos(title, message, urgency)
        return {"ok": ok, "channel": "osascript" if ok else "none",
                "detail": "уведомление показано" if ok else "osascript недоступен"}
    ok = _notify_linux(title, message, urgency)
    return {"ok": ok, "channel": "notify-send" if ok else "none",
            "detail": "уведомление показано" if ok else "notify-send недоступен"}


def console_alert(title, message):
    """Резервный канал: одна строка в консоль."""
    text = " ".join(str(message).split())
    print(f"  [алерт] {title}: {text}", flush=True)


def desktop_notify(title, message, urgency="normal", system=None):
    """Desktop-уведомление средствами текущей ОС. True при успехе.

    Если ОС не подтвердила показ, дублируем строкой в консоль: терять алерт
    молча хуже, чем показать его некрасиво.
    """
    report = desktop_notify_report(title, message, urgency, system=system)
    if not report["ok"]:
        debug.warn("alerts", "desktop-уведомление не показано",
                   channel=report.get("channel"), detail=report.get("detail"),
                   title=title)
        console_alert(title, message)
    return report["ok"]


def notify_hint(system=None):
    """Что проверить, если уведомление не ушло."""
    name = (system or platform.system()).lower()
    if name == "windows":
        return ("Параметры → Система → Уведомления: включи уведомления и выключи "
                "«Не беспокоить», проверь доступность PowerShell")
    if name == "darwin":
        return "разреши уведомления для Терминала в Настройках macOS"
    return "проверь notify-send и права на DBus"


def test_notify():
    """Диагностика уведомлений для --test-notify: отчёт, а не голый bool."""
    return desktop_notify_report(
        "rb-tui: проверка уведомлений",
        "Если ты это видишь - desktop-уведомления работают.",
    )


def _digest(title, lines, urgency="normal"):
    """Один тост на пачку событий: тело не должно быть длиннее экрана."""
    lines = list(lines)
    if not lines:
        return False
    if len(lines) > MAX_DIGEST_LINES:
        hidden = len(lines) - MAX_DIGEST_LINES + 1
        lines = lines[:MAX_DIGEST_LINES - 1] + [f"... и ещё {hidden}"]
    return desktop_notify(title, "\n".join(lines), urgency=urgency)


def _fresh_models(new_models):
    """Новые модели, о которых ещё не уведомляли.

    Без этого неудачная правка конфига повторяла бы один и тот же тост
    каждые пять минут. Метка ставится только после показа тоста.
    """
    fresh = []
    seen = set()
    for mid in new_models:
        key = f"new:{mid}"
        if key in seen:
            continue
        if _notify_allowed(key, NEW_MODEL_DEDUP_HOURS):
            fresh.append(mid)
            seen.add(key)
    return fresh


def notify_new_models(new_models):
    """Уведомить о появлении новых моделей одним тостом."""
    fresh = _fresh_models(new_models)
    if not fresh:
        return False
    ok = _digest(
        f"ReformBoss: новых моделей {len(fresh)}",
        [f"+ {m}" for m in fresh],
    )
    if ok:
        _mark_notified([f"new:{m}" for m in fresh])
    return ok


def notify_dead_model(model_id):
    """Уведомить, что модель стала dead."""
    return desktop_notify(
        f"⚠ ReformBoss: {model_id} недоступна",
        "Модель перестала отвечать. Проверь статус: rb-tui stats info " + model_id,
        urgency="critical",
    )


def _load_alerted():
    try:
        with open(ALERTS_STATE, encoding="utf-8") as f:
            data = json.load(f)
        return data if isinstance(data, dict) else {}
    except FileNotFoundError:
        return {}
    except Exception as e:
        debug.error("alerts", "не прочитал alerts-state.json", exc=e)
        return {}


def _save_alerted(data):
    atomic_write(ALERTS_STATE, json.dumps(data, ensure_ascii=False, indent=2))


def _notify_allowed(key, hours=DEDUP_HOURS):
    """Пора ли уведомлять по ключу (без записи отметки)."""
    now = time.time()
    data = _load_alerted()
    cutoff = now - 30 * 86400
    last = data.get(key, 0)
    if not isinstance(last, (int, float)) or last < cutoff:
        last = 0
    return now - last >= hours * 3600


def _mark_notified(keys):
    """Запомнить показанные уведомления: только после успешного тоста."""
    keys = list(dict.fromkeys(keys))
    if not keys:
        return
    now = time.time()
    data = _load_alerted()
    cutoff = now - 30 * 86400
    data = {k: v for k, v in data.items()
            if isinstance(v, (int, float)) and v >= cutoff}
    for key in keys:
        data[key] = now
    _save_alerted(data)


def _should_notify(key, hours=DEDUP_HOURS):
    """Не повторять один и тот же алерт чаще, чем раз в N часов."""
    if not _notify_allowed(key, hours):
        return False
    _mark_notified([key])
    return True


def _dead_models(metrics):
    """Stable-модели, которые недавно перестали отвечать."""
    dead = []
    for mid in metrics:
        if model_status(metrics, mid) != "dead":
            continue
        hist = metrics[mid]
        ok_old = sum(1 for h in hist[:-5] if h["status"] == "OK") if len(hist) > 5 else 0
        ok_recent = sum(1 for h in hist[-5:] if h["status"] == "OK") if hist else 0
        if ok_old > 3 and ok_recent == 0 and _notify_allowed(f"dead:{mid}", 24):
            dead.append(mid)
    return dead


def notify_stable_to_dead(metrics):
    """Сводка по stable-моделям, которые стали dead (один тост)."""
    dead = _dead_models(metrics)
    if not dead:
        return False
    return _digest(
        f"ReformBoss: моделей недоступно {len(dead)}",
        [f"✕ {mid}: перестала отвечать" for mid in dead],
        urgency="critical",
    )


def _anomaly_key(a):
    if a["type"] == "fingerprint_change":
        return f"fp:{a['model']}:{a.get('from')}:{a.get('to')}"
    return f"{a['type']}:{a['model']}"


def _anomaly_events(metrics, dedup_hours=DEDUP_HOURS):
    """Строки для тоста и признак критичности, без повторов."""
    events = []
    seen = set()
    for a in find_anomalies(metrics):
        key = _anomaly_key(a)
        if key in seen or not _notify_allowed(key, dedup_hours):
            continue
        seen.add(key)
        if a["type"] == "ttft_spike":
            line = (f"{a['model']}: TTFT вырос {a['ratio']}x "
                    f"({a['avg_older']}s → {a['avg_recent']}s)")
            critical = True
        elif a["type"] == "tts_spike":
            line = (f"{a['model']}: TTS вырос {a['ratio']}x "
                    f"({a['avg_older']}s → {a['avg_recent']}s)")
            critical = False
        elif a["type"] == "tps_drop":
            line = (f"{a['model']}: TPS упал {a['ratio']}x "
                    f"({a['avg_older']} → {a['avg_recent']} tok/s)")
            critical = True
        elif a["type"] == "success_drop":
            line = (f"{a['model']}: Success rate упал "
                    f"({a['older_rate'] * 100}% → {a['recent_rate'] * 100}%)")
            critical = False
        elif a["type"] == "fingerprint_change":
            line = (f"{a['model']}: сменился fingerprint "
                    f"{a['from']} → {a['to']}")
            critical = True
        else:
            continue
        events.append((key, line, critical))
    return events


def notify_anomalies(metrics=None, dedup_hours=DEDUP_HOURS):
    """Сводка аномалий одним тостом, без повторов каждый запуск."""
    if metrics is None:
        metrics = load_metrics()
    events = _anomaly_events(metrics, dedup_hours)
    if not events:
        return False
    critical = any(flag for _key, _line, flag in events)
    ok = _digest(
        f"ReformBoss: аномалий {len(events)}",
        [line for _key, line, _flag in events],
        urgency="critical" if critical else "normal",
    )
    if ok:
        _mark_notified([key for key, _line, _flag in events])
    return ok


def notify_changes(new_models=(), metrics=None):
    """Один тост на весь цикл sync: новые, умершие и аномалии сразу.

    Раньше каждый тип события показывался отдельным тостом, и Windows играл
    звук несколько раз подряд.
    """
    lines = []
    keys = []
    fresh = _fresh_models(new_models)
    if fresh:
        keys.extend(f"new:{m}" for m in fresh)
        shown = fresh[:5]
        lines.extend(f"+ {m}" for m in shown)
        if len(fresh) > len(shown):
            lines.append(f"+ ещё {len(fresh) - len(shown)} новых")

    critical = False
    if metrics:
        dead = _dead_models(metrics)
        if dead:
            keys.extend(f"dead:{mid}" for mid in dead)
            critical = True
            lines.extend(f"✕ {mid}: перестала отвечать" for mid in dead)
        events = _anomaly_events(metrics)
        if events:
            keys.extend(key for key, _line, _flag in events)
            critical = critical or any(flag for _key, _line, flag in events)
            lines.extend(line for _key, line, _flag in events)

    if not lines:
        return False
    ok = _digest(
        f"ReformBoss: событий {len(lines)}",
        lines,
        urgency="critical" if critical else "normal",
    )
    if ok:
        _mark_notified(keys)
    return ok


WEBHOOK_DOMAINS = (
    ("discord", "discord.com"),
    ("discord", "discordapp.com"),
    ("slack", "slack.com"),
    ("telegram", "telegram.org"),
)


def webhook_format(url):
    """Определить формат payload по хосту.

    Сравниваем имя хоста, а не подстроку во всём URL: иначе ссылка вида
    https://example.com/?next=slack.com считалась бы Slack-хуком.
    """
    try:
        host = (urlsplit(url or "").hostname or "").lower()
    except ValueError:
        host = ""
    for fmt, domain in WEBHOOK_DOMAINS:
        if host == domain or host.endswith("." + domain):
            return fmt
    return "generic"


def send_webhook(url, payload, retries=2):
    """Отправить сводку на вебхук с парой повторов."""
    try:
        url = check_url(url)
    except ValueError as e:
        debug.warn("alerts", "некорректный адрес вебхука", exc=str(e))
        return False
    data = json.dumps(payload).encode()
    last_error = None
    for attempt in range(retries + 1):
        req = urllib.request.Request(url, data=data, headers={
            "Content-Type": "application/json",
            "User-Agent": f"rb-tui/{__version__}",
        })
        try:
            # Схема проверена check_url в начале функции.
            # nosemgrep
            with urllib.request.urlopen(req, timeout=10):
                pass
            return True
        except Exception as e:
            last_error = e
            if attempt < retries:
                time.sleep(0.5 * (attempt + 1))
    debug.error("alerts", "вебхук не принял сводку", exc=last_error)
    return False


def build_webhook_payload(metrics, fmt="slack"):
    """Сформировать payload для Slack / Discord / generic."""
    all_models = list(metrics.keys())
    ok_count = sum(1 for m in all_models if model_status(metrics, m) == "stable")
    dead_count = sum(1 for m in all_models if model_status(metrics, m) == "dead")
    anomalies = find_anomalies(metrics)
    hs = health_score(metrics)

    lines = [
        f"🤖 ReformBoss: {len(all_models)} моделей",
        f"✅ stable: {ok_count} · ❌ dead: {dead_count} · health: {hs}/100",
    ]
    for a in anomalies[:5]:
        if a["type"] == "fingerprint_change":
            lines.append(f"⚠ {a['model']}: сменился fingerprint")
        elif a["type"] == "tps_drop":
            lines.append(f"⚠ {a['model']}: TPS {a['avg_older']} → {a['avg_recent']}")
        elif a["type"] == "ttft_spike":
            lines.append(f"⚠ {a['model']}: TTFT ×{a['ratio']}")
        elif a["type"] == "tts_spike":
            lines.append(f"⚠ {a['model']}: TTS ×{a['ratio']}")
        elif a["type"] == "success_drop":
            lines.append(
                f"⚠ {a['model']}: success {a['older_rate'] * 100}% → {a['recent_rate'] * 100}%"
            )
    text = "\n".join(lines)

    if fmt == "discord":
        return {"content": text}

    payload = {"text": text}
    if fmt == "slack":
        blocks = [
            {
                "type": "header",
                "text": {"type": "plain_text", "text": "🤖 ReformBoss Daily Report"},
            },
            {
                "type": "section",
                "text": {"type": "mrkdwn", "text": text},
            },
        ]
        payload["blocks"] = blocks
    return payload