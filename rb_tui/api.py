import json
import os
import re
import urllib.error
import urllib.request

from rb_tui import __version__, debug, utils
from rb_tui.utils import check_url

DEFAULT_BASE = "https://api.reformboss.com/v1"
USER_AGENT = f"rb-tui/{__version__}"


def base_and_key(settings):
    """baseURL и ключ: конфиг → переменные окружения → сохранённый ключ.

    Одна точка правды для CLI и фонового агента. `--key` и `--base-url`
    попадают сюда через переменные окружения, поэтому работают для любой
    команды, а не только для `--setup`.
    """
    base = (
        settings.get("baseURL")
        or os.environ.get("REFORMBOSS_API_BASE_URL")
        or DEFAULT_BASE
    )
    key = (
        api_key(settings)
        or (os.environ.get("REFORMBOSS_API_KEY") or "").strip()
        or utils.load_stored_key()
    )
    return base.rstrip("/"), key or None


def api_key(settings):
    key = settings.get("apiKey", "")
    m = re.match(r"\{file:(.+)\}", key or "")
    if m:
        path = os.path.expanduser(m.group(1))
        if not os.path.isfile(path):
            return None
        # Блокнот сохраняет UTF-8 с BOM: без utf-8-sig BOM уедет в заголовок.
        try:
            with open(path, encoding="utf-8-sig") as f:
                return f.read().strip()
        except (OSError, UnicodeDecodeError) as exc:
            debug.warn("api", "файл ключа не читается", error=str(exc))
            return None
    # OpenCode поддерживает {env:VAR}: не дублируем секрет в конфиге.
    m = re.match(r"\{env:([A-Za-z_][A-Za-z0-9_]*)\}", key or "")
    if m:
        return (os.environ.get(m.group(1)) or "").strip() or None
    return key


def http_json(url, key, data=None, timeout=25):
    url = check_url(url)
    headers = {
        "Authorization": "Bearer " + key,
        "Content-Type": "application/json",
        "User-Agent": USER_AGENT,
    }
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
