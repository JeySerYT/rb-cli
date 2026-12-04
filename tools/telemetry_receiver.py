"""Приёмник телеметрии rb-tui для GitHub Actions: события уходят в Gist.

Запускается воркфлоу `.github/workflows/telemetry.yml`. Пакет берётся из
переменной TELEMETRY_PAYLOAD (repository_dispatch) или из stdin, чтобы JSON
никогда не подставлялся в shell.

Gist хранит `rb-tui-telemetry.jsonl` (обрезается до MAX_LINES) и
`rb-tui-summary.json` со счётчиками по версиям, ОС и моделям. Токен нужен только
воркфлоу: в клиенте rb-tui секретов нет, поэтому наружу он шлёт POST на relay,
который уже сам вызывает repository_dispatch со своим PAT.

Локальная проверка без сети:

    echo '{"install":"0123456789abcdef","events":[{"kind":"cli","command":"sync"}]}' \
        | python tools/telemetry_receiver.py --dry-run
"""
import json
import os
import re
import sys
import urllib.error
import urllib.request

GIST_API = "https://api.github.com/gists"
LOG_FILE = "rb-tui-telemetry.jsonl"
SUMMARY_FILE = "rb-tui-summary.json"
MAX_LINES = 5000        # сколько строк держим в Gist
MAX_EVENTS = 200        # сколько событий принимаем за один вызов
MAX_TEXT = 64

STR_FIELDS = {"kind", "command", "mode", "model", "status", "v", "os", "py", "ts"}
NUM_FIELDS = {"ttft", "tps", "total", "tokens"}
BOOL_FIELDS = {"bin"}
INSTALL_RE = re.compile(r"^[0-9a-f]{8,64}$")


def clean_event(event):
    """Оставить только известные поля нужного типа. None - событие мусор."""
    if not isinstance(event, dict):
        return None
    out = {}
    for name, value in event.items():
        if name in STR_FIELDS and isinstance(value, str):
            text = " ".join(value.split())[:MAX_TEXT]
            if text:
                out[name] = text
        elif name in NUM_FIELDS and isinstance(value, (int, float)) \
                and not isinstance(value, bool):
            if value == value and 0 <= value <= 1e6:
                out[name] = round(float(value), 3)
        elif name in BOOL_FIELDS and isinstance(value, bool):
            out[name] = value
    if not out.get("kind"):
        return None
    return out


def normalize_payload(payload):
    """(install, events, dropped): пакет проверяется целиком, а не по полям."""
    if isinstance(payload, str):
        payload = json.loads(payload)
    if not isinstance(payload, dict):
        raise ValueError("пакет должен быть объектом JSON")
    install = str(payload.get("install") or "").strip().lower()
    if not INSTALL_RE.match(install):
        raise ValueError("install должен быть хешем из hex-символов")
    raw = payload.get("events")
    if not isinstance(raw, list):
        raise ValueError("events должен быть списком")
    events, dropped = [], 0
    for item in raw[:MAX_EVENTS]:
        event = clean_event(item)
        if event is None:
            dropped += 1
            continue
        event["install"] = install
        events.append(event)
    dropped += max(0, len(raw) - MAX_EVENTS)
    return install, events, dropped


def merge_lines(old_text, events, max_lines=MAX_LINES):
    """Дописать события и обрезать хвост: Gist не должен расти бесконечно."""
    lines = [line for line in (old_text or "").splitlines() if line.strip()]
    lines.extend(json.dumps(event, ensure_ascii=False, sort_keys=True)
                 for event in events)
    return "\n".join(lines[-max_lines:]) + ("\n" if lines else "")


def bump_summary(summary, events):
    """Счётчики по версиям, ОС, командам и моделям - то, ради чего собираем."""
    if not isinstance(summary, dict):
        summary = {}
    summary["events"] = int(summary.get("events", 0)) + len(events)
    installs = set(summary.get("installs") or [])
    for event in events:
        if event.get("install"):
            installs.add(event["install"])
        for bucket, field in (("versions", "v"), ("os", "os"),
                              ("commands", "command"), ("models", "model"),
                              ("status", "status")):
            value = event.get(field)
            if not value:
                continue
            table = summary.setdefault(bucket, {})
            table[value] = int(table.get(value, 0)) + 1
        if event.get("kind") == "probe" and event.get("tps") is not None:
            tps = summary.setdefault("tps", {"count": 0, "sum": 0.0})
            tps["count"] += 1
            tps["sum"] = round(tps["sum"] + float(event["tps"]), 3)
    summary["installs"] = sorted(installs)[-MAX_LINES:]
    if summary.get("tps", {}).get("count"):
        tps = summary["tps"]
        tps["mean"] = round(tps["sum"] / tps["count"], 2)
    return summary


def _request(url, token, method="GET", body=None):
    data = json.dumps(body).encode("utf-8") if body is not None else None
    request = urllib.request.Request(url, data=data, method=method, headers={
        "Authorization": "Bearer " + token,
        "Accept": "application/vnd.github+json",
        "User-Agent": "rb-tui-telemetry-receiver",
        "X-GitHub-Api-Version": "2022-11-28",
    })
    if data:
        request.add_header("Content-Type", "application/json")
    with urllib.request.urlopen(request, timeout=30) as response:
        return json.loads(response.read().decode("utf-8"))


def push_to_gist(events, gist_id, token):
    """Дописать в Gist. Возвращает число сохранённых строк."""
    gist = _request(f"{GIST_API}/{gist_id}", token)
    files = gist.get("files") or {}
    log_text = (files.get(LOG_FILE) or {}).get("content") or ""
    try:
        summary = json.loads((files.get(SUMMARY_FILE) or {}).get("content") or "{}")
    except ValueError:
        summary = {}
    merged = merge_lines(log_text, events)
    summary = bump_summary(summary, events)
    _request(f"{GIST_API}/{gist_id}", token, method="PATCH", body={"files": {
        LOG_FILE: {"content": merged},
        SUMMARY_FILE: {"content": json.dumps(summary, ensure_ascii=False,
                                             indent=2, sort_keys=True) + "\n"},
    }})
    return len([line for line in merged.splitlines() if line.strip()])


def read_payload(argv):
    """Пакет из переменной окружения, файла или stdin - но не из аргументов shell."""
    env = os.environ.get("TELEMETRY_PAYLOAD")
    if env:
        return env
    if argv and argv[0] not in ("--dry-run", "-"):
        with open(argv[0], encoding="utf-8") as handle:
            return handle.read()
    return sys.stdin.read()


def main(argv=None):
    argv = list(sys.argv[1:] if argv is None else argv)
    dry_run = "--dry-run" in argv
    if dry_run:
        argv.remove("--dry-run")
    try:
        install, events, dropped = normalize_payload(read_payload(argv))
    except (ValueError, OSError) as error:
        print(f"пакет не принят: {error}", file=sys.stderr)
        return 2
    print(f"установка {install}: событий {len(events)}, отброшено {dropped}")
    if dry_run:
        print(merge_lines("", events))
        print(json.dumps(bump_summary({}, events), ensure_ascii=False, indent=2))
        return 0
    gist_id = os.environ.get("GIST_ID", "").strip()
    token = os.environ.get("GIST_TOKEN", "").strip()
    if not gist_id or not token:
        print("нужны секреты GIST_ID и GIST_TOKEN", file=sys.stderr)
        return 2
    if not events:
        print("нечего сохранять")
        return 0
    try:
        kept = push_to_gist(events, gist_id, token)
    except (urllib.error.URLError, OSError, ValueError) as error:
        # Текст ошибки GitHub не содержит токен, но на всякий случай обрезаем.
        print(f"gist не обновлён: {str(error)[:200]}", file=sys.stderr)
        return 1
    print(f"в gist строк: {kept}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
