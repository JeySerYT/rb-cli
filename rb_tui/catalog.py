"""Единая точка получения каталога: API или локальный кеш ИИШКО IDE.

`auto` сначала пробует IDE-кеш (без сети и без ключа), а если его нет -
падает обратно на `GET /v1/models`. Явный `ide` не ходит в сеть вообще.
"""

from rb_tui import debug, ide
from rb_tui.api import fetch_catalog

SOURCES = ("auto", "api", "ide")


def fetch(source="auto", base=None, key=None, ide_cache=None):
    """Вернуть `(models, owned, error, meta, details)`.

    `models` - отсортированные идентификаторы, как у `api.fetch_catalog`.
    `details` - расширенные записи (имя, контекст, модальности), нужные для
    выгрузки конфигов другим агентам. `meta["source"]` показывает, откуда
    взят каталог.
    """
    source = (source or "auto").strip().lower()
    if source not in SOURCES:
        debug.warn("catalog", f"неизвестный источник: {source}")
        return None, None, f"неизвестный источник каталога: {source}", None, None

    ide_err = None
    if source in ("auto", "ide"):
        details, meta, err = ide.load_catalog(ide_cache)
        if details is not None:
            models = [model["id"] for model in details]
            owned = {model["id"]: model["provider"] for model in details}
            return models, owned, None, meta, details
        if source == "ide":
            debug.warn("catalog", f"IDE-кеш недоступен: {err}")
            return None, None, err, None, None
        ide_err = err

    if not key:
        suffix = f"; {ide_err}" if ide_err else ""
        debug.warn("catalog", f"нет ключа и IDE-кеша{suffix}")
        return None, None, f"нет apiKey для источника api{suffix}", None, None

    models, owned, err = fetch_catalog(base, key)
    if models is None:
        if ide_err:
            err = f"{err}; {ide_err}"
        debug.error("catalog", f"каталог по API недоступен: {err}")
        return None, None, err, None, None

    details = [
        {
            "id": mid,
            "name": mid,
            "provider": owned.get(mid, "unknown"),
            "context_window": None,
            "max_tokens": None,
            "input": [],
            "base_url": None,
            "reasoning": False,
        }
        for mid in models
    ]
    meta = {"source": "api", "path": None, "mtime": None, "age_seconds": None,
            "fetched_at": None}
    return models, owned, None, meta, details
