import json
import os
import shutil
import sys
from datetime import datetime

try:
    import tomllib
except ImportError:  # Python 3.10
    try:
        import tomli as tomllib
    except ImportError:
        tomllib = None

from rb_tui import agents, catalog, paths, utils
from rb_tui.utils import atomic_write, g, r, y, dim, bold

KEY_ENVS = (
    "REFORMBOSS_API_KEY",
    "IISHKO_API_KEY",
    "REFORMBOSS_DIRECT_API_KEY",
)
DEFAULT_BASE = "https://api.reformboss.com/v1"
# Предпочтительный порядок основной модели без статуса: сначала разумные
# дефолты шлюза. С живым статусом модель выбирает `rb_tui.picker` по uptime,
# скорости и классу, а этот список остаётся запасным вариантом.
PRIMARY_PREFS = (
    "deepseek-v4.1-flash-1017",
    "deepseek-v4.1-flash",
    "deepseek-v4-1-flash",
    "deepseek-v4-flash",
    "deepseek-v4-pro",
)
# V2-пакет провайдера живёт рядом с рендером, чтобы не дублировать строку.
OPENCODE_PACKAGE = agents.OPENCODE_PACKAGE


def resolve_key(explicit=None, env=None, settings=None):
    """Вернуть `(ключ, откуда)`; первый найденный источник выигрывает."""
    if explicit and explicit.strip():
        return explicit.strip(), "--key"
    if settings:
        from rb_tui.api import api_key
        found = api_key(settings)
        if found:
            return found, "конфиг OpenCode"
    env = os.environ if env is None else env
    for name in KEY_ENVS:
        value = (env.get(name) or "").strip()
        if value:
            return value, f"переменная {name}"
    stored = utils.load_stored_key()
    if stored:
        return stored, "сохранённый ключ rb-tui"
    return None, None


def resolve_base(explicit=None, settings=None, env=None):
    env = os.environ if env is None else env
    base = (
        (explicit or "").strip()
        or (settings or {}).get("baseURL")
        or (env.get("REFORMBOSS_API_BASE_URL") or "").strip()
        or DEFAULT_BASE
    )
    return base.rstrip("/")


def primary_model(models, report=None):
    """Идентификатор основной модели: по статусу, затем по названию.

    С живым отчётом статуса выбор делает `rb_tui.picker`: DeepSeek в
    приоритете, но мёртвые модели и записи с запретом пробы отбрасываются.
    Без отчёта остаётся старый порядок предпочтений, чтобы `setup` и экспорт
    не зависели от сети.
    """
    ids = [m["id"] if isinstance(m, dict) else str(m) for m in models or []]
    if not ids:
        return None
    if report is not None and getattr(report, "ok", False):
        from rb_tui import picker

        chosen, _small = picker.choose(ids, report)
        if chosen:
            return chosen
    for wanted in PRIMARY_PREFS:
        if wanted in ids:
            return wanted
    for needle in ("pro", "flash"):
        for mid in ids:
            if needle in mid.lower():
                return mid
    return ids[0]


def _skip_comment(text, i):
    if text.startswith("//", i):
        end = text.find("\n", i)
        return len(text) if end < 0 else end
    end = text.find("*/", i + 2)
    return len(text) if end < 0 else end + 2


def _string_end(text, i):
    """Индекс закрывающей кавычки строки, начинающейся в i."""
    j, n = i + 1, len(text)
    while j < n:
        if text[j] == "\\":
            j += 2
            continue
        if text[j] == '"':
            return j
        j += 1
    return None


def _value_end(text, start):
    """Индекс сразу после значения, начинающегося в start."""
    from rb_tui.config import _scan_balanced

    n = len(text)
    if start >= n:
        return None
    ch = text[start]
    if ch in "{[":
        end = _scan_balanced(text, start)
        return None if end is None else end + 1
    if ch == '"':
        end = _string_end(text, start)
        return None if end is None else end + 1
    i = start
    while i < n:
        c = text[i]
        if c in " \t\r\n":
            i += 1
            continue
        if c in ",}]":
            return i
        if text.startswith("//", i) or text.startswith("/*", i):
            i = _skip_comment(text, i)
            continue
        i += 1
    return n


def scan_jsonc(text):
    """`(открывающая, закрывающая, ключи верхнего уровня, комментарии)`.

    Ключи верхнего уровня - `{имя: (начало, конец значения)}`. None, если
    текст не похож на JSON-объект.
    """
    n = len(text)
    i, depth = 0, 0
    root_open = root_close = None
    members, comments = {}, []
    while i < n:
        ch = text[i]
        if ch in " \t\r\n":
            i += 1
            continue
        if text.startswith("//", i) or text.startswith("/*", i):
            end = _skip_comment(text, i)
            comments.append((i, end))
            i = end
            continue
        if ch == '"':
            end = _string_end(text, i)
            if end is None:
                return None
            k = end + 1
            while True:
                while k < n and text[k] in " \t\r\n":
                    k += 1
                if k < n and (text.startswith("//", k) or text.startswith("/*", k)):
                    k = _skip_comment(text, k)
                    continue
                break
            if depth == 1 and k < n and text[k] == ":":
                v = k + 1
                while True:
                    while v < n and text[v] in " \t\r\n":
                        v += 1
                    if v < n and (text.startswith("//", v) or text.startswith("/*", v)):
                        v = _skip_comment(text, v)
                        continue
                    break
                v_end = _value_end(text, v)
                if v_end is not None:
                    members[text[i + 1:end]] = (v, v_end)
            i = end + 1
            continue
        if ch in "{[":
            if depth == 0:
                root_open = i
            depth += 1
            i += 1
            continue
        if ch in "}]":
            if depth == 1:
                root_close = i
            depth = max(0, depth - 1)
            i += 1
            continue
        i += 1
    if root_open is None:
        return None
    return root_open, root_close, members, comments


def _comments(text):
    spans, i, n, ins = [], 0, len(text), False
    while i < n:
        ch = text[i]
        if ins:
            if ch == "\\":
                i += 2
                continue
            if ch == '"':
                ins = False
            i += 1
            continue
        if ch == '"':
            ins = True
            i += 1
            continue
        if text.startswith("//", i) or text.startswith("/*", i):
            end = _skip_comment(text, i)
            spans.append((i, end))
            i = end
            continue
        i += 1
    return spans


def _last_significant(text, comments):
    by_end = {end: start for start, end in comments}
    i = len(text)
    while i > 0:
        j = i - 1
        if text[j] in " \t\r\n":
            i = j
            continue
        if i in by_end:
            i = by_end[i]
            continue
        return j
    return None


def insert_member(text, open_idx, close_idx, member_text):
    """Вставить `member_text` последним членом объекта text[open_idx:close_idx]."""
    inner = text[open_idx + 1:close_idx]
    sig = _last_significant(inner, _comments(inner))
    if sig is None:
        body = inner
    elif inner[sig] == ",":
        body = inner
    else:
        body = inner[:sig + 1] + "," + inner[sig + 1:]
    body = body.rstrip(" \t\r\n")
    line_start = text.rfind("\n", open_idx, close_idx)
    close_ind = ""
    if line_start >= 0:
        tail = text[line_start + 1:close_idx]
        close_ind = tail[:len(tail) - len(tail.lstrip(" \t"))]
    ind = close_ind + "  "
    block = body + "\n" + ind + member_text + "\n" + close_ind
    return text[:open_idx + 1] + block + text[close_idx:]


def _container_key(members):
    if "providers" in members:
        return "providers"
    if "provider" in members:
        return "provider"
    return None


def _fix_model_refs(text, live, primary, small=None, force=False):
    """Переписать model/small_model, если они указывают на пропавшую модель.

    `force=True` ставит выбранные модели даже поверх живых: так работает
    автоматический выбор лучшей модели. Чужого провайдера не трогаем.
    """
    targets = {"model": primary, "small_model": small or primary}
    for key in ("model", "small_model"):
        scan = scan_jsonc(text)
        if not scan:
            return text
        members = scan[2]
        span = members.get(key)
        if not span:
            continue
        start, end = span
        try:
            value = json.loads(text[start:end])
        except (ValueError, TypeError):
            continue
        if not isinstance(value, str):
            continue
        if "/" in value:
            provider_id, model_id = value.split("/", 1)
            if provider_id != "reformboss":
                # Чужого провайдера не трогаем: его модели не в нашем каталоге.
                continue
        else:
            model_id = value
        target = targets.get(key) or primary
        if not target:
            continue
        if not force and model_id in live:
            continue
        if model_id == target:
            continue
        fixed = "reformboss/" + target if "/" in value else target
        text = text[:start] + json.dumps(fixed) + text[end:]
    return text


def merge_provider(raw, base, key, details):
    """Вернуть `(новый_текст, основная_модель)` для конфига OpenCode."""
    from rb_tui.config import _scan_balanced

    live = [model["id"] for model in details]
    if not live:
        raise ValueError("каталог пуст")
    primary = primary_model(live)
    text = _fix_model_refs(raw, set(live), primary)

    scan = scan_jsonc(text)
    if not scan:
        raise ValueError("конфиг не похож на JSON-объект")
    root_open, root_close, members, _ = scan

    provider_obj = {
        "settings": {"baseURL": base, "apiKey": key},
        "models": {model["id"]: {"name": model["name"]} for model in details},
    }
    container = _container_key(members)
    exists = container is not None
    if container is None:
        # Новый конфиг - сразу в формате OpenCode V2: providers + package.
        # Старый ключ provider оставляем пользователям как есть, чтобы не
        # переписывать чужой рабочий файл без спроса.
        container = "providers"
    if container == "providers":
        # package и name есть только у V2; в устаревшем provider это мусор.
        provider_obj = {
            "name": "ReformBoss",
            "package": OPENCODE_PACKAGE,
            **provider_obj,
        }
    if not exists:
        block = json.dumps(
            {container: {"reformboss": provider_obj}}, indent=2, ensure_ascii=False,
        )
        new_text = insert_member(text, root_open, root_close, block[1:-1].strip())
    elif text[members[container][0]] != "{":
        raise ValueError(f"{container} в конфиге - не объект")
    else:
        open_idx = members[container][0]
        close_idx = _scan_balanced(text, open_idx)
        if close_idx is None:
            raise ValueError(f"не нашёл конец блока {container}")
        inner_scan = scan_jsonc(text[open_idx:close_idx + 1])
        inner_members = inner_scan[2] if inner_scan else {}
        if "reformboss" in inner_members:
            # Провайдер уже есть: заменяем значение, иначе получится дубль ключа.
            start, end = inner_members["reformboss"]
            start, end = start + open_idx, end + open_idx
            existing = json.loads(utils.strip_jsonc(text[start:end]))
            if not isinstance(existing, dict):
                existing = {}
            if container == "providers":
                existing.setdefault("name", "ReformBoss")
                existing.setdefault("package", OPENCODE_PACKAGE)
            existing["settings"] = {"baseURL": base, "apiKey": key}
            existing["models"] = {model["id"]: {"name": model["name"]} for model in details}
            options = existing.get("options")
            if isinstance(options, dict):
                options["baseURL"] = base
                options["apiKey"] = key
            line_start = text.rfind("\n", 0, start) + 1
            prefix = text[line_start:start]
            ind = prefix[:len(prefix) - len(prefix.lstrip(" \t"))]
            block = json.dumps(existing, indent=2, ensure_ascii=False)
            block = block.replace("\n", "\n" + ind)
            new_text = text[:start] + block + text[end:]
        else:
            member = json.dumps(
                {"reformboss": provider_obj}, indent=2, ensure_ascii=False,
            )[1:-1].strip()
            new_text = insert_member(text, open_idx, close_idx, member)

    if not utils.parse_ok(new_text):
        raise ValueError("правка сломала JSON, файл не тронут")
    return new_text, primary


def _merge_env(raw, env_block):
    """Добавить переменные в блок `env` настроек Claude Code."""
    from rb_tui.config import _scan_balanced

    scan = scan_jsonc(raw)
    if not scan:
        raise ValueError("файл не похож на JSON-объект")
    root_open, root_close, members, _ = scan
    if "env" in members and raw[members["env"][0]] == "{":
        open_idx = members["env"][0]
        close_idx = _scan_balanced(raw, open_idx)
        if close_idx is None:
            raise ValueError("не нашёл конец блока env")
        pairs = ",\n".join(
            f'{json.dumps(k, ensure_ascii=False)}: {json.dumps(v, ensure_ascii=False)}'
            for k, v in env_block.items()
        )
        return insert_member(raw, open_idx, close_idx, pairs)
    block = '"env": ' + json.dumps(env_block, indent=2, ensure_ascii=False)
    return insert_member(raw, root_open, root_close, block)


def _read_text(path):
    with open(path, encoding="utf-8-sig") as f:
        return f.read()


def _backup(path):
    stamp = datetime.now().strftime("%Y%m%d-%H%M%S")
    target = f"{path}.bak-{stamp}"
    shutil.copy2(path, target)
    return target


def _ok(target, message):
    return f"  {g('OK')}  {target:<9} {message}"


def _warn(target, message):
    return f"  {y('..')}  {target:<9} {message}"


def _snippet_dir():
    return os.path.join(utils.CACHE, "agent-configs")


def detect_agents(env=None, home=None):
    """Множество агентов, которые похожи на установленные на машине."""
    env = os.environ if env is None else env
    home = os.path.expanduser("~") if home is None else home
    found = set()

    def has_file(*parts):
        return os.path.isfile(os.path.join(*parts))

    def has_dir(*parts):
        return os.path.isdir(os.path.join(*parts))

    if any(has_file(p) for p in paths.candidate_files(None, env, home)) or shutil.which("opencode"):
        found.add("opencode")
    if has_dir(home, ".claude") or shutil.which("claude"):
        found.add("claude")
    if has_dir(home, ".codex") or shutil.which("codex"):
        found.add("codex")
    if has_dir(home, ".continue"):
        found.add("continue")
    if has_file(home, ".aider.conf.yml") or shutil.which("aider"):
        found.add("aider")

    local = (env.get("LOCALAPPDATA") or "").strip()
    cursor_paths = [
        os.path.join(local, "Programs", "cursor", "Cursor.exe"),
        os.path.join(local, "Programs", "Cursor", "Cursor.exe"),
        os.path.join(home, ".cursor"),
    ]
    if any(p and (os.path.isfile(p) or os.path.isdir(p)) for p in cursor_paths) \
            or shutil.which("cursor"):
        found.add("cursor")

    ext_roots = [
        os.path.join(home, ".vscode", "extensions"),
        os.path.join(home, ".vscode-insiders", "extensions"),
        os.path.join(home, ".cursor", "extensions"),
        os.path.join(home, ".vscode-oss", "extensions"),
    ]
    markers = {
        "cline": ("saoudrizwan.claude-dev", "cline"),
        "roo": ("rooveterinaryinc.roo-cline", "roo-code"),
        "kilo": ("kilocode.kilo-code", "kilo-code"),
    }
    for root in ext_roots:
        try:
            names = os.listdir(root)
        except OSError:
            continue
        lowered = [name.lower() for name in names]
        for target, needles in markers.items():
            if any(any(needle in name for needle in needles) for name in lowered):
                found.add(target)
    return found


def install_opencode(details, base, key, dry_run=False, env=None, home=None):
    path = paths.discover_config(None, env, home)
    if not os.path.isfile(path):
        payload = {
            "$schema": "https://opencode.ai/config.json",
            "providers": {
                "reformboss": {
                    "name": "ReformBoss",
                    "package": OPENCODE_PACKAGE,
                    "settings": {"baseURL": base, "apiKey": key},
                    "models": {m["id"]: {"name": m["name"]} for m in details},
                },
            },
            "model": "reformboss/" + primary_model(details),
        }
        text = json.dumps(payload, indent=2, ensure_ascii=False) + "\n"
        if dry_run:
            return [_ok("opencode", f"создать {path} (dry-run)")], path
        atomic_write(path, text)
        return [_ok("opencode", f"создан {path}")], path

    try:
        merged, primary = merge_provider(_read_text(path), base, key, details)
    except ValueError as e:
        return [_warn("opencode", f"{path}: {e}")], path
    if dry_run:
        return [_ok("opencode", f"{path}: обновить провайдера (dry-run)")], path
    bak = _backup(path)
    atomic_write(path, merged)
    return [
        _ok("opencode", f"{path}"),
        dim(f"        модель: reformboss/{primary}, бэкап: {os.path.basename(bak)}"),
    ], path


def install_claude(details, base, key, dry_run=False, env=None, home=None):
    path = os.path.join(home, ".claude", "settings.json")
    primary = primary_model(details)
    env_block = {
        "ANTHROPIC_BASE_URL": base,
        "ANTHROPIC_AUTH_TOKEN": key,
    }
    if primary:
        env_block["ANTHROPIC_MODEL"] = primary
    if os.path.isfile(path):
        try:
            merged = _merge_env(_read_text(path), env_block)
            if not utils.parse_ok(merged):
                raise ValueError("правка сломала JSON")
            if not dry_run:
                _backup(path)
                atomic_write(path, merged)
        except (ValueError, OSError) as e:
            return [_warn("claude", f"{path}: {e}")], path
    else:
        if not dry_run:
            atomic_write(path, json.dumps({"env": env_block}, indent=2,
                                          ensure_ascii=False) + "\n")
    lines = [
        _ok("claude", f"{path} (dry-run)" if dry_run else path),
        dim("        Claude Code ждёт Anthropic-совместимый шлюз; для "
            "OpenAI-совместимого нужен прокси вроде claude-code-router"),
    ]
    return lines, path


def install_codex(details, base, dry_run=False, env=None, home=None):
    path = os.path.join(home, ".codex", "config.toml")
    if not os.path.isfile(path):
        text = agents.render("codex", details, base, None, primary_model(details))
        if not dry_run:
            atomic_write(path, text)
        return [_ok("codex", f"{path} (dry-run)" if dry_run else f"создан {path}")], path

    existing = _read_text(path)
    if "model_providers.reformboss" in existing:
        return [_ok("codex", f"{path}: провайдер уже настроен")], path
    tail = "\n" + agents.codex_tables(
        agents._models(details), base.rstrip("/"),
    )
    candidate = existing.rstrip("\n") + "\n" + tail
    if tomllib is not None:
        try:
            tomllib.loads(candidate)
        except tomllib.TOMLDecodeError as e:
            return [_warn("codex", f"{path}: дозапись сломает TOML ({e})")], path
    if not dry_run:
        _backup(path)
        atomic_write(path, candidate)
    return [
        _ok("codex", f"{path} (dry-run)" if dry_run else f"{path}: добавлены таблицы"),
        dim('        ключ берётся из REFORMBOSS_API_KEY'),
    ], path


def install_continue(details, base, key, dry_run=False, env=None, home=None):
    path = os.path.join(home, ".continue", "config.yaml")
    if not os.path.isfile(path):
        text = agents.render("continue", details, base, key, primary_model(details))
        if not dry_run:
            atomic_write(path, text)
        return [_ok("continue", f"{path} (dry-run)" if dry_run else f"создан {path}")], path
    return _write_snippet(
        "continue", details, base, key, dry_run,
        f"допиши блок models в {path}",
    )


def install_aider(details, base, key, dry_run=False, env=None, home=None):
    path = os.path.join(home, ".aider.conf.yml")
    if not os.path.isfile(path):
        text = agents.render("aider", details, base, key, primary_model(details))
        if not dry_run:
            atomic_write(path, text)
        return [_ok("aider", f"{path} (dry-run)" if dry_run else f"создан {path}")], path
    return _write_snippet(
        "aider", details, base, key, dry_run,
        f"перенеси строки из фрагмента в {path}",
    )


def _write_snippet(target, details, base, key, dry_run, instruction):
    text = agents.render(target, details, base, key, primary_model(details))
    path = os.path.join(_snippet_dir(), f"reformboss.{target}{agents.extension(target)}")
    if not dry_run:
        atomic_write(path, text)
    return [
        _ok(target, f"{path} (dry-run)" if dry_run else f"фрагмент: {path}"),
        dim(f"        {instruction}"),
    ], path


def install_snippet(target, details, base, key, dry_run=False, env=None, home=None):
    hints = {
        "cline": "Cline -> Settings -> API Provider: OpenAI Compatible, поля из фрагмента",
        "roo": "Roo Code -> Providers -> OpenAI Compatible, поля из фрагмента",
        "kilo": "Kilo Code -> Providers -> OpenAI Compatible, поля из фрагмента",
        "cursor": "Cursor -> Settings -> Models -> OpenAI API (значения из фрагмента)",
        "openai": "любой OpenAI-совместимый агент: baseURL, apiKey, model",
    }
    return _write_snippet(
        target, details, base, key, dry_run,
        hints.get(target, "перенеси значения в настройки агента"),
    )


INSTALLERS = {
    "opencode": install_opencode,
    "claude": install_claude,
    "codex": install_codex,
    "continue": install_continue,
    "aider": install_aider,
    "cline": install_snippet,
    "roo": install_snippet,
    "kilo": install_snippet,
    "cursor": install_snippet,
    "openai": install_snippet,
}


def _select_targets(requested, env, home):
    if requested:
        names = [name for name in requested if name in agents.TARGETS]
        if "all" in requested or not names:
            return list(agents.TARGETS)
        return names
    detected = detect_agents(env, home)
    ordered = [name for name in agents.TARGETS if name in detected]
    if not ordered:
        # Совсем пустая машина: хотя бы OpenCode, ради которого rb-tui и живёт.
        return ["opencode"]
    return ordered


def run(key=None, base_url=None, agents=None, dry_run=False,
        settings=None, env=None, home=None, out=None):
    """Выполнить настройку. Возвращает `(строки вывода, код возврата)`."""
    out = sys.stdout if out is None else out
    settings = settings or {}
    env = os.environ if env is None else env
    home = os.path.expanduser("~") if home is None else home

    def say(line=""):
        print(line, file=out)
        lines.append(line)

    lines = []
    say(bold("  НАСТРОЙКА rb-tui"))
    say()

    resolved, source = resolve_key(key, env, settings)
    if not resolved:
        if sys.stdin.isatty():
            try:
                resolved = input("  Вставь API-ключ ReformBoss: ").strip()
            except (EOFError, KeyboardInterrupt):
                resolved = ""
            source = "ввод вручную" if resolved else None
        if not resolved:
            say(r("  ключ не найден: укажи --key, переменную REFORMBOSS_API_KEY "
                  "или запусти из терминала"))
            return lines, 1

    base = resolve_base(base_url, settings, env)
    say(dim(f"  ключ: {source}   шлюз: {base}"))

    models, _owned, err, _meta, details = catalog.fetch("api", base, resolved)
    if models is None:
        say(r(f"  ключ не принят: {err}"))
        return lines, 1
    if not models:
        say(r("  каталог пуст: шлюз вернул 0 моделей"))
        return lines, 1
    say(g(f"  ключ рабочий, каталог: {len(models)} моделей"))
    say()

    if not dry_run:
        utils.save_stored_key(resolved)
        say(dim("  ключ сохранён в кеш rb-tui (rb-tui будет брать его автоматически)"))
        say()

    targets = _select_targets(agents, env, home)
    detected = detect_agents(env, home)
    say(bold(f"  АГЕНТЫ ({len(targets)})"))
    for target in targets:
        note = "" if target in detected else dim("  [не найден, поставлен по запросу]")
        installer = INSTALLERS[target]
        chunk, _path = installer(details, base, resolved, dry_run=dry_run,
                                 env=env, home=home)
        for line in chunk:
            say(line)
        if note:
            say("       " + note)
    say()

    say(dim("  проверка после настройки: rb-tui doctor"))
    if not dry_run:
        say(dim("  вернуть бэкапы: удалить файлы рядом с конфигом с суффиксом .bak-*"))
    return lines, 0


def doctor(settings=None, env=None, home=None, out=None):
    """Проверить ключ, каталог и конфиги агентов. Возвращает код возврата."""
    out = sys.stdout if out is None else out
    settings = settings or {}
    env = os.environ if env is None else env
    home = os.path.expanduser("~") if home is None else home
    problems = 0

    def say(line=""):
        print(line, file=out)

    say(bold("  ДИАГНОСТИКА rb-tui"))
    say()

    resolved, source = resolve_key(None, env, settings)
    if resolved:
        say(f"  {g('OK')}  ключ: {source}")
    else:
        say(f"  {r('!!')}  ключ не найден (rb-tui setup)")
        problems += 1

    base = resolve_base(None, settings, env)
    say(f"  ..  шлюз: {base}")
    live = set()
    if resolved:
        models, _owned, err, _meta, _details = catalog.fetch("api", base, resolved)
        if models is None:
            say(f"  {r('!!')}  каталог: {err}")
            problems += 1
        elif not models:
            say(f"  {r('!!')}  каталог пуст: шлюз вернул 0 моделей")
            problems += 1
        else:
            say(f"  {g('OK')}  каталог: {len(models)} моделей")
            live = set(models)

    stored = utils.load_stored_key()
    say(f"  {'OK' if stored else '..'}  сохранённый ключ: "
        f"{utils.stored_key_file() if stored else 'нет'}")
    say()

    config_path = paths.discover_config(None, env, home)
    say(bold("  OPENCODE"))
    if not os.path.isfile(config_path):
        say(f"  {y('!!')}  {config_path} нет: rb-tui setup создаст его")
    else:
        try:
            raw = _read_text(config_path)
            scan = scan_jsonc(raw)
            if not scan:
                raise ValueError("не JSON-объект")
            members = scan[2]
            container = _container_key(members)
            if not container:
                say(f"  {y('!!')}  {config_path}: нет провайдера reformboss")
                problems += 1
            else:
                data = json.loads(utils.strip_jsonc(raw))
                prov = (data.get(container) or {}).get("reformboss") or {}
                count = len(prov.get("models") or {})
                say(f"  {g('OK')}  {container}.reformboss: {count} моделей")
                if live:
                    stale = [m for m in (prov.get("models") or {}) if m not in live]
                    if stale:
                        say(f"  {y('!!')}  {len(stale)} моделей нет в каталоге: "
                            f"{', '.join(stale[:5])}" + (" ..." if len(stale) > 5 else ""))
                        problems += 1
                for key_name in ("model", "small_model"):
                    value = data.get(key_name)
                    if not isinstance(value, str):
                        continue
                    model_id = value.split("/", 1)[-1]
                    if live and model_id not in live:
                        say(f"  {y('!!')}  {key_name} = {value} - модели нет в каталоге")
                        problems += 1
        except (ValueError, OSError) as e:
            say(f"  {r('!!')}  {config_path}: {e}")
            problems += 1

    say()
    say(bold("  ДРУГИЕ АГЕНТЫ"))
    checks = {
        "claude": os.path.join(home, ".claude", "settings.json"),
        "codex": os.path.join(home, ".codex", "config.toml"),
        "continue": os.path.join(home, ".continue", "config.yaml"),
        "aider": os.path.join(home, ".aider.conf.yml"),
    }
    detected = detect_agents(env, home)
    for target in agents.targets():
        if target == "opencode":
            continue  # у OpenCode своя секция выше
        snippet = os.path.join(_snippet_dir(),
                              f"reformboss.{target}{agents.extension(target)}")
        path = checks.get(target)
        if path and os.path.isfile(path):
            say(f"  {g('OK')}  {target:<9} {path}")
        elif os.path.isfile(snippet):
            say(f"  {g('OK')}  {target:<9} фрагмент: {snippet}")
        elif target in detected:
            say(f"  {y('..')}  {target:<9} найден, но не настроен "
                f"(rb-tui setup --agent {target})")
        else:
            say(f"  {dim('--')}  {target:<9} не найден")
    say()
    if problems:
        say(r(f"  проблем: {problems}. Исправление: rb-tui setup"))
    else:
        say(g("  всё настроено"))
    return 1 if problems else 0
