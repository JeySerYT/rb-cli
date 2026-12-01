"""ReformBoss API: получение каталога, управление ключом."""

import json
import os
import re
import urllib.error
import urllib.request

from rb_tui.utils import check_url


def api_key(settings):
    key = settings.get("apiKey", "")
    m = re.match(r"\{file:(.+)\}", key or "")
    if m:
        path = os.path.expanduser(m.group(1))
        if not os.path.isfile(path):
            return None
        # Блокнот сохраняет UTF-8 с BOM: без utf-8-sig BOM уедет в заголовок.
        with open(path, encoding="utf-8-sig") as f:
            return f.read().strip()
    # OpenCode поддерживает {env:VAR}: не дублируем секрет в конфиге.
    m = re.match(r"\{env:([A-Za-z_][A-Za-z0-9_]*)\}", key or "")
    if m:
        return (os.environ.get(m.group(1)) or "").strip() or None
    return key


def http_json(url, key, data=None, timeout=25):
    url = check_url(url)
    headers = {"Authorization": "Bearer " + key, "Content-Type": "application/json"}
    req = urllib.request.Request(url, data=data, headers=headers)
    # Схема проверена check_url выше: file:// сюда не попадёт.
    # nosemgrep
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        return json.loads(resp.read())


def fetch_catalog(base, key):
    """Получить список моделей из каталога API."""
    try:
        data = http_json(base.rstrip("/") + "/models", key, timeout=20)
        items = [
            m for m in (data.get("data") or [])
            if isinstance(m, dict) and isinstance(m.get("id"), str) and m["id"]
        ]
        models = sorted(m["id"] for m in items)
        owned = {m["id"]: m.get("owned_by", "unknown") for m in items}
        return models, owned, None
    except urllib.error.HTTPError as e:
        return None, None, f"HTTP {e.code}"
    except Exception as e:
        return None, None, type(e).__name__
