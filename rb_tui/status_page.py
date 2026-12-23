"""Статус шлюза ReformBoss: uptime, задержка и скорость моделей.

Основной источник - JSON API сайта:

* `/api/status.json` - состояние модели, uptime за час и сутки, задержка,
  признак `probe_forbidden` (проба запрещена, это не сбой);
* `/api/usage.json` - скорость токенов и объёмы запросов за неделю.

Если API недоступен, остаётся терпимый разбор страницы
`https://reformboss.com/status`: JSON целиком, JSON в `<script>` или
видимый текст с процентами рядом с известными моделями.

Данные кешируются в `status.json` и обновляются не чаще раза в 10 минут.
Сетевые ошибки не считаются приговором моделям: свежий отчёт с
`gateway="down"` защищает конфиг от массового удаления, а `ok=False` просто
означает «статуса нет, работаем как раньше».

Python-версия остаётся эталоном: Rust-порт повторяет этот модуль.
"""

from dataclasses import dataclass, field
from datetime import datetime, timedelta
import html
import json
import math
import os
import re
import sys
import urllib.error
import urllib.parse
import urllib.request

from rb_tui import debug, utils

STATUS_URL = "https://reformboss.com/status"
STATUS_JSON_PATH = "/api/status.json"
USAGE_JSON_PATH = "/api/usage.json"
ENV_URL = "RB_TUI_STATUS_URL"
ENV_FLAG = "RB_TUI_STATUS"
INTERVAL = 600
TIMEOUT = 10
MAX_BYTES = 2 * 1024 * 1024
MAX_EXCERPT = 1200
HIDE_AFTER_HOURS = 6
PATH = os.path.join(utils.CACHE, "status.json")
HIDDEN_PATH = os.path.join(utils.CACHE, "status-hidden.json")

OFF_WORDS = {"0", "false", "off", "no", "нет", "выкл"}

UP_WORDS = {
    "operational", "up", "ok", "online", "working", "healthy", "available",
    "none", "normal", "работает", "доступна", "доступен", "штатно",
}
DEGRADED_WORDS = {
    "degraded", "degraded_performance", "partial", "partial_outage", "slow",
    "warning", "unstable", "maintenance", "minor", "деградация", "сбои",
    "нестабильно", "обслуживание",
}
DOWN_WORDS = {
    "down", "outage", "major", "major_outage", "critical", "offline",
    "unavailable", "error", "failed", "недоступен", "недоступна", "не работает",
}

UP_PHRASES = (
    "all systems operational", "all systems are operational",
    "все системы работают", "все сервисы работают", "всё работает",
)
DOWN_PHRASES = (
    "major outage", "service outage", "система недоступна", "сервис недоступен",
)
DEGRADED_PHRASES = (
    "partial outage", "degraded performance", "частичный сбой", "деградация",
)

MODEL_KEYS = ("model", "model_id", "modelId", "id", "slug", "name", "title")
UPTIME_KEYS = (
    "uptime", "uptime_percent", "uptime_percentage", "uptimePercentage",
    "uptime_pct", "availability", "availability_percent",
    "availabilityPercentage", "sla",
)
STATE_KEYS = ("status", "state", "health", "condition")

MODEL_CONTAINERS = {
    "models", "model_status", "modelStatus", "items", "data", "results",
    "checks", "monitors",
}
BLOCKLIST = {
    "status", "uptime", "api", "gateway", "model", "models", "service",
    "services", "component", "components", "overall", "summary", "page",
    "data", "attributes", "checks", "monitors", "incidents", "operational",
    "degraded", "outage", "down", "up", "ok", "health", "availability",
}

_SEVERITY = {"unknown": 0, "up": 1, "maintenance": 2, "degraded": 2, "down": 3}
_PERCENT_RE = re.compile(r"(\d{1,3}(?:[.,]\d+)?)\s*%")
_MODEL_ROW_RE = re.compile(
    r"([a-z0-9][a-z0-9._:/+-]{2,})\s*(?:[-–:|]\s*)?"
    r"(\d{1,3}(?:[.,]\d+)?)\s*%",
    re.IGNORECASE,
)


@dataclass
class ModelStatus:
    model: str
    uptime: float | None = None
    state: str = "unknown"
    raw: str = ""
    uptime_1h: float | None = None
    uptime_24h: float | None = None
    latency_ms: int | None = None
    tps: float | None = None
    requests_7d: int | None = None
    probe_forbidden: bool = False

    def to_dict(self):
        data = {"state": self.state}
        for key, value in (
            ("uptime", self.uptime),
            ("uptime_1h", self.uptime_1h),
            ("uptime_24h", self.uptime_24h),
            ("latency_ms", self.latency_ms),
            ("tps", self.tps),
            ("requests_7d", self.requests_7d),
        ):
            if value is not None:
                data[key] = value
        if self.raw:
            data["raw"] = self.raw
        if self.probe_forbidden:
            data["probe_forbidden"] = True
        return data

    @classmethod
    def from_dict(cls, model, data):
        if not isinstance(data, dict):
            data = {}
        return cls(
            model=model,
            uptime=_parse_uptime(data.get("uptime"), percent=True),
            state=_parse_state(data.get("state")) or "unknown",
            raw=str(data.get("raw") or "")[:300],
            uptime_1h=_parse_uptime(data.get("uptime_1h"), percent=True),
            uptime_24h=_parse_uptime(data.get("uptime_24h"), percent=True),
            latency_ms=_parse_int(data.get("latency_ms")),
            tps=_parse_float(data.get("tps")),
            requests_7d=_parse_int(data.get("requests_7d")),
            probe_forbidden=bool(data.get("probe_forbidden")),
        )


@dataclass
class StatusReport:
    fetched_at: str = ""
    ok: bool = False
    error: str = ""
    gateway: str = "unknown"
    uptime: float | None = None
    models: dict[str, ModelStatus] = field(default_factory=dict)
    raw_excerpt: str = ""
    source: str = ""
    tps: float | None = None
    success_1h: float | None = None
    updated: int | None = None

    def to_dict(self):
        data = {
            "fetched_at": self.fetched_at,
            "ok": bool(self.ok),
            "gateway": self.gateway,
            "models": {mid: item.to_dict() for mid, item in self.models.items()},
        }
        if self.error:
            data["error"] = self.error
        if self.uptime is not None:
            data["uptime"] = self.uptime
        if self.raw_excerpt:
            data["raw_excerpt"] = self.raw_excerpt
        if self.source:
            data["source"] = self.source
        if self.tps is not None:
            data["tps"] = self.tps
        if self.success_1h is not None:
            data["success_1h"] = self.success_1h
        if self.updated is not None:
            data["updated"] = self.updated
        return data

    @classmethod
    def from_dict(cls, data):
        if not isinstance(data, dict):
            return cls()
        models = {}
        raw_models = data.get("models")
        if isinstance(raw_models, dict):
            for mid, item in raw_models.items():
                if isinstance(mid, str) and mid:
                    models[mid] = ModelStatus.from_dict(mid, item)
        return cls(
            fetched_at=str(data.get("fetched_at") or ""),
            ok=bool(data.get("ok")),
            error=str(data.get("error") or ""),
            gateway=_parse_state(data.get("gateway")) or "unknown",
            uptime=_parse_uptime(data.get("uptime"), percent=True),
            models=models,
            raw_excerpt=str(data.get("raw_excerpt") or "")[:MAX_EXCERPT],
            source=str(data.get("source") or ""),
            tps=_parse_float(data.get("tps")),
            success_1h=_parse_uptime(data.get("success_1h"), percent=True),
            updated=_parse_int(data.get("updated")),
        )


def _now():
    return datetime.now().astimezone()


def enabled():
    """Статус включён? `RB_TUI_STATUS=0` выключает опрос."""
    value = (os.environ.get(ENV_FLAG) or "").strip().lower()
    if value in OFF_WORDS:
        return False
    return bool((os.environ.get(ENV_URL) or STATUS_URL).strip())


def _network_allowed():
    """В тестах не ходим в сеть: ожидание таймаута замедляет весь прогон."""
    if (os.environ.get(ENV_FLAG) or "").strip().lower() in ("1", "true", "yes", "on"):
        return True
    return "unittest" not in sys.modules


def url():
    return (os.environ.get(ENV_URL) or STATUS_URL).strip()


def next_tick(interval=INTERVAL, now=None):
    """Ближайшая граница интервала по местным часам: 19:10, 19:20, ..."""
    now = now or _now()
    interval = max(1, int(interval))
    seconds = now.hour * 3600 + now.minute * 60 + now.second + now.microsecond / 1e6
    target = (math.floor(seconds / interval) + 1) * interval
    midnight = now.replace(hour=0, minute=0, second=0, microsecond=0)
    return midnight + timedelta(seconds=target)


def _bucket_start(moment, interval):
    """Начало текущего интервала по местным часам: 19:00, 19:10, ..."""
    interval = max(1, int(interval))
    seconds = moment.hour * 3600 + moment.minute * 60 + moment.second
    start = (seconds // interval) * interval
    return moment.replace(hour=0, minute=0, second=0, microsecond=0) \
        + timedelta(seconds=start)


def due(report, now=None, interval=INTERVAL):
    """Пора ли обновлять кеш.

    Опрос привязан к границам интервала, а не к возрасту файла: агент
    просыпается в 19:10, 19:20 и так далее, даже если прошлый ответ был
    в 19:09. Внутри одного интервала повторно в сеть не ходим.
    """
    if report is None or not report.fetched_at:
        return True
    now = now or _now()
    try:
        fetched = datetime.fromisoformat(report.fetched_at)
    except (TypeError, ValueError):
        return True
    if fetched.tzinfo is None:
        fetched = fetched.astimezone()
    age = (now - fetched).total_seconds()
    # Часы могли уйти вперёд: не блокируем опрос на сутки.
    if age < -60:
        return True
    return _bucket_start(now, interval) > fetched


def _parse_float(value):
    if value is None or isinstance(value, bool):
        return None
    try:
        number = float(str(value).replace(",", ".").strip())
    except (TypeError, ValueError):
        return None
    if not math.isfinite(number):
        return None
    return number


def _parse_int(value):
    number = _parse_float(value)
    if number is None:
        return None
    return int(number)


def _parse_uptime(value, percent=False):
    if value is None or isinstance(value, bool):
        return None
    if isinstance(value, (int, float)):
        number = float(value)
    else:
        text = str(value).replace(",", ".").strip()
        if "%" in text:
            percent = True
        match = re.search(r"\d+(?:\.\d+)?", text)
        if not match:
            return None
        number = float(match.group(0))
    # Число без процента и меньше единицы считаем долей (0.97 -> 97%).
    # Ровно 1 и значение со знаком % уже выражены в процентах.
    if not percent and 0 < number < 1:
        number *= 100
    if number < 0 or number > 100:
        return None
    return round(number, 2)


def _parse_state(value):
    if value is None:
        return None
    if isinstance(value, bool):
        return "up" if value else "down"
    text = " ".join(str(value).strip().lower().split())
    if not text:
        return None
    if text in DOWN_WORDS:
        return "down"
    if text in DEGRADED_WORDS:
        return "degraded"
    if text in UP_WORDS:
        return "up"
    # Statuspage: indicator=none/minor/major/critical.
    if text == "none":
        return "up"
    if text == "minor":
        return "degraded"
    if text in ("major", "critical"):
        return "down"
    if any(word in text for word in ("outage", "down", "unavailable", "недоступ")):
        return "down"
    if any(word in text for word in ("degraded", "partial", "slow", "сбой")):
        return "degraded"
    if any(word in text for word in ("operational", "healthy", "available", "работает")):
        return "up"
    return None


def parse_status_json(payload, fetched_at="", raw_excerpt=""):
    """Разобрать `/api/status.json` шлюза в `StatusReport`.

    Формат страницы: `overall`, `uptime: {h1, d24}` и список `models`, где у
    каждой модели есть `state`, `uptime_1h`, `uptime_24h`, `latency_ms` и
    `probe_forbidden`. Записи с `probe_forbidden` не считаем мёртвыми: это
    отказ в пробе, а не сбой модели.
    """
    report = StatusReport(fetched_at=fetched_at, source="api")
    if not isinstance(payload, dict):
        report.error = "статус API: не объект"
        return report
    overall = _parse_state(payload.get("overall"))
    if overall is None and str(payload.get("overall") or "").strip().lower() == "busy":
        overall = "degraded"
    report.gateway = overall or "unknown"
    uptime = payload.get("uptime")
    if isinstance(uptime, dict):
        report.uptime = _parse_uptime(uptime.get("d24"), percent=True)
        if report.uptime is None:
            report.uptime = _parse_uptime(uptime.get("h1"), percent=True)
    else:
        report.uptime = _parse_uptime(uptime, percent=True)
    report.updated = _parse_int(payload.get("updated"))

    for item in payload.get("models") or []:
        if not isinstance(item, dict):
            continue
        mid = str(item.get("id") or "").strip()
        if not mid:
            continue
        forbidden = bool(item.get("probe_forbidden"))
        state = _parse_state(item.get("state")) or "unknown"
        uptime_1h = _parse_uptime(item.get("uptime_1h"), percent=True)
        uptime_24h = _parse_uptime(item.get("uptime_24h"), percent=True)
        latency = _parse_int(item.get("latency_ms"))
        headline = uptime_24h if uptime_24h is not None else uptime_1h
        if forbidden:
            state = "unknown"
            headline = None
        report.models[mid] = ModelStatus(
            model=mid,
            uptime=headline,
            state=state,
            uptime_1h=uptime_1h,
            uptime_24h=uptime_24h,
            latency_ms=latency,
            probe_forbidden=forbidden,
        )

    states = [item.state for item in report.models.values()
              if item.state != "unknown"]
    if report.gateway == "unknown" and states:
        if all(state == "down" for state in states):
            report.gateway = "down"
        elif any(state in ("down", "degraded") for state in states):
            report.gateway = "degraded"
        else:
            report.gateway = "up"
    report.ok = True
    report.raw_excerpt = (raw_excerpt or "")[:MAX_EXCERPT]
    return report


def parse_usage_json(payload):
    """Разобрать `/api/usage.json`: `{mid: {tps, requests_7d, tokens_7d}}`."""
    out = {}
    if not isinstance(payload, dict):
        return out
    models = payload.get("models")
    if not isinstance(models, dict):
        return out
    for mid, item in models.items():
        if not isinstance(mid, str) or not mid or not isinstance(item, dict):
            continue
        entry = {
            "tps": _parse_float(item.get("tps_1h")),
            "requests_7d": _parse_int(item.get("requests_7d")),
            "tokens_7d": _parse_int(item.get("tokens_7d")),
        }
        if any(value is not None for value in entry.values()):
            out[mid] = entry
    return out


def merge_usage(report, usage, totals=None):
    """Добавить скорость и объёмы из `/api/usage.json` в отчёт."""
    if report is None or not usage:
        return report
    for mid, item in report.models.items():
        entry = usage.get(mid)
        if not entry:
            continue
        if entry.get("tps") is not None:
            item.tps = entry["tps"]
        if entry.get("requests_7d") is not None:
            item.requests_7d = entry["requests_7d"]
    if isinstance(totals, dict):
        report.tps = _parse_float(totals.get("tps_1h"))
        report.success_1h = _parse_uptime(totals.get("success_1h"),
                                         percent=True)
    return report


def _norm(text):
    return " ".join(re.sub(r"[^a-z0-9а-я]+", " ", str(text).lower()).split())


def _variants(mid):
    from rb_tui.utils import pretty_name

    pretty = pretty_name(mid)
    yield mid
    yield pretty
    yield mid.replace("-", " ")
    yield mid.replace("_", " ")
    yield pretty.replace(".", " ")
    if "/" in mid:
        yield mid.split("/", 1)[1]
    if mid.startswith("atr-"):
        yield mid[4:]
        yield pretty_name(mid[4:])


def _lookup(known_models):
    mapping = {}
    for mid in known_models or ():
        for variant in _variants(mid):
            key = _norm(variant)
            if key:
                mapping.setdefault(key, mid)
    return mapping


def _match_model(candidate, lookup, allow_unknown=False):
    text = str(candidate or "").strip()
    if not text:
        return None
    if "/" in text:
        provider, rest = text.split("/", 1)
        if provider in ("reformboss", "rb") and rest:
            text = rest
    key = _norm(text)
    if key in lookup:
        return lookup[key]
    if not allow_unknown:
        return None
    if not _plausible_model(text):
        return None
    return text


def _plausible_model(text):
    text = str(text or "").strip()
    if not text or len(text) > 80 or " " in text:
        return False
    low = text.lower()
    if low in BLOCKLIST:
        return False
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._:/+-]*", text):
        return False
    if not re.search(r"\d", text) and not any(ch in text for ch in "-_/:."):
        return False
    if low.endswith(("-api", "-gateway", "-status")):
        return False
    return True


def _merge_model(found, mid, uptime, state, raw=""):
    current = found.get(mid)
    if current is None:
        current = ModelStatus(model=mid)
        found[mid] = current
    if uptime is not None:
        current.uptime = uptime if current.uptime is None else min(current.uptime, uptime)
    if state and _SEVERITY.get(state, 0) >= _SEVERITY.get(current.state, 0):
        current.state = state
    if raw and not current.raw:
        current.raw = " ".join(str(raw).split())[:240]


def _first(node, keys):
    for key in keys:
        if key in node and node[key] is not None:
            return node[key]
    return None


def _walk_json(node, lookup, found, global_info, depth=0, allow_unknown=False,
               inside_model=False):
    if depth > 12:
        return
    if isinstance(node, list):
        for item in node:
            _walk_json(item, lookup, found, global_info, depth + 1,
                       allow_unknown, inside_model)
        return
    if not isinstance(node, dict):
        return

    attrs = node.get("attributes")
    if not isinstance(attrs, dict):
        attrs = {}
    candidate = _first(node, MODEL_KEYS)
    if candidate is None:
        candidate = _first(attrs, MODEL_KEYS)
    uptime = _first(node, UPTIME_KEYS)
    if uptime is None:
        uptime = _first(attrs, UPTIME_KEYS)
    state = _first(node, STATE_KEYS)
    if state is None:
        state = _first(attrs, STATE_KEYS)
    parsed_state = _parse_state(state)
    parsed_uptime = _parse_uptime(uptime)
    is_model_record = candidate is not None and (
        parsed_uptime is not None or parsed_state is not None
    )

    if depth <= 1 and not inside_model and not is_model_record:
        for key in ("uptime", "availability"):
            if key in node and global_info.get("uptime") is None:
                global_info["uptime"] = _parse_uptime(node[key])
        for key in ("status", "indicator", "state", "health"):
            value = node.get(key)
            if isinstance(value, str):
                state = _parse_state(value)
                if state:
                    global_info["gateway"] = state
            elif isinstance(value, dict) and depth == 0:
                for inner in ("indicator", "status", "description"):
                    state = _parse_state(value.get(inner))
                    if state:
                        global_info["gateway"] = state
                        break

    if candidate is not None and (parsed_uptime is not None or parsed_state):
        mid = _match_model(candidate, lookup, allow_unknown)
        if mid:
            _merge_model(found, mid, parsed_uptime, parsed_state, str(candidate))

    for key, value in node.items():
        if isinstance(value, dict):
            is_container = key in MODEL_CONTAINERS
            mid = None
            if is_container or _plausible_model(key):
                mid = _match_model(key, lookup, allow_unknown or is_container)
                inner_uptime = _first(value, UPTIME_KEYS)
                inner_state = _parse_state(_first(value, STATE_KEYS))
                inner_attrs = value.get("attributes")
                if isinstance(inner_attrs, dict):
                    if inner_uptime is None:
                        inner_uptime = _first(inner_attrs, UPTIME_KEYS)
                    if inner_state is None:
                        inner_state = _parse_state(_first(inner_attrs, STATE_KEYS))
                if mid and (_parse_uptime(inner_uptime) is not None or inner_state):
                    _merge_model(
                        found, mid, _parse_uptime(inner_uptime), inner_state, key,
                    )
            child_is_model = (inside_model or bool(mid)
                              or (not is_container and _plausible_model(key)))
            _walk_json(value, lookup, found, global_info, depth + 1,
                       allow_unknown or is_container, child_is_model)
        elif isinstance(value, list):
            _walk_json(value, lookup, found, global_info, depth + 1,
                       allow_unknown or key in MODEL_CONTAINERS, inside_model)


def _embedded_json(text):
    out = []
    for match in re.finditer(
        r'<script[^>]*(?:type="application/(?:ld\+)?json"|id="__NEXT_DATA__")'
        r'[^>]*>(.*?)</script>',
        text, re.IGNORECASE | re.DOTALL,
    ):
        raw = match.group(1).strip()
        try:
            out.append(json.loads(raw))
        except ValueError:
            continue
    return out


def _visible_text(text):
    # Закрывающий тег может быть с пробелом или атрибутами (`</script foo>`):
    # это разбор текста статуса, но лишний тег не должен протекать в проценты.
    text = re.sub(r"<script\b.*?</script[^>]*>", " ", text,
                  flags=re.IGNORECASE | re.DOTALL)
    text = re.sub(r"<style\b.*?</style[^>]*>", " ", text,
                  flags=re.IGNORECASE | re.DOTALL)
    text = re.sub(r"<[^>]+>", " ", text)
    return " ".join(html.unescape(text).split())


def _percent_near(text, start, end, limit=None):
    window_start = max(0, start - 120)
    window_end = min(len(text), end + 400, limit or len(text))
    window = text[window_start:window_end]
    matches = list(_PERCENT_RE.finditer(window))
    if not matches:
        return None
    name_start = start - window_start
    name_end = end - window_start

    def distance(match):
        # Процент после имени (в той же строке) важнее процента у соседней
        # строки до него: иначе таблица «модель | 99% | модель | 44%»
        # приписывает второй модели первый процент.
        if match.start() >= name_end - 1:
            return match.start() - name_end
        return (name_start - match.end()) + 10_000

    best = min(matches, key=distance)
    return _parse_uptime(best.group(0))


def _state_near(text):
    low = text.lower()
    for phrase in DOWN_PHRASES:
        if phrase in low:
            return "down"
    for phrase in DEGRADED_PHRASES:
        if phrase in low:
            return "degraded"
    for word in ("down", "offline", "unavailable", "недоступ", "не работает"):
        if word in low:
            return "down"
    for word in ("degraded", "partial", "сбой", "деградац"):
        if word in low:
            return "degraded"
    for phrase in UP_PHRASES:
        if phrase in low:
            return "up"
    for word in ("operational", "working", "работает", "доступн"):
        if word in low:
            return "up"
    return None


def _row_end(plain, low, end, known_models, current):
    """Позиция следующей известной модели: чтобы не читать чужую строку."""
    limit = len(plain)
    for other in known_models or ():
        if other == current:
            continue
        for variant in _variants(other):
            needle = variant.lower()
            if len(needle) < 3:
                continue
            pos = low.find(needle, end)
            if pos >= 0:
                limit = min(limit, pos)
    return limit


def _parse_text(text, known_models, found, global_info):
    plain = _visible_text(text)
    low = plain.lower()
    for mid in known_models or ():
        positions = []
        for variant in _variants(mid):
            needle = variant.lower()
            if len(needle) < 3:
                continue
            pos = low.find(needle)
            while pos >= 0:
                positions.append((pos, pos + len(needle)))
                pos = low.find(needle, pos + 1)
        if not positions:
            continue
        best_uptime = None
        best_state = None
        for start, end in positions[:20]:
            limit = _row_end(plain, low, end, known_models, mid)
            uptime = _percent_near(plain, start, end, limit)
            state = _state_near(plain[max(0, start - 40):min(end + 300, limit)])
            if uptime is not None:
                best_uptime = uptime if best_uptime is None else min(best_uptime, uptime)
            if state and _SEVERITY.get(state, 0) >= _SEVERITY.get(best_state or "unknown", 0):
                best_state = state
        if best_uptime is not None or best_state:
            _merge_model(found, mid, best_uptime, best_state, mid)

    if not known_models:
        for match in _MODEL_ROW_RE.finditer(plain):
            mid = match.group(1)
            if not _plausible_model(mid):
                continue
            _merge_model(found, mid, _parse_uptime(match.group(2), percent=True),
                         None, match.group(0))

    for keyword in ("uptime", "доступность", "availability"):
        pos = low.find(keyword)
        while pos >= 0 and global_info.get("uptime") is None:
            global_info["uptime"] = _percent_near(plain, pos, pos + len(keyword))
            pos = low.find(keyword, pos + 1)

    # Общую строку «all systems operational» читаем только когда моделей
    # на странице нет: иначе слово down в строке одной модели объявит
    # лежащим весь шлюз.
    if not found:
        state = _state_near(plain)
        if state:
            global_info["gateway"] = state


def parse(text, known_models=None):
    """Разобрать страницу статуса в `StatusReport` (без сети)."""
    lookup = _lookup(known_models)
    found = {}
    global_info = {"gateway": "unknown", "uptime": None}
    parsed = False

    try:
        data = json.loads(text)
    except (TypeError, ValueError):
        data = None
    if data is not None:
        parsed = True
        _walk_json(data, lookup, found, global_info)
    else:
        for item in _embedded_json(text):
            parsed = True
            _walk_json(item, lookup, found, global_info)
        if str(text or "").strip():
            _parse_text(text, known_models, found, global_info)
            parsed = True

    gateway = global_info.get("gateway") or "unknown"
    states = [item.state for item in found.values() if item.state != "unknown"]
    if gateway == "unknown" and states:
        if all(state == "down" for state in states):
            gateway = "down"
        elif any(state in ("down", "degraded", "maintenance") for state in states):
            gateway = "down" if all(state == "down" for state in states) else "degraded"
        else:
            gateway = "up"
    uptime = global_info.get("uptime")
    if uptime is None and found:
        values = [item.uptime for item in found.values() if item.uptime is not None]
        if values:
            uptime = round(sum(values) / len(values), 2)

    report = StatusReport(
        gateway=gateway,
        uptime=uptime,
        models=found,
        raw_excerpt=" ".join(str(text or "").split())[:MAX_EXCERPT],
    )
    if not parsed:
        report.error = "страница статуса пуста"
    else:
        report.ok = True
    return report


def _api_url(path):
    """Адрес JSON API рядом со страницей статуса (корень сайта)."""
    parts = urllib.parse.urlsplit(url())
    return urllib.parse.urlunsplit(
        (parts.scheme, parts.netloc, path, "", ""),
    )


def _fetch_text(target, timeout=TIMEOUT):
    """Скачать URL. Возвращает `(текст, ошибка)`; ошибка не бросается."""
    if not target:
        return None, "адрес статуса не задан"
    req = urllib.request.Request(
        target,
        headers={
            "User-Agent": f"rb-tui/{_version()}",
            "Accept": "application/json,text/html;q=0.9,*/*;q=0.8",
        },
    )
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            raw = resp.read(MAX_BYTES)
            charset = resp.headers.get_content_charset() or "utf-8"
            return raw.decode(charset, "replace"), None
    except urllib.error.HTTPError as exc:
        return None, f"HTTP {exc.code}"
    except urllib.error.URLError as exc:
        return None, f"сеть: {exc.reason}"
    except Exception as exc:  # noqa: BLE001 - статус не должен ронять CLI
        return None, f"{type(exc).__name__}: {exc}"


def fetch(timeout=TIMEOUT):
    """Скачать HTML страницы. Возвращает `(текст, ошибка)`."""
    return _fetch_text(url(), timeout=timeout)


def fetch_status_json(timeout=TIMEOUT):
    """Скачать `/api/status.json`. Возвращает `(payload, текст, ошибка)`."""
    text, error = _fetch_text(_api_url(STATUS_JSON_PATH), timeout=timeout)
    if text is None:
        return None, None, error
    try:
        payload = json.loads(text)
    except (TypeError, ValueError) as exc:
        return None, text, f"JSON: {type(exc).__name__}"
    if not isinstance(payload, dict):
        return None, text, "JSON: не объект"
    return payload, text, None


def fetch_usage_json(timeout=TIMEOUT):
    """Скачать `/api/usage.json`. Ошибка не критична для статуса."""
    text, error = _fetch_text(_api_url(USAGE_JSON_PATH), timeout=timeout)
    if text is None:
        return None, error
    try:
        payload = json.loads(text)
    except (TypeError, ValueError) as exc:
        return None, f"JSON: {type(exc).__name__}"
    if not isinstance(payload, dict):
        return None, "JSON: не объект"
    return payload, None


def fetch_report(timeout=TIMEOUT, known_models=None):
    """Свежий отчёт: JSON API, при неудаче - HTML страницы.

    Сначала идём в `/api/status.json`: там точные состояния, uptime и
    задержки. `/api/usage.json` дополняет их скоростью токенов. Если API
    недоступен, остаётся прежний терпимый разбор HTML.
    """
    payload, text, error = fetch_status_json(timeout=timeout)
    if payload is not None:
        report = parse_status_json(
            payload, raw_excerpt=" ".join((text or "").split())[:MAX_EXCERPT],
        )
        usage_payload, _usage_error = fetch_usage_json(timeout=timeout)
        if usage_payload is not None:
            merge_usage(
                report, parse_usage_json(usage_payload),
                totals=usage_payload.get("totals"),
            )
        return report, None

    text, html_error = fetch(timeout=timeout)
    if text is not None:
        report = parse(text, known_models=known_models)
        report.source = "html"
        return report, None
    return None, error or html_error or "нет ответа"


def _version():
    from rb_tui import __version__

    return __version__


def load():
    try:
        with open(PATH, encoding="utf-8") as handle:
            data = json.load(handle)
    except FileNotFoundError:
        return None
    except (OSError, ValueError) as exc:
        debug.warn("status", "status.json не читается", error=str(exc))
        return None
    return StatusReport.from_dict(data)


def save(report):
    try:
        utils.atomic_write(PATH, json.dumps(report.to_dict(), ensure_ascii=False, indent=2))
    except OSError as exc:
        debug.warn("status", "status.json не записан", error=str(exc))
        return False
    return True


def refresh_if_due(force=False, timeout=TIMEOUT, known_models=None, now=None):
    """Обновить кеш, если прошло 10 минут. Сеть не обязательна."""
    if not enabled():
        return None
    current = load()
    if not force and not due(current, now=now):
        return current
    if not _network_allowed():
        # Под тестами статус выключен: реальный кеш пользователя не должен
        # влиять на правки конфига в чужом прогоне.
        return None

    report, error = fetch_report(timeout=timeout, known_models=known_models)
    moment = now or _now()
    if report is None:
        previous = load()
        report = StatusReport(
            fetched_at=moment.isoformat(timespec="seconds"),
            ok=False,
            error=error or "нет ответа",
            # Последний удачный снимок остаётся в кеше: интерфейс показывает
            # его с пометкой «нет связи», а sync не делает выводов.
            gateway=previous.gateway if previous else "unknown",
            uptime=previous.uptime if previous else None,
            models=previous.models if previous else {},
            raw_excerpt=previous.raw_excerpt if previous else "",
            source=previous.source if previous else "",
            tps=previous.tps if previous else None,
            success_1h=previous.success_1h if previous else None,
            updated=previous.updated if previous else None,
        )
        save(report)
        debug.warn("status", "страница статуса недоступна", error=report.error)
        return report

    report.fetched_at = moment.isoformat(timespec="seconds")
    report.ok = True
    save(report)
    debug.event(
        "status", "статус обновлён",
        gateway=report.gateway, models=len(report.models),
        uptime=report.uptime, source=report.source or "html",
    )
    return report


def short_status(report=None):
    """Короткая строка для журнала агента."""
    report = report or load()
    if report is None:
        return "статус=нет данных"
    if not report.ok:
        return "статус=нет связи"
    gateway = {
        "up": "работает",
        "degraded": "деградация",
        "down": "недоступен",
    }.get(report.gateway, "неизвестно")
    parts = [f"статус={gateway}"]
    if report.uptime is not None:
        parts.append(f"uptime={report.uptime:g}%")
    if report.tps is not None:
        parts.append(f"tps={report.tps:g}")
    down = len(down_models(report))
    if down:
        parts.append(f"недоступно={down}")
    return " ".join(parts)


def _age_text(seconds):
    if seconds < 90:
        return f"{seconds} с назад"
    if seconds < 5400:
        return f"{seconds // 60} мин назад"
    if seconds < 172800:
        return f"{seconds // 3600} ч назад"
    return f"{seconds // 86400} дн назад"


def status_line(report=None, now=None):
    """Строка для `report`, `sync` и `agent status`."""
    report = report if report is not None else load()
    if report is None:
        return "статус шлюза: нет данных (агент обновит при следующем цикле)"
    if not report.ok:
        detail = report.error or "нет ответа"
        line = f"статус шлюза: нет связи ({detail})"
        if report.uptime is not None:
            line += f", последний uptime {report.uptime:g}%"
        return line
    gateway = {
        "up": "работает",
        "degraded": "деградация",
        "down": "недоступен",
    }.get(report.gateway, "неизвестно")
    parts = [f"статус шлюза: {gateway}"]
    if report.uptime is not None:
        parts.append(f"uptime {report.uptime:g}%")
    if report.tps is not None:
        parts.append(f"скорость {report.tps:g} t/s")
    if report.success_1h is not None:
        parts.append(f"успешность {report.success_1h:g}%")
    if report.models:
        up = len(up_models(report))
        down = len(down_models(report))
        parts.append(f"моделей {len(report.models)}")
        if up or down:
            parts.append(f"доступно {up}, недоступно {down}")
    now = now or _now()
    try:
        fetched = datetime.fromisoformat(report.fetched_at)
        if fetched.tzinfo is None:
            fetched = fetched.astimezone()
        age = max(0, int((now - fetched).total_seconds()))
        parts.append(f"обновлён {_age_text(age)}")
    except (TypeError, ValueError):
        pass
    return " · ".join(parts)


def is_down(info):
    if not isinstance(info, ModelStatus):
        return False
    if info.state == "down":
        return True
    return info.uptime is not None and info.uptime < 50


def is_up(info):
    if not isinstance(info, ModelStatus):
        return False
    if info.state == "down":
        return False
    if info.state == "up":
        return True
    if info.state in ("degraded", "maintenance"):
        return False
    return info.uptime is not None and info.uptime >= 90


def down_models(report):
    if report is None:
        return []
    return sorted(mid for mid, info in report.models.items() if is_down(info))


def up_models(report):
    if report is None:
        return []
    return sorted(mid for mid, info in report.models.items() if is_up(info))


def model_status(report, mid):
    if report is None:
        return None
    return report.models.get(mid)


def _hide_after_hours(value=None):
    """Сколько часов модель должна быть недоступна, прежде чем её прятать."""
    if value is not None:
        try:
            return max(0, float(value))
        except (TypeError, ValueError):
            return HIDE_AFTER_HOURS
    raw = os.environ.get("REFORMBOSS_STATUS_HIDE_AFTER_HOURS")
    if raw is None:
        return HIDE_AFTER_HOURS
    try:
        return max(0.0, float(raw.replace(",", ".")))
    except ValueError:
        return HIDE_AFTER_HOURS


def load_hidden():
    """Модели, спрятанные по статусу: `mid -> {since, uptime, state, hidden}`."""
    try:
        with open(HIDDEN_PATH, encoding="utf-8") as handle:
            data = json.load(handle)
    except FileNotFoundError:
        return {}
    except (OSError, ValueError) as exc:
        debug.warn("status", "status-hidden.json не читается", error=str(exc))
        return {}
    if not isinstance(data, dict):
        return {}
    out = {}
    for mid, item in data.items():
        if isinstance(mid, str) and mid and isinstance(item, dict):
            out[mid] = dict(item)
    return out


def save_hidden(state):
    try:
        utils.atomic_write(
            HIDDEN_PATH,
            json.dumps(state or {}, ensure_ascii=False, indent=2, sort_keys=True),
        )
    except OSError as exc:
        debug.warn("status", "status-hidden.json не записан", error=str(exc))
        return False
    return True


def _hours_since(value, now):
    try:
        since = datetime.fromisoformat(str(value))
    except (TypeError, ValueError):
        return None
    if since.tzinfo is None:
        since = since.astimezone()
    return (now - since).total_seconds() / 3600


def _primary(live):
    try:
        from rb_tui.setup import primary_model
    except ImportError:  # pragma: no cover - старые сборки
        return None
    try:
        return primary_model(live)
    except Exception:  # noqa: BLE001 - статус не должен ронять sync
        return None


def plan(report, live, cfg_models, state=None, now=None, hide_after_hours=None,
         keep=None):
    """Решить, кого спрятать, вернуть и не добавлять по данным статуса.

    Возвращает словарь:
    `state` - новое состояние (его сохраняет вызывающий после успешной
    правки конфига), `hide` - активные модели конфига, `restore` - ранее
    спрятанные модели, которые снова работают, `skip` - новые модели,
    которые сейчас недоступны и добавлять их рано.

    `keep` - модели, которые нельзя прятать: основная и малая модели,
    выбранные автоматически. Сеть здесь не нужна. Если отчёт не получен,
    шлюз лежит целиком или модель не упомянута на странице, ничего не
    меняем: сбой страницы не должен вычищать конфиг.
    """
    state = {mid: dict(item) for mid, item in (state or {}).items()}
    result = {"state": state, "hide": [], "restore": [], "skip": []}
    if report is None or not report.ok or report.gateway == "down":
        return result

    now = now or _now()
    after = _hide_after_hours(hide_after_hours)
    live_set = {mid for mid in (live or ()) if isinstance(mid, str)}
    cfg_set = {mid for mid in (cfg_models or ()) if isinstance(mid, str)}
    known = live_set | cfg_set
    reported = set(report.models)

    # Запись без свежих данных не копит возраст: пропала из отчёта - забыли.
    for mid in list(state):
        if mid not in reported and not state[mid].get("hidden"):
            state.pop(mid, None)
        if mid not in known:
            state.pop(mid, None)

    candidates = []
    for mid in sorted(reported & known):
        info = report.models[mid]
        if is_down(info):
            item = state.get(mid) or {
                "since": now.isoformat(timespec="seconds"),
                "hidden": False,
            }
            item["uptime"] = info.uptime
            item["state"] = info.state
            item["seen"] = now.isoformat(timespec="seconds")
            state[mid] = item
            if mid not in cfg_set:
                # Модели нет в конфиге: не добавляем, пока она недоступна.
                result["skip"].append(mid)
                continue
            if item.get("hidden"):
                if mid not in cfg_set:
                    continue
                # Модель вернули в конфиг руками: уважаем выбор и снова
                # отсчитываем срок, прежде чем прятать автоматически.
                item["hidden"] = False
                item["since"] = now.isoformat(timespec="seconds")
            hours = _hours_since(item.get("since"), now)
            if hours is not None and hours >= after:
                candidates.append(mid)
        elif is_up(info):
            item = state.pop(mid, None)
            if item and item.get("hidden") and mid not in cfg_set:
                result["restore"].append(mid)

    primary = _primary(live)
    protected = set(keep or ())
    if primary:
        protected.add(primary)
    hide = []
    for mid in candidates:
        if mid in protected:
            continue
        if len(cfg_set - set(hide)) <= 1:
            # Последнюю активную модель не прячем: без неё конфиг пуст.
            break
        hide.append(mid)
    for mid in hide:
        state[mid]["hidden"] = True
    result["hide"] = hide
    return result
