"""Выбор основной и малой модели по каталогу и статусу шлюза.

Порядок предпочтений не задаёт конкретную модель навсегда: каталог ReformBoss
меняется каждый день. Модуль считает очки по семейству (DeepSeek в приоритете),
классу модели (pro/opus/max умнее flash/lite), свежему uptime, задержке и
скорости токенов из `/api/usage.json`. Модели со статусом `down` и записи с
`probe_forbidden` не выбираются: это либо сбой, либо отказ в пробе.

`rank` - чистая функция без сети. Ей достаточно `StatusReport`, который
`status_page.refresh_if_due` уже положил в кеш, поэтому выбор работает и в
фоновом агенте, и в `rb-tui sync`, и в `rb-tui models`.
"""

from dataclasses import dataclass
import os

# Семейства: DeepSeek - осознанный приоритет пользователя, остальные
# отсортированы по силе модели. Числа - базовые очки, не проценты.
FAMILY = (
    ("deepseek", 52),
    ("claude", 42),
    ("gpt", 40),
    ("kimi", 36),
    ("qwen", 32),
    ("glm", 30),
    ("minimax", 24),
    ("gemini", 22),
    ("mimo", 18),
    ("fh", 12),
    ("ovh", 10),
)
DEEPSEEK_BONUS = 22
# Класс модели внутри семейства: pro/opus/max - умнее, flash - быстрее.
CLASS_SMART = ("pro", "opus", "max", "ultra", "397b", "70b", "235b")
CLASS_NORMAL = ("sonnet", "sol", "astra", "luna", "terra", "prime", "carbon",
                "hydrogen", "argon", "ember")
CLASS_FAST = ("flash", "fast", "highspeed", "turbo", "lite", "mini", "nano",
              "small", "9b", "27b", "30b", "26b", "24b")
SMALL_HINTS = CLASS_FAST
SMART_HINTS = CLASS_SMART

# `deepseek-v4.1-flash-1017` - свежий снимок: чуть выше обычного flash.
SNAPSHOT_BONUS = 8
# Статус: up важнее любых теоретических очков, down не выбираем.
UP_BONUS = 45.0
DEGRADED_PENALTY = -40.0
UNKNOWN_REPORTED_PENALTY = -10.0
UNKNOWN_UNREPORTED_PENALTY = -28.0
# Скорость и задержка: tps ограничен, чтобы 90 t/s не перекрывали ум.
TPS_WEIGHT = 0.6
TPS_CAP = 60.0
UPTIME_WEIGHT = 0.25
LATENCY_BONUS = 20.0
LATENCY_MS_PER_POINT = 1000.0


@dataclass
class Candidate:
    """Одна модель с очками и объяснением выбора."""

    model: str
    score: float = 0.0
    quality: float = 0.0
    state: str = "unknown"
    uptime: float | None = None
    tps: float | None = None
    latency_ms: int | None = None
    probe_forbidden: bool = False
    reason: str = ""

    def to_dict(self):
        data = {
            "model": self.model,
            "score": round(self.score, 1),
            "state": self.state,
        }
        for key, value in (
            ("uptime", self.uptime),
            ("tps", self.tps),
            ("latency_ms", self.latency_ms),
        ):
            if value is not None:
                data[key] = value
        if self.reason:
            data["reason"] = self.reason
        return data


def _ids(models):
    out = []
    for item in models or ():
        mid = item.get("id") if isinstance(item, dict) else item
        if isinstance(mid, str) and mid:
            out.append(mid)
    return out


def _norm(mid):
    return mid.lower().replace("_", "-")


def _family(mid):
    low = _norm(mid)
    for needle, bonus in FAMILY:
        if needle in low:
            return needle, bonus
    return "", 6


def _class_bonus(mid):
    low = _norm(mid)
    if any(hint in low for hint in CLASS_SMART):
        return 30.0
    # flash/fast и размеры - быстрые, но не самые умные.
    if any(hint in low for hint in CLASS_FAST):
        return 8.0
    if any(hint in low for hint in CLASS_NORMAL):
        return 22.0
    return 16.0


def _quality(mid):
    _name, family = _family(mid)
    quality = float(family)
    low = _norm(mid)
    if "deepseek" in low:
        quality += DEEPSEEK_BONUS
    quality += _class_bonus(mid)
    if "1017" in low:
        quality += SNAPSHOT_BONUS
    return quality


def _model_status(report, mid):
    if report is None:
        return None
    return (getattr(report, "models", None) or {}).get(mid)


def _candidate(mid, report=None):
    info = _model_status(report, mid)
    state = getattr(info, "state", "unknown") if info else "unknown"
    uptime = getattr(info, "uptime", None) if info else None
    uptime_1h = getattr(info, "uptime_1h", None) if info else None
    tps = getattr(info, "tps", None) if info else None
    latency = getattr(info, "latency_ms", None) if info else None
    forbidden = bool(getattr(info, "probe_forbidden", False)) if info else False
    quality = _quality(mid)
    score = quality
    reason = ""

    if info is None:
        score += UNKNOWN_UNREPORTED_PENALTY
        reason = "нет статуса"
    elif forbidden:
        return Candidate(
            model=mid, score=-1.0, quality=quality, state="forbidden",
            uptime=uptime, tps=tps, latency_ms=latency,
            probe_forbidden=True, reason="проба запрещена",
        )
    elif state == "up":
        score += UP_BONUS
        reason = "тест прошёл"
    elif state == "degraded":
        score += DEGRADED_PENALTY
        reason = "деградация"
    elif state == "down":
        reason = "недоступна"
    else:
        # unknown без явного отказа: смотрим на свежий uptime, если он есть.
        probe = uptime_1h if uptime_1h is not None else uptime
        if probe is not None and probe >= 90:
            score += UP_BONUS * 0.5
            reason = "тесты идут"
        else:
            score += UNKNOWN_REPORTED_PENALTY
            reason = "статус неясен"

    probe_uptime = uptime
    if probe_uptime is None:
        probe_uptime = getattr(info, "uptime_1h", None) if info else None
    if probe_uptime is not None:
        score += max(0.0, min(100.0, probe_uptime)) * UPTIME_WEIGHT
    if tps is not None:
        score += max(0.0, min(TPS_CAP, tps)) * TPS_WEIGHT
    if latency is not None:
        score += max(0.0, LATENCY_BONUS - latency / LATENCY_MS_PER_POINT)
    return Candidate(
        model=mid, score=score, quality=quality, state=state,
        uptime=uptime, tps=tps, latency_ms=latency,
        probe_forbidden=forbidden, reason=reason,
    )


def rank(models, report=None, usage=None, include_down=False):
    """Отсортировать модели по пригодности. `usage` оставлен для совместимости.

    `report` - `status_page.StatusReport`; скорость уже слита в `ModelStatus`,
    поэтому отдельный словарь `usage` нужен только старым вызовам.
    """
    rows = []
    for mid in _ids(models):
        row = _candidate(mid, report)
        if row.state == "forbidden":
            continue
        if row.state == "down" and not include_down:
            continue
        rows.append(row)
    rows.sort(key=lambda item: (-item.score, item.model))
    return rows


def _small_candidate(mid, report=None):
    base = _candidate(mid, report)
    if base.state == "forbidden" or base.state == "down":
        return base
    low = _norm(mid)
    score = 0.0
    if any(hint in low for hint in SMALL_HINTS):
        score += 30.0
    if "deepseek" in low:
        score += 18.0
    if any(hint in low for hint in SMART_HINTS):
        score -= 25.0
    tps = base.tps if base.tps is not None else 0.0
    score += min(TPS_CAP, tps) * 2.0
    if base.uptime is not None:
        score += base.uptime * 0.3
    if base.state == "up":
        score += 20.0
    elif base.state == "degraded":
        score -= 20.0
    score += base.quality * 0.2
    return Candidate(
        model=mid, score=score, quality=base.quality, state=base.state,
        uptime=base.uptime, tps=base.tps, latency_ms=base.latency_ms,
        probe_forbidden=base.probe_forbidden,
        reason=base.reason,
    )


def _pinned(name):
    value = (os.environ.get(name) or "").strip()
    if "/" in value:
        value = value.split("/", 1)[1]
    return value or None


def _pinned_usable(mid, report):
    info = _model_status(report, mid)
    if info is None:
        return True
    if getattr(info, "probe_forbidden", False):
        return False
    if getattr(info, "state", "unknown") in ("down", "forbidden"):
        return False
    uptime = getattr(info, "uptime", None)
    return uptime is None or uptime >= 50


def choose(models, report=None, usage=None):
    """Вернуть `(основная, малая)`. Обе - из переданного каталога.

    `REFORMBOSS_MODEL` фиксирует основную модель, `REFORMBOSS_SMALL_MODEL` -
    малую. Значения с префиксом `reformboss/` тоже принимаются.
    """
    ids = _ids(models)
    if not ids:
        return None, None
    rows = rank(ids, report, usage)
    if not rows:
        # Весь каталог лежит: лучше не трогать ссылки, чем выбрать мёртвую.
        return None, None

    pinned = _pinned("REFORMBOSS_MODEL")
    if pinned in ids and _pinned_usable(pinned, report):
        primary = pinned
    else:
        primary = rows[0].model
    if primary is None:
        return None, None

    small_pinned = _pinned("REFORMBOSS_SMALL_MODEL")
    if small_pinned in ids and _pinned_usable(small_pinned, report):
        small = small_pinned
    else:
        small_rows = [_small_candidate(mid, report) for mid in ids]
        small_rows = [row for row in small_rows
                      if row.state not in ("down", "forbidden")]
        small_rows.sort(key=lambda item: (-item.score, item.model))
        small = small_rows[0].model if small_rows else primary
    return primary, small


def explain(models, report=None, limit=10, include_down=False):
    """Строки для `rb-tui models`: место, модель, статус, tps и очки."""
    rows = rank(models, report, include_down=include_down)
    lines = []
    for index, row in enumerate(rows[:max(1, limit)], start=1):
        bits = [f"{index:>2}.", f"{row.model:<32}", f"{row.state:<9}"]
        if row.uptime is not None:
            bits.append(f"uptime {row.uptime:5.1f}%")
        if row.tps is not None:
            bits.append(f"{row.tps:5.1f} t/s")
        if row.latency_ms is not None:
            bits.append(f"{row.latency_ms / 1000:5.1f} с")
        bits.append(f"очки {row.score:5.1f}")
        if row.reason:
            bits.append(row.reason)
        lines.append("  ".join(bits))
    return lines
