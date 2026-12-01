"""Каталог моделей из локального кеша ИИШКО IDE.

IDE (`iishko-ide`) хранит последний удачный список моделей шлюза в
`models-cache.json` под `<IISHKO_HOME>/<userdata|dev>/iishko/`. Файл
read-only: здесь нет ни ключей, ни device-токена, только каталог, поэтому
его можно разбирать без сети и без API-ключа.

Формат кеша: `{ "<cache-key>": { "fetchedAt": ms, "models": [Model...] } }`.
Дополнительно принимаем выгрузку обычного `GET /v1/models` (`{"data": [...]}`),
чтобы `--ide-cache` можно было указать на сохранённый JSON.
"""

import json
import os
import time

IDE_HOME_ENV = "IISHKO_HOME"
IDE_CACHE_ENV = "RB_TUI_IDE_CACHE"
# Кеш с полным каталогом весит десятки килобайт; потолок защищает от
# случайного `--ide-cache` на огромный файл.
MAX_CACHE_BYTES = 32 * 1024 * 1024
STATE_DIRS = ("userdata", "dev")


def _home(home=None):
    return os.path.expanduser("~") if home is None else home


def _expand(path, home):
    path = os.path.expandvars(path)
    if path == "~":
        return home
    if path.startswith("~/") or path.startswith("~\\"):
        return os.path.join(home, path[2:])
    if path.startswith("~"):
        return os.path.expanduser(path)
    return path


def ide_home(env=None, home=None):
    """Корень данных ИИШКО IDE: `IISHKO_HOME` или `~/.iishko-ide`."""
    env = os.environ if env is None else env
    home = _home(home)
    explicit = (env.get(IDE_HOME_ENV) or "").strip()
    if explicit:
        return _expand(explicit, home)
    return os.path.join(home, ".iishko-ide")


def cache_candidates(env=None, home=None):
    """Возможные пути `models-cache.json` в порядке приоритета."""
    env = os.environ if env is None else env
    home = _home(home)
    explicit = (env.get(IDE_CACHE_ENV) or "").strip()
    if explicit:
        path = _expand(explicit, home)
        if os.path.isdir(path):
            return [
                os.path.join(path, "iishko", "models-cache.json"),
                os.path.join(path, "models-cache.json"),
            ]
        return [path]

    base = ide_home(env, home)
    return [
        os.path.join(base, state, "iishko", "models-cache.json")
        for state in STATE_DIRS
    ]


def _mtime(path):
    try:
        return os.path.getmtime(path)
    except OSError:
        return -1


def discover_cache(env=None, home=None):
    """Первый существующий кеш; при нескольких берём самый свежий."""
    env = os.environ if env is None else env
    existing = [path for path in cache_candidates(env, home) if os.path.isfile(path)]
    if not existing:
        return None
    return max(existing, key=_mtime)


def _read_json(path):
    with open(path, "rb") as f:
        raw = f.read(MAX_CACHE_BYTES + 1)
    if len(raw) > MAX_CACHE_BYTES:
        raise ValueError(f"файл больше {MAX_CACHE_BYTES // (1024 * 1024)} МБ")
    return json.loads(raw.decode("utf-8-sig"))


def _positive_int(value):
    if isinstance(value, bool):
        return None
    if isinstance(value, int) and value > 0:
        return value
    return None


def _normalize(item, fallback_provider="iishko"):
    """Одна запись каталога → компактный словарь или None."""
    if not isinstance(item, dict):
        return None
    mid = item.get("id")
    if not isinstance(mid, str):
        return None
    mid = mid.strip()
    if not mid or len(mid) > 200:
        return None
    name = item.get("name")
    if not isinstance(name, str) or not name.strip():
        name = mid
    provider = item.get("provider")
    if not isinstance(provider, str) or not provider.strip():
        provider = item.get("owned_by")
    if not isinstance(provider, str) or not provider.strip():
        provider = fallback_provider
    modalities = item.get("input") or item.get("input_modalities")
    inputs = []
    if isinstance(modalities, list):
        inputs = [m for m in modalities if m in ("text", "image")]
    base_url = item.get("baseUrl") or item.get("base_url")
    return {
        "id": mid,
        "name": name.strip(),
        "provider": provider.strip(),
        "context_window": _positive_int(item.get("contextWindow") or item.get("context_length")),
        "max_tokens": _positive_int(item.get("maxTokens") or item.get("max_output_tokens")),
        "input": inputs,
        "base_url": base_url if isinstance(base_url, str) else None,
        "reasoning": bool(item.get("reasoning")),
    }


def _cache_entries(payload):
    """Достать записи `{fetchedAt, models}` из любого поддерживаемого формата."""
    if isinstance(payload, list):
        return [{"fetchedAt": None, "models": payload}]
    if not isinstance(payload, dict):
        return []

    data = payload.get("data")
    if isinstance(data, list):
        # Выгрузка `GET /v1/models`.
        return [{"fetchedAt": None, "models": data}]

    models = payload.get("models")
    if isinstance(models, list):
        return [{"fetchedAt": payload.get("fetchedAt"), "models": models}]

    entries = []
    for value in payload.values():
        if not isinstance(value, dict):
            continue
        items = value.get("models")
        if isinstance(items, list):
            entries.append({"fetchedAt": value.get("fetchedAt"), "models": items})
    return entries


def parse_catalog(payload):
    """Разобрать JSON кеша IDE или выгрузки API.

    Возвращает `(details, fetched_at)`; при дублях выигрывает запись с более
    свежим `fetchedAt`, иначе последняя встреченная.
    """
    best = {}
    fetched_at = None
    for entry in _cache_entries(payload):
        stamp = entry.get("fetchedAt")
        if not isinstance(stamp, (int, float)) or isinstance(stamp, bool):
            stamp = None
        if stamp is not None and (fetched_at is None or stamp > fetched_at):
            fetched_at = stamp
        for item in entry.get("models") or []:
            parsed = _normalize(item)
            if parsed is None:
                continue
            previous = best.get(parsed["id"])
            if previous is None or (stamp or 0) >= previous[0]:
                best[parsed["id"]] = (stamp or 0, parsed)
    details = [value[1] for value in best.values()]
    details.sort(key=lambda model: model["id"].lower())
    return details, fetched_at


def load_catalog(path=None, env=None, home=None):
    """Прочитать каталог из кеша IDE.

    Возвращает `(details, meta, error)`. `meta` содержит путь, время правки
    файла и `fetchedAt` из кеша. Ключи и device-токены не читаются никогда.
    """
    env = os.environ if env is None else env
    home = _home(home)
    target = _expand(path, home) if path else discover_cache(env, home)
    if not target:
        searched = ", ".join(cache_candidates(env, home))
        return None, None, f"кеш IDE не найден (искал: {searched})"
    if not os.path.isfile(target):
        return None, None, f"кеш IDE не найден: {target}"

    try:
        payload = _read_json(target)
        details, fetched_at = parse_catalog(payload)
    except (OSError, ValueError, json.JSONDecodeError) as e:
        return None, None, f"не смог разобрать {target}: {type(e).__name__}"

    if not details:
        return None, None, f"в {target} нет моделей"

    mtime = _mtime(target)
    meta = {
        "source": "ide",
        "path": target,
        "mtime": mtime if mtime >= 0 else None,
        "age_seconds": max(0, int(time.time() - mtime)) if mtime >= 0 else None,
        "fetched_at": fetched_at,
    }
    return details, meta, None
