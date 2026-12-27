import json
import re
import time
import urllib.error
import urllib.request

from rb_tui import __version__, guard
from rb_tui.utils import check_url

USER_AGENT = f"rb-tui/{__version__}"


def _stderr_isatty():
    """Живой ли stderr. Без этого \r-прогресс мусорит в пайпах и CI."""
    import sys

    try:
        return bool(sys.stderr and sys.stderr.isatty())
    except Exception:
        return False


# Ошибки, означающие «API заметил зондирование / лимит ключа», а не смерть модели.
THROTTLE_WORDS = (
    "catalog_probe_detected",
    "token_concurrency_limit",
    "concurrency_limit",
    "rate_limit",
    "rate limit",
    "too many requests",
    "429",
    "quota",
    "temporarily blocked",
    "probe detected",
)

# Явный детект зондирования: это блокировка ключа, а не лимит одной модели.
# Такой ответ останавливает весь прогон и уводит пробы в cooldown.
HARD_BLOCK_WORDS = (
    "catalog_probe_detected",
    "probe detected",
    "temporarily blocked",
)

# Обычный rate limit: модель пробуем несколько раз, потом пропускаем.
# Одна залипшая модель не должна валить проверку остальных.
RATE_ATTEMPTS = 3
RATE_PAUSE = 3.0

PROBE_PROMPT = (
    "Расскажи о себе в пяти предложениях. Пиши связным текстом, "
    "без списков, заголовков и Markdown."
)
# Короткий ответ вроде «1 2 3 ... 20» даёт скачущий TPS: несколько токенов
# тонут в сетевой задержке. Пяти предложений хватает, чтобы замер был
# устойчивым, но проба остаётся дешёвой.
PROBE_MAX_TOKENS = 400


class ProbeThrottled(Exception):
    """API включил защиту. Прогон надо остановить, модели не виноваты."""

    def __init__(self, msg, results=None):
        super().__init__(msg)
        self.msg = msg
        self.results = results or []


# Ответы, которые формально прошли по протоколу, но для пользователя пусты.
REASONING_ONLY_MSG = "только reasoning, ответа нет"
EMPTY_ANSWER_MSG = "пустой ответ"
# Ошибки апстрима: модель числится живой на странице статуса, но шлюз
# говорит, что провайдер недоступен. Это тоже «странный» ответ.
UPSTREAM_DOWN_WORDS = (
    "upstream_model_unavailable",
    "upstream_unavailable",
    "do_request_failed",
)


def weird_reason(status, msg=""):
    """Почему ответ модели странный, или пустая строка."""
    if status == "NO" and msg in (REASONING_ONLY_MSG, EMPTY_ANSWER_MSG):
        return msg
    low = (msg or "").lower()
    if status == "ERR" and any(w in low for w in UPSTREAM_DOWN_WORDS):
        return f"ошибка апстрима: {msg}"
    return ""


def is_throttle_error(msg):
    low = (msg or "").lower()
    return any(w in low for w in THROTTLE_WORDS)


def is_hard_block(msg):
    """Похоже ли на детект зондирования: тогда останавливаем весь прогон."""
    low = (msg or "").lower()
    return any(w in low for w in HARD_BLOCK_WORDS)


def probe_with_metrics(base, key, model, retries=1):
    """Тест доступности модели + замер TTFT, TTS, total_time, tokens.

    Транзиентные 5xx/таймауты повторяем. Явный детект зондирования отдаём
    наверх сразу: это блокировка ключа. Обычный rate limit - не приговор
    модели: пробуем её RATE_ATTEMPTS раз, а если не отпустило, возвращаем
    SKIP, чтобы прогон проверил остальные модели.
    """
    retry_words = ("502", "503", "504", "timeout", "timed out", "overload",
                   "busy", "connection reset", "connection refused",
                   "connection aborted", "remote end closed")
    attempt = 0
    rate_tries = 0
    while True:
        status, ttft, tts, tot, tokens, fp, msg = _probe_once(base, key, model)
        if status == "OK":
            _telemetry_probe(model, status, ttft, tot, tokens)
            return status, ttft, tts, tot, tokens, fp, msg
        if status == "THROTTLE":
            if is_hard_block(msg):
                _telemetry_probe(model, status, ttft, tot, tokens)
                return status, ttft, tts, tot, tokens, fp, msg
            rate_tries += 1
            if rate_tries < RATE_ATTEMPTS:
                time.sleep(RATE_PAUSE)
                continue
            _telemetry_probe(model, "SKIP", ttft, tot, tokens)
            return "SKIP", None, None, tot, 0, "", msg
        low = msg.lower()
        # Сетевые сбои приходят как NO (URLError, timeout) или ERR (5xx):
        # и то, и другое временное и стоит повторить. Пустой ответ модели
        # сюда не попадает: его текст не содержит слов повтора.
        retryable = status in ("ERR", "NO") and any(w in low for w in retry_words)
        if retryable and attempt < retries:
            attempt += 1
            time.sleep(2.0 * attempt)
            continue
        _telemetry_probe(model, status, ttft, tot, tokens)
        return status, ttft, tts, tot, tokens, fp, msg


def _telemetry_probe(model, status, ttft, total, tokens):
    """Замер в анонимную очередь, если телеметрия включена.

    msg ошибки API сюда не попадает: только имя модели, статус и числа.
    """
    from rb_tui import telemetry

    telemetry.record("probe", model=model, status=status, ttft=ttft,
                     tps=effective_tps({"total": total, "tokens": tokens,
                                        "ttft": ttft}),
                     total=total, tokens=tokens)


def probe_all(base, key, models, delay=None, budget=None, progress=False):
    """Последовательный прогон маленькими порциями с паузой и джиттером.

    - delay по умолчанию из guard.DEFAULT_DELAY (3 сек).
    - budget ограничивает число запросов за прогон; список моделей лучше
      готовить через guard.pick_targets().
    - при явном детекте зондирования выбрасывает ProbeThrottled с уже
      собранными результатами, чтобы вызывающий не записал их как «мёртвые»;
    - обычный rate limit даёт статус SKIP: модель пропускаем, прогон идёт
      дальше.
    """
    import sys as _sys

    delay = guard.DEFAULT_DELAY if delay is None else delay
    if budget is not None:
        models = list(models)[:budget]

    results = []
    total = len(models)
    # Прогресс с \r имеет смысл только в живом терминале: в пайпе и CI он
    # оставляет мусор из пробелов и стёртых строк.
    progress = bool(progress) and _stderr_isatty()
    for i, m in enumerate(models):
        status, ttft, tts, tot, tokens, fp, msg = probe_with_metrics(base, key, m)
        if status == "THROTTLE":
            if progress:
                _sys.stderr.write("\r" + " " * 40 + "\r")
                _sys.stderr.flush()
            raise ProbeThrottled(msg, results)
        results.append((m, status, ttft, tts, tot, tokens, fp, msg))
        if progress:
            _sys.stderr.write(f"\r  проверено {i + 1}/{total}...")
            _sys.stderr.flush()
        if i < total - 1:
            time.sleep(guard.jitter(delay))
    if progress:
        _sys.stderr.write("\r" + " " * 40 + "\r")
        _sys.stderr.flush()
    return results


def _probe_once(base, key, model, stream=True):
    """Один запрос к модели. Возвращает кортеж (status, ttft, tts, total,
    tokens, fp, msg) – совместимый формат для CLI и тестов."""
    prompt = PROBE_PROMPT
    r = stream_request(base, key, model, prompt, max_tokens=PROBE_MAX_TOKENS,
                       stream=stream)
    return (r["status"], r["ttft"], r["tts"], r["total"], r["tokens"],
            r["fp"], r["msg"])


def stream_request(base, key, model, prompt, max_tokens=200, stream=True,
                   timeout=60, include_usage=True):
    """Один запрос к модели. Возвращает словарь с метриками и текстом ответа.

    TTFT – время до первого контент-чанка, TTS – до второго.
    Для нестримингового ответа TTS/TPS не вычисляются: замерять там нечего.
    `include_usage` просит шлюз прислать точное число completion_tokens:
    без него TPS считается по числу SSE-чанков и врёт.
    """
    payload = {
        "model": model,
        "messages": [{"role": "user", "content": prompt}],
        "max_tokens": max_tokens,
    }
    if stream:
        payload["stream"] = True
        if include_usage:
            payload["stream_options"] = {"include_usage": True}
    body = json.dumps(payload).encode()
    headers = {
        "Authorization": "Bearer " + key,
        "Content-Type": "application/json",
        "User-Agent": USER_AGENT,
    }
    url = check_url(base.rstrip("/") + "/chat/completions")
    req = urllib.request.Request(url, data=body, headers=headers)

    start = time.monotonic()
    try:
        # Схема проверена check_url выше: file:// сюда не попадёт.
        # nosemgrep
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            ctype = resp.headers.get("Content-Type", "")
            if "text/event-stream" in ctype:
                meta = {}
                ttft, tts, total, tokens, chars, content, fp = _read_stream(
                    resp, start, meta=meta)
                if ttft is None:
                    if meta.get("reasoning_chunks"):
                        return _result("NO", total=total,
                                       msg=REASONING_ONLY_MSG)
                    return _result("NO", total=total, msg="пустой стрим")
                return _result(
                    "OK", ttft=ttft, tts=tts, total=total, tokens=tokens,
                    chars=chars, content=content, fp=fp,
                )

            raw = resp.read()
            total = round(time.monotonic() - start, 3)
            j = json.loads(raw)
        if "choices" not in j:
            return _result("NO", total=total, msg="ответ без choices")
        message = (j.get("choices") or [{}])[0].get("message") or {}
        content = message.get("content") or ""
        reasoning = (message.get("reasoning_content")
                     or message.get("reasoning") or "")
        tokens = 0
        if "usage" in j:
            usage = j["usage"] or {}
            tokens = usage.get("completion_tokens") or usage.get("total_tokens", 0)
        fp = j.get("system_fingerprint", "")
        if not content.strip():
            # Пустой content при непустом reasoning – модель «подумала» и
            # остановилась, ничего не ответив. Это не рабочий ответ.
            msg = REASONING_ONLY_MSG if reasoning else EMPTY_ANSWER_MSG
            return _result("NO", total=total, tokens=tokens, fp=fp, msg=msg)
        # без стрима TTFT измерить нельзя – показываем полное время
        return _result(
            "OK", ttft=total, total=total, tokens=tokens, chars=len(content),
            content=content, fp=fp,
        )
    except urllib.error.HTTPError as e:
        total = round(time.monotonic() - start, 3)
        try:
            j = json.loads(e.read())
        except Exception:
            j = None
        err = j.get("error") if isinstance(j, dict) else None
        if isinstance(err, dict):
            msg = (err.get("code") or err.get("type")
                   or err.get("message") or f"HTTP {e.code}")
        elif isinstance(err, str) and err.strip():
            msg = err.strip()
        elif isinstance(j, dict) and isinstance(j.get("message"), str):
            msg = j["message"]
        else:
            msg = f"HTTP {e.code}"
        msg = str(msg)[:80]
        if stream and include_usage and e.code in (400, 422) \
                and "stream_options" in msg.lower():
            # шлюз не понимает stream_options – повторяем без точного usage
            return stream_request(
                base, key, model, prompt, max_tokens=max_tokens,
                stream=True, timeout=timeout, include_usage=False,
            )
        # Слово stream именно отдельное: «upstream_model_unavailable» - это
        # не жалоба провайдера на стриминг, и повторять запрос без него нельзя.
        if stream and e.code in (400, 404, 422) \
                and re.search(r"\bstream(?:ing)?\b", msg.lower()):
            # провайдер не умеет стриминг – повторяем обычным запросом
            return stream_request(
                base, key, model, prompt, max_tokens=max_tokens,
                stream=False, timeout=timeout,
            )
        if e.code == 429 or is_throttle_error(msg):
            return _result("THROTTLE", total=total, msg=msg)
        return _result("ERR", total=total, msg=msg)
    except Exception as e:
        total = round(time.monotonic() - start, 3)
        detail = str(e).strip()
        msg = f"{type(e).__name__}: {detail}" if detail else type(e).__name__
        return _result("NO", total=total, msg=msg[:120])


def _result(status, ttft=None, tts=None, total=None, tokens=0, chars=0,
            content="", fp="", msg=""):
    return {
        "status": status,
        "ttft": ttft,
        "tts": tts,
        "total": total,
        "tokens": tokens,
        "chars": chars,
        "content": content,
        "fp": fp,
        "msg": msg,
    }


def effective_tps(r):
    """Токены в секунду на участке генерации (после первого токена).

    Делить на всё время ответа неправильно: TTFT - это ожидание, а не
    генерация. tts (второй чанк) для TPS не нужен: часть шлюзов отдаёт
    весь ответ одним куском, и тогда второго чанка просто нет.
    """
    if not r.get("tokens") or not r.get("total"):
        return None
    window = r["total"] - (r.get("ttft") or 0)
    if window <= 0:
        window = r["total"]
    return round(r["tokens"] / window, 1)


def _read_stream(resp, start, meta=None):
    """Разобрать SSE-поток. Возвращает (ttft, tts, total, tokens, chars, text, fp).

    tokens – число контент-чанков: оценка именно сгенерированных токенов,
    без токенов промпта (usage в стриме обычно отсутствует).
    В `meta`, если передан словарь, кладётся число reasoning-чанков: по нему
    отличаем «модель только думала» от пустого стрима.
    """
    first = None
    second = None
    chunks = 0
    usage_tokens = 0
    parts = []
    fp = ""
    reasoning_chunks = 0

    for raw in resp:
        line = raw.decode("utf-8", "replace").strip()
        if not line.startswith("data:"):
            continue
        data = line[5:].strip()
        if data == "[DONE]":
            break
        try:
            event = json.loads(data)
        except ValueError:
            continue

        if not fp:
            fp = event.get("system_fingerprint") or ""

        usage = event.get("usage")
        if usage:
            usage_tokens = (
                usage.get("completion_tokens")
                or usage.get("total_tokens")
                or usage_tokens
            )

        for choice in event.get("choices") or []:
            delta = choice.get("delta") or {}
            thought = delta.get("reasoning_content") or delta.get("reasoning")
            if isinstance(thought, str) and thought:
                reasoning_chunks += 1
            text = delta.get("content")
            if not text:
                continue
            chunks += 1
            parts.append(text)
            if chunks == 1:
                first = round(time.monotonic() - start, 3)
            elif chunks == 2:
                second = round(time.monotonic() - start, 3)

    total = round(time.monotonic() - start, 3)
    content = "".join(parts)
    if meta is not None:
        meta["reasoning_chunks"] = reasoning_chunks
    # usage точнее числа чанков: один чанк может содержать несколько токенов.
    return first, second, total, usage_tokens or chunks, len(content), content, fp


def _call_or_throttle(base, key, model, prompt, max_tokens, timeout=60):
    r = stream_request(base, key, model, prompt, max_tokens=max_tokens, timeout=timeout)
    if r["status"] == "THROTTLE":
        raise ProbeThrottled(r["msg"])
    return r


def bench_model(base, key, model, prompts=None, delay=None):
    """Бенчмарк на нескольких промптах через тот же стриминговый замер."""
    prompts = prompts or [
        "Write a Python function to merge two sorted lists.",
        "Explain the difference between TCP and UDP in simple terms.",
        "Write a short poem about artificial intelligence.",
    ]
    delay = guard.DEFAULT_DELAY if delay is None else delay
    rows = []
    for i, prompt in enumerate(prompts, 1):
        r = _call_or_throttle(base, key, model, prompt, max_tokens=200)
        rows.append({
            "prompt": i,
            "status": r["status"],
            "ttft": r["ttft"],
            "tts": r["tts"],
            "tps": effective_tps(r),
            "total": r["total"],
            "tokens": r["tokens"],
            "len": r["chars"],
            "content": r["content"],
            "msg": r["msg"],
        })
        if i < len(prompts):
            time.sleep(guard.jitter(delay))
    return rows


def speed_test(base, key, model, prompt_len=200):
    """Тест скорости генерации: возвращает (tokens/s, ошибка)."""
    prompt = " ".join(["deep learning"] * prompt_len)
    r = _call_or_throttle(
        base, key, model, f"Summarize: {prompt}", max_tokens=100, timeout=60,
    )
    if r["status"] != "OK":
        return None, r["msg"] or r["status"]
    tps = effective_tps(r)
    if tps is None:
        return None, "нет стриминговых данных"
    return tps, ""


def compare_models(base, key, model_a, model_b, delay=None):
    """A/B сравнение двух моделей на одинаковых промптах."""
    prompts = [
        "Write a Python function to sort a list of dictionaries by a key.",
        "Explain quantum computing in simple terms.",
        "Write a haiku about programming.",
    ]
    delay = guard.DEFAULT_DELAY if delay is None else delay
    results = []
    calls = 0
    for i, prompt in enumerate(prompts, 1):
        row = {"prompt": i}
        for label, model in [("A", model_a), ("B", model_b)]:
            r = _call_or_throttle(base, key, model, prompt, max_tokens=200)
            calls += 1
            row[f"status_{label}"] = r["status"]
            row[f"ttft_{label}"] = r["ttft"]
            row[f"tts_{label}"] = r["tts"]
            row[f"tps_{label}"] = effective_tps(r)
            row[f"tokens_{label}"] = r["tokens"]
            row[f"len_{label}"] = r["chars"]
            row[f"msg_{label}"] = r["msg"]
            if calls < len(prompts) * 2:
                time.sleep(guard.jitter(delay))
        results.append(row)
    return results