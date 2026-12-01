"""Выгрузка каталога ReformBoss в форматы других агентов.

Модуль не трогает чужие конфиги сам: он только собирает готовый фрагмент.
Пользователь копирует его в нужное место (или указывает путь, тогда файл
пишется атомарно). Так же безопаснее: у Cline/Roo/Kilo состояние живёт в
SQLite VS Code, а не в предсказуемом JSON.
"""

import json
import os

from rb_tui.utils import atomic_write

# ключ → (подпись, расширение по умолчанию)
TARGETS = {
    "opencode": ("OpenCode (opencode.json / opencode.jsonc)", ".json"),
    "claude": ("Claude Code (~/.claude/settings.json)", ".json"),
    "codex": ("Codex CLI (~/.codex/config.toml)", ".toml"),
    "continue": ("Continue (~/.continue/config.yaml)", ".yaml"),
    "cline": ("Cline (OpenAI Compatible profile)", ".json"),
    "roo": ("Roo Code (OpenAI Compatible profile)", ".json"),
    "kilo": ("Kilo Code (OpenAI Compatible profile)", ".json"),
    "cursor": ("Cursor (custom OpenAI base URL)", ".txt"),
    "aider": ("aider (.aider.conf.yml)", ".yaml"),
    "openai": ("любой OpenAI-совместимый агент", ".json"),
}


def targets():
    return list(TARGETS)


def label(target):
    return TARGETS.get(target, (target, ".txt"))[0]


def extension(target):
    return TARGETS.get(target, (target, ".txt"))[1]


def _models(details):
    """Нормализовать details → список словарей с id/name/контекстом."""
    result = []
    for item in details or []:
        if isinstance(item, str):
            result.append({
                "id": item, "name": item, "context_window": None,
                "max_tokens": None, "input": [], "provider": "iishko",
                "reasoning": False,
            })
            continue
        if not isinstance(item, dict) or not str(item.get("id") or "").strip():
            continue
        mid = str(item["id"]).strip()
        inputs = item.get("input") or []
        if not isinstance(inputs, list):
            inputs = []
        result.append({
            "id": mid,
            "name": str(item.get("name") or mid),
            "context_window": item.get("context_window"),
            "max_tokens": item.get("max_tokens"),
            "input": inputs,
            "provider": item.get("provider") or "iishko",
            "reasoning": bool(item.get("reasoning")),
        })
    result.sort(key=lambda model: model["id"].lower())
    unique = []
    seen = set()
    for model in result:
        if model["id"] in seen:
            continue
        seen.add(model["id"])
        unique.append(model)
    return unique


def _pick(models, primary=None):
    if not models:
        return None
    if primary:
        for model in models:
            if model["id"] == primary:
                return model
    return models[0]


def _key(api_key):
    return (api_key or "${REFORMBOSS_API_KEY}").strip()


def _json(payload):
    return json.dumps(payload, indent=2, ensure_ascii=False) + "\n"


def _toml_string(value):
    return json.dumps(str(value), ensure_ascii=False)


def _yaml_string(value):
    # JSON-строка - валидная YAML-строка, включая кавычки и экранирование.
    return json.dumps(str(value), ensure_ascii=False)


def _render_opencode(models, base_url, api_key):
    provider = {
        "settings": {
            "baseURL": base_url,
            "apiKey": api_key,
        },
        "models": {
            model["id"]: {"name": model["name"]}
            for model in models
        },
    }
    return _json({"providers": {"reformboss": provider}})


def _render_claude(models, base_url, api_key, primary):
    main = _pick(models, primary)
    small = None
    if main:
        for model in models:
            if model["id"] != main["id"] and "flash" in model["id"].lower():
                small = model
                break
    env = {
        "ANTHROPIC_BASE_URL": base_url,
        "ANTHROPIC_AUTH_TOKEN": api_key,
    }
    if main:
        env["ANTHROPIC_MODEL"] = main["id"]
    if small:
        env["ANTHROPIC_SMALL_FAST_MODEL"] = small["id"]
    return _json({"env": env})


def codex_tables(models, base_url):
    """Только таблицы провайдера и профилей: для дозаписи в config.toml.

    Верхние ключи `model_provider` и `model` сюда не входят: если дописать их
    после таблиц, они попадут внутрь последней таблицы и станут невалидны.
    """
    lines = [
        "[model_providers.reformboss]",
        'name = "ReformBoss"',
        f"base_url = {_toml_string(base_url)}",
        'env_key = "REFORMBOSS_API_KEY"',
        'wire_api = "chat"',
    ]
    for model in models:
        lines += [
            "",
            f"[profiles.{_toml_string(model['id'])}]",
            f"model = {_toml_string(model['id'])}",
            'model_provider = "reformboss"',
        ]
    return "\n".join(lines) + "\n"


def _render_codex(models, base_url, primary):
    main = _pick(models, primary)
    main_id = _toml_string(main["id"]) if main else '""'
    header = [
        'model_provider = "reformboss"',
        f"model = {main_id}",
        "",
    ]
    return "\n".join(header) + "\n" + codex_tables(models, base_url)


def _render_continue(models, base_url, api_key, primary):
    main = _pick(models, primary)
    # Continue берёт первую модель из списка как основную.
    ordered = ([main] if main else []) + [m for m in models if m is not main]
    lines = [
        "name: ReformBoss",
        "version: 0.0.1",
        "schema: v1",
        "models:",
    ]
    for model in ordered:
        lines += [
            f"  - name: {_yaml_string(model['name'])}",
            "    provider: openai",
            f"    model: {_yaml_string(model['id'])}",
            f"    apiBase: {_yaml_string(base_url)}",
            f"    apiKey: {_yaml_string(api_key)}",
            "    roles: [chat, edit, apply]",
        ]
    return "\n".join(lines) + "\n"


def _render_openai_profile(target, models, base_url, api_key, primary):
    """Профиль «OpenAI Compatible» для Cline/Roo/Kilo (поля их настроек)."""
    main = _pick(models, primary)
    payload = {
        "apiProvider": "openai",
        "openAiBaseUrl": base_url,
        "openAiApiKey": api_key,
        "openAiModelId": main["id"] if main else "",
        "openAiModelIds": [model["id"] for model in models],
    }
    if main:
        info = {
            "maxTokens": main["max_tokens"],
            "contextWindow": main["context_window"],
            "supportsImages": "image" in (main["input"] or []),
            "supportsPromptCache": False,
        }
        payload["openAiModelInfo"] = {
            key: value for key, value in info.items() if value is not None
        }
    return _json(payload)


def _render_cursor(models, base_url, api_key, primary):
    """У Cursor нет файла конфига: отдаём точные значения для настроек."""
    main = _pick(models, primary)
    ids = ", ".join(model["id"] for model in models)
    return "\n".join([
        "Cursor -> Settings -> Models -> OpenAI API:",
        f"  Override OpenAI Base URL: {base_url}",
        f"  OpenAI API Key: {api_key}",
        f"  Model: {main['id'] if main else ''}",
        f"  Add custom models: {ids}",
        "",
    ])


def _render_aider(models, base_url, api_key, primary):
    main = _pick(models, primary)
    weak = None
    for model in models:
        if main and model["id"] != main["id"] and "flash" in model["id"].lower():
            weak = model
            break
    lines = [
        f"openai-api-base: {_yaml_string(base_url)}",
        f"openai-api-key: {_yaml_string(api_key)}",
    ]
    if main:
        lines.append(f"model: {_yaml_string('openai/' + main['id'])}")
    if weak:
        lines.append(f"weak-model: {_yaml_string('openai/' + weak['id'])}")
    return "\n".join(lines) + "\n"


def _render_openai(models, base_url, api_key, primary):
    main = _pick(models, primary)
    return _json({
        "baseURL": base_url,
        "apiKey": api_key,
        "model": main["id"] if main else "",
        "models": [model["id"] for model in models],
        "modelInfo": {
            model["id"]: {
                "name": model["name"],
                "contextWindow": model["context_window"],
                "maxTokens": model["max_tokens"],
            }
            for model in models
        },
    })


def render(target, details, base_url, api_key=None, primary=None):
    """Собрать фрагмент конфига для одного агента."""
    target = (target or "").strip().lower()
    if target not in TARGETS:
        raise ValueError(f"неизвестный агент: {target}")
    models = _models(details)
    if not models:
        raise ValueError("каталог пуст")
    if primary and not any(model["id"] == primary for model in models):
        raise ValueError(f"модели {primary} нет в каталоге")
    base_url = (base_url or "https://api.reformboss.com/v1").rstrip("/")
    if api_key:
        key = api_key.strip()
    elif target == "opencode":
        # OpenCode сам подставляет переменную окружения в apiKey.
        key = "{env:REFORMBOSS_API_KEY}"
    else:
        key = _key(None)

    if target == "opencode":
        return _render_opencode(models, base_url, key)
    if target == "claude":
        return _render_claude(models, base_url, key, primary)
    if target == "codex":
        return _render_codex(models, base_url, primary)
    if target == "continue":
        return _render_continue(models, base_url, key, primary)
    if target == "cursor":
        return _render_cursor(models, base_url, key, primary)
    if target in ("cline", "roo", "kilo"):
        return _render_openai_profile(target, models, base_url, key, primary)
    if target == "aider":
        return _render_aider(models, base_url, key, primary)
    return _render_openai(models, base_url, key, primary)


def render_all(details, base_url, api_key=None, primary=None):
    """Собрать фрагменты для всех агентов: `{target: text}`."""
    return {
        target: render(target, details, base_url, api_key, primary)
        for target in TARGETS
    }


def write_output(text, path):
    """Записать фрагмент в файл (атомарно) или вернуть его для stdout."""
    if not path:
        return text
    atomic_write(os.path.abspath(os.path.expanduser(path)), text)
    return path


def write_many(rendered, path=None):
    """Записать несколько фрагментов: либо в каталог, либо в один файл."""
    if not path:
        chunks = []
        for target, text in rendered.items():
            chunks.append(f"# === {target} ({label(target)}) ===\n{text}")
        return "\n".join(chunks)
    resolved = os.path.abspath(os.path.expanduser(path))
    if len(rendered) == 1 and not os.path.isdir(resolved):
        return write_output(next(iter(rendered.values())), resolved)
    if os.path.isfile(resolved):
        raise ValueError(
            f"{resolved} - файл, а для нескольких агентов нужен каталог"
        )
    os.makedirs(resolved, exist_ok=True)
    written = []
    for target, text in rendered.items():
        destination = os.path.join(resolved, f"reformboss.{target}{extension(target)}")
        atomic_write(destination, text)
        written.append(destination)
    return "\n".join(written)
