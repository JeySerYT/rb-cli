//! Пробы моделей: стриминговые замеры TTFT/TTS/TPS, детект лимитов и защита.
//!
//! Порт `rb_tui/probe.py`. Сетевые запросы идут через `ureq` напрямую, потому
//! что для стрима нужен `Content-Type` ответа и разбор тела ошибки. Пути к
//! кешу передаются явно через [`AppPaths`]: телеметрия и защита пишут туда же,
//! куда и остальные модули.

use std::fmt;
use std::io::{BufRead, BufReader, IsTerminal, Read};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use crate::app::AppPaths;
use crate::guard;
use crate::http;
use crate::telemetry::{self, Field};

pub const USER_AGENT: &str = concat!("rb-tui/", env!("CARGO_PKG_VERSION"));

/// Ошибки, означающие «API заметил зондирование / лимит ключа».
pub const THROTTLE_WORDS: [&str; 10] = [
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
];

/// Явный детект зондирования: останавливает весь прогон.
pub const HARD_BLOCK_WORDS: [&str; 3] = [
    "catalog_probe_detected",
    "probe detected",
    "temporarily blocked",
];

/// Сколько раз пробовать модель при обычном rate limit.
pub const RATE_ATTEMPTS: u32 = 3;
/// Пауза между попытками при rate limit.
pub const RATE_PAUSE: f64 = 3.0;

pub const PROBE_PROMPT: &str = "Расскажи о себе в пяти предложениях. Пиши связным текстом, \
без списков, заголовков и Markdown.";
pub const PROBE_MAX_TOKENS: u32 = 400;

pub const REASONING_ONLY_MSG: &str = "только reasoning, ответа нет";
pub const EMPTY_ANSWER_MSG: &str = "пустой ответ";

pub const UPSTREAM_DOWN_WORDS: [&str; 3] = [
    "upstream_model_unavailable",
    "upstream_unavailable",
    "do_request_failed",
];

const RETRY_WORDS: [&str; 6] = ["502", "503", "504", "timeout", "timed out", "overload"];
const RETRY_WORDS_EXTRA: &str = "busy";

/// Результат одного запроса к модели.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProbeResult {
    pub status: String,
    pub ttft: Option<f64>,
    pub tts: Option<f64>,
    pub total: Option<f64>,
    pub tokens: u64,
    pub chars: usize,
    pub content: String,
    pub fp: String,
    pub msg: String,
}

/// Кортеж как в Python: status, ttft, tts, total, tokens, fp, msg.
pub type ProbeTuple = (
    String,
    Option<f64>,
    Option<f64>,
    Option<f64>,
    u64,
    String,
    String,
);

/// Строка результата `probe_all`: модель + `ProbeTuple`.
pub type Row = (
    String,
    String,
    Option<f64>,
    Option<f64>,
    Option<f64>,
    u64,
    String,
    String,
);

/// Ошибка «API включил защиту»: прогон надо остановить.
#[derive(Clone, Debug, PartialEq)]
pub struct ProbeThrottled {
    pub msg: String,
    pub results: Vec<Row>,
}

impl fmt::Display for ProbeThrottled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.msg)
    }
}

impl std::error::Error for ProbeThrottled {}

/// Ошибка вызова модели: отказ URL или блокировка зондирования.
#[derive(Clone, Debug, PartialEq)]
pub enum ProbeError {
    Throttled(ProbeThrottled),
    Url(String),
}

impl fmt::Display for ProbeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProbeError::Throttled(error) => write!(f, "{error}"),
            ProbeError::Url(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for ProbeError {}

/// Почему ответ модели странный, или пустая строка.
pub fn weird_reason(status: &str, msg: &str) -> String {
    if status == "NO" && (msg == REASONING_ONLY_MSG || msg == EMPTY_ANSWER_MSG) {
        return msg.to_string();
    }
    let low = msg.to_lowercase();
    if status == "ERR" && UPSTREAM_DOWN_WORDS.iter().any(|word| low.contains(word)) {
        return format!("ошибка апстрима: {msg}");
    }
    String::new()
}

/// Похоже ли на лимит/защиту API (не смерть модели).
pub fn is_throttle_error(msg: &str) -> bool {
    let low = msg.to_lowercase();
    THROTTLE_WORDS.iter().any(|word| low.contains(word))
}

/// Похоже ли на явный детект зондирования.
pub fn is_hard_block(msg: &str) -> bool {
    let low = msg.to_lowercase();
    HARD_BLOCK_WORDS.iter().any(|word| low.contains(word))
}

fn round_to(value: f64, digits: i32) -> f64 {
    let factor = 10f64.powi(digits);
    (value * factor).round() / factor
}

fn round3(value: f64) -> f64 {
    round_to(value, 3)
}

fn round1(value: f64) -> f64 {
    round_to(value, 1)
}

/// Токены в секунду на участке генерации (после первого токена).
pub fn effective_tps_for(tokens: u64, total: Option<f64>, ttft: Option<f64>) -> Option<f64> {
    let total = total?;
    if tokens == 0 || total == 0.0 || !total.is_finite() {
        return None;
    }
    let mut window = total - ttft.unwrap_or(0.0);
    if window <= 0.0 {
        window = total;
    }
    Some(round1(tokens as f64 / window))
}

/// Токены в секунду по результату запроса.
pub fn effective_tps(result: &ProbeResult) -> Option<f64> {
    effective_tps_for(result.tokens, result.total, result.ttft)
}

fn result(
    status: &str,
    ttft: Option<f64>,
    tts: Option<f64>,
    total: Option<f64>,
    tokens: u64,
    chars: usize,
    content: &str,
    fp: &str,
    msg: &str,
) -> ProbeResult {
    ProbeResult {
        status: status.to_string(),
        ttft,
        tts,
        total,
        tokens,
        chars,
        content: content.to_string(),
        fp: fp.to_string(),
        msg: msg.to_string(),
    }
}

fn simple(status: &str, total: Option<f64>, tokens: u64, fp: &str, msg: &str) -> ProbeResult {
    result(status, None, None, total, tokens, 0, "", fp, msg)
}

/// Результат разбора SSE-потока.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StreamResult {
    pub ttft: Option<f64>,
    pub tts: Option<f64>,
    pub total: f64,
    pub tokens: u64,
    pub chars: usize,
    pub content: String,
    pub fp: String,
    pub reasoning_chunks: usize,
}

/// Разобрать строки SSE. `now` возвращает секунды с начала запроса.
pub fn read_stream_lines<I, S, F>(lines: I, mut now: F) -> StreamResult
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
    F: FnMut() -> f64,
{
    let mut first: Option<f64> = None;
    let mut second: Option<f64> = None;
    let mut chunks: u64 = 0;
    let mut usage_tokens: u64 = 0;
    let mut parts: Vec<String> = Vec::new();
    let mut fp = String::new();
    let mut reasoning_chunks: usize = 0;

    for raw in lines {
        let line = raw.as_ref().trim();
        let Some(rest) = line.strip_prefix("data:") else {
            continue;
        };
        let data = rest.trim();
        if data == "[DONE]" {
            break;
        }
        let Ok(event) = serde_json::from_str::<Value>(data) else {
            continue;
        };

        if fp.is_empty() {
            if let Some(value) = event.get("system_fingerprint").and_then(Value::as_str) {
                fp = value.to_string();
            }
        }

        if let Some(usage) = event.get("usage").and_then(Value::as_object) {
            if !usage.is_empty() {
                let completion = usage.get("completion_tokens").and_then(as_u64);
                let total = usage.get("total_tokens").and_then(as_u64);
                if let Some(value) = completion.or(total) {
                    usage_tokens = value;
                }
            }
        }

        if let Some(choices) = event.get("choices").and_then(Value::as_array) {
            for choice in choices {
                let delta = choice.get("delta").and_then(Value::as_object);
                let thought = delta.and_then(|delta| {
                    delta
                        .get("reasoning_content")
                        .and_then(Value::as_str)
                        .filter(|text| !text.is_empty())
                        .or_else(|| {
                            delta
                                .get("reasoning")
                                .and_then(Value::as_str)
                                .filter(|text| !text.is_empty())
                        })
                });
                if thought.is_some() {
                    reasoning_chunks += 1;
                }
                let text = delta
                    .and_then(|delta| delta.get("content"))
                    .and_then(Value::as_str)
                    .filter(|text| !text.is_empty());
                let Some(text) = text else {
                    continue;
                };
                chunks += 1;
                parts.push(text.to_string());
                if chunks == 1 {
                    first = Some(round3(now()));
                } else if chunks == 2 {
                    second = Some(round3(now()));
                }
            }
        }
    }

    let total = round3(now());
    let content = parts.concat();
    let tokens = if usage_tokens > 0 { usage_tokens } else { chunks };
    StreamResult {
        ttft: first,
        tts: second,
        total,
        tokens,
        chars: content.chars().count(),
        content,
        fp,
        reasoning_chunks,
    }
}

fn as_u64(value: &Value) -> Option<u64> {
    match value {
        Value::Number(number) => number
            .as_u64()
            .or_else(|| number.as_f64().filter(|v| *v >= 0.0).map(|v| v as u64)),
        _ => None,
    }
}

fn truncate_chars(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

fn error_message(code: u16, body: &str) -> String {
    let fallback = format!("HTTP {code}");
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return fallback;
    };
    let Some(error) = value.get("error").and_then(Value::as_object) else {
        return fallback;
    };
    let pick = ["code", "type", "message"]
        .iter()
        .find_map(|key| error.get(*key))
        .and_then(|value| match value {
            Value::String(text) if !text.is_empty() => Some(text.clone()),
            Value::Number(number) if number.as_f64() != Some(0.0) => {
                Some(number.to_string())
            }
            Value::Bool(true) => Some("True".to_string()),
            _ => None,
        });
    let message = pick.unwrap_or(fallback);
    truncate_chars(&message, 80)
}

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10).min(timeout))
        .timeout_read(timeout)
        .build()
}

fn send_request(
    url: &str,
    key: &str,
    body: &[u8],
    timeout: Duration,
) -> Result<ureq::Response, ureq::Error> {
    agent(timeout)
        .post(url)
        .set("Authorization", &format!("Bearer {key}"))
        .set("Content-Type", "application/json")
        .set("User-Agent", USER_AGENT)
        .send_bytes(body)
}

/// Один запрос к модели. Возвращает метрики и текст ответа.
///
/// TTFT – время до первого контент-чанка, TTS – до второго. Для
/// нестримингового ответа TTS/TPS не вычисляются.
#[allow(clippy::too_many_arguments)]
pub fn stream_request(
    base: &str,
    key: &str,
    model: &str,
    prompt: &str,
    max_tokens: u32,
    stream: bool,
    timeout: Duration,
    include_usage: bool,
) -> Result<ProbeResult, String> {
    let mut payload = Map::new();
    payload.insert("model".to_string(), Value::String(model.to_string()));
    payload.insert(
        "messages".to_string(),
        json!([{"role": "user", "content": prompt}]),
    );
    payload.insert("max_tokens".to_string(), json!(max_tokens));
    if stream {
        payload.insert("stream".to_string(), Value::Bool(true));
        if include_usage {
            payload.insert(
                "stream_options".to_string(),
                json!({"include_usage": true}),
            );
        }
    }
    let body = serde_json::to_vec(&Value::Object(payload)).map_err(|e| e.to_string())?;
    let url = format!("{}/chat/completions", base.trim_end_matches('/'));
    http::check_url(&url).map_err(|error| error.to_string())?;

    let started = Instant::now();
    let response = match send_request(&url, key, &body, timeout) {
        Ok(response) => response,
        Err(ureq::Error::Status(code, response)) => {
            let text = response.into_string().unwrap_or_default();
            let total = round3(started.elapsed().as_secs_f64());
            let msg = error_message(code, &text);
            let low = msg.to_lowercase();
            if stream
                && include_usage
                && (code == 400 || code == 422)
                && low.contains("stream_options")
            {
                return stream_request(
                    base,
                    key,
                    model,
                    prompt,
                    max_tokens,
                    true,
                    timeout,
                    false,
                );
            }
            if stream && (code == 400 || code == 404 || code == 422) && low.contains("stream")
            {
                return stream_request(
                    base,
                    key,
                    model,
                    prompt,
                    max_tokens,
                    false,
                    timeout,
                    include_usage,
                );
            }
            if code == 429 || is_throttle_error(&msg) {
                return Ok(simple("THROTTLE", Some(total), 0, "", &msg));
            }
            return Ok(simple("ERR", Some(total), 0, "", &msg));
        }
        Err(ureq::Error::Transport(error)) => {
            let total = round3(started.elapsed().as_secs_f64());
            return Ok(simple("NO", Some(total), 0, "", &error.to_string()));
        }
    };

    let content_type = response
        .header("content-type")
        .unwrap_or("")
        .to_string();
    if content_type.contains("text/event-stream") {
        let reader = BufReader::new(response.into_reader());
        let lines = reader
            .lines()
            .map_while(|line| line.ok());
        let stats = read_stream_lines(lines, || started.elapsed().as_secs_f64());
        if stats.ttft.is_none() {
            if stats.reasoning_chunks > 0 {
                return Ok(simple("NO", Some(stats.total), 0, "", REASONING_ONLY_MSG));
            }
            return Ok(simple("NO", Some(stats.total), 0, "", "пустой стрим"));
        }
        return Ok(result(
            "OK",
            stats.ttft,
            stats.tts,
            Some(stats.total),
            stats.tokens,
            stats.chars,
            &stats.content,
            &stats.fp,
            "",
        ));
    }

    let mut raw = String::new();
    if let Err(_error) = response.into_reader().read_to_string(&mut raw) {
        let total = round3(started.elapsed().as_secs_f64());
        return Ok(simple("NO", Some(total), 0, "", "OSError"));
    }
    let total = round3(started.elapsed().as_secs_f64());
    let parsed: Value = match serde_json::from_str(&raw) {
        Ok(value) => value,
        Err(_) => {
            return Ok(simple("NO", Some(total), 0, "", "JSONDecodeError"));
        }
    };
    let Some(object) = parsed.as_object() else {
        return Ok(simple("NO", Some(total), 0, "", "JSONDecodeError"));
    };
    if !object.contains_key("choices") {
        return Ok(simple("NO", Some(total), 0, "", "ответ без choices"));
    }
    let message = object
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("message"))
        .and_then(Value::as_object);
    let content = message
        .and_then(|message| message.get("content"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let reasoning = message
        .and_then(|message| message.get("reasoning_content"))
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .or_else(|| {
            message
                .and_then(|message| message.get("reasoning"))
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
        })
        .unwrap_or("");
    let mut tokens = 0u64;
    if let Some(usage) = object.get("usage").and_then(Value::as_object) {
        tokens = usage
            .get("completion_tokens")
            .and_then(as_u64)
            .filter(|value| *value > 0)
            .or_else(|| usage.get("total_tokens").and_then(as_u64))
            .unwrap_or(0);
    }
    let fp = object
        .get("system_fingerprint")
        .and_then(Value::as_str)
        .unwrap_or("");
    if content.trim().is_empty() {
        let msg = if reasoning.is_empty() {
            EMPTY_ANSWER_MSG
        } else {
            REASONING_ONLY_MSG
        };
        return Ok(simple("NO", Some(total), tokens, fp, msg));
    }
    Ok(result(
        "OK",
        Some(total),
        None,
        Some(total),
        tokens,
        content.chars().count(),
        content,
        fp,
        "",
    ))
}

/// Одна проба модели в формате кортежа Python-версии.
pub fn probe_once(base: &str, key: &str, model: &str, stream: bool) -> ProbeTuple {
    match stream_request(
        base,
        key,
        model,
        PROBE_PROMPT,
        PROBE_MAX_TOKENS,
        stream,
        Duration::from_secs(60),
        true,
    ) {
        Ok(r) => (r.status, r.ttft, r.tts, r.total, r.tokens, r.fp, r.msg),
        Err(error) => (
            "NO".to_string(),
            None,
            None,
            Some(0.0),
            0,
            String::new(),
            error,
        ),
    }
}

fn telemetry_probe(
    paths: &AppPaths,
    model: &str,
    status: &str,
    ttft: Option<f64>,
    total: Option<f64>,
    tokens: u64,
) {
    let mut fields: Vec<(&str, Field<'_>)> = vec![
        ("model", Field::text(model)),
        ("status", Field::text(status)),
    ];
    if let Some(ttft) = ttft {
        fields.push(("ttft", Field::number(ttft)));
    }
    if let Some(tps) = effective_tps_for(tokens, total, ttft) {
        fields.push(("tps", Field::number(tps)));
    }
    if let Some(total) = total {
        fields.push(("total", Field::number(total)));
    }
    fields.push(("tokens", Field::number(tokens as f64)));
    telemetry::record(paths, "probe", &fields, false);
}

#[inline(never)]
fn default_sleep(seconds: f64) {
    if seconds > 0.0 {
        thread::sleep(Duration::from_secs_f64(seconds));
    }
}

fn is_retryable(msg: &str) -> bool {
    let low = msg.to_lowercase();
    RETRY_WORDS.iter().any(|word| low.contains(word)) || low.contains(RETRY_WORDS_EXTRA)
}

/// Проба с повторами и телеметрией. `retries` – число повторов транзиентных 5xx.
pub fn probe_with_metrics(
    paths: &AppPaths,
    base: &str,
    key: &str,
    model: &str,
    retries: u32,
) -> ProbeTuple {
    probe_with_metrics_using(
        paths,
        model,
        retries,
        |model_id| probe_once(base, key, model_id, true),
        default_sleep,
    )
}

fn probe_with_metrics_using<O, S>(
    paths: &AppPaths,
    model: &str,
    retries: u32,
    mut once: O,
    mut sleep: S,
) -> ProbeTuple
where
    O: FnMut(&str) -> ProbeTuple,
    S: FnMut(f64),
{
    let mut attempt = 0u32;
    let mut rate_tries = 0u32;
    loop {
        let (status, ttft, tts, tot, tokens, fp, msg) = once(model);
        if status == "OK" {
            telemetry_probe(paths, model, &status, ttft, tot, tokens);
            return (status, ttft, tts, tot, tokens, fp, msg);
        }
        if status == "THROTTLE" {
            if is_hard_block(&msg) {
                telemetry_probe(paths, model, &status, ttft, tot, tokens);
                return (status, ttft, tts, tot, tokens, fp, msg);
            }
            rate_tries += 1;
            if rate_tries < RATE_ATTEMPTS {
                sleep(RATE_PAUSE);
                continue;
            }
            telemetry_probe(paths, model, "SKIP", ttft, tot, tokens);
            return (
                "SKIP".to_string(),
                None,
                None,
                tot,
                0,
                String::new(),
                msg,
            );
        }
        let retryable = status == "ERR" && is_retryable(&msg);
        if retryable && attempt < retries {
            attempt += 1;
            sleep(2.0 * attempt as f64);
            continue;
        }
        telemetry_probe(paths, model, &status, ttft, tot, tokens);
        return (status, ttft, tts, tot, tokens, fp, msg);
    }
}

fn progress_enabled(progress: bool) -> bool {
    progress && std::io::stderr().is_terminal()
}

fn clear_progress() {
    eprint!("\r{}\r", " ".repeat(40));
}

/// Последовательный прогон маленькими порциями с паузой и джиттером.
pub fn probe_all(
    paths: &AppPaths,
    base: &str,
    key: &str,
    models: &[String],
    delay: Option<f64>,
    budget: Option<usize>,
    progress: bool,
) -> Result<Vec<Row>, ProbeThrottled> {
    probe_all_using(
        models,
        delay,
        budget,
        progress,
        |model| probe_with_metrics(paths, base, key, model, 1),
        default_sleep,
    )
}

fn probe_all_using<F, S>(
    models: &[String],
    delay: Option<f64>,
    budget: Option<usize>,
    progress: bool,
    mut probe: F,
    mut sleep: S,
) -> Result<Vec<Row>, ProbeThrottled>
where
    F: FnMut(&str) -> ProbeTuple,
    S: FnMut(f64),
{
    let delay = delay.unwrap_or_else(guard::default_delay);
    let selected: Vec<String> = match budget {
        Some(budget) => models.iter().take(budget).cloned().collect(),
        None => models.to_vec(),
    };
    let mut results: Vec<Row> = Vec::new();
    let total = selected.len();
    let progress = progress_enabled(progress);
    for (index, model) in selected.iter().enumerate() {
        let (status, ttft, tts, tot, tokens, fp, msg) = probe(model);
        if status == "THROTTLE" {
            if progress {
                clear_progress();
            }
            return Err(ProbeThrottled {
                msg,
                results,
            });
        }
        results.push((
            model.clone(),
            status,
            ttft,
            tts,
            tot,
            tokens,
            fp,
            msg,
        ));
        if progress {
            eprint!("\r  проверено {}/{}...", index + 1, total);
        }
        if index + 1 < total {
            sleep(guard::jitter(delay));
        }
    }
    if progress {
        clear_progress();
    }
    Ok(results)
}

fn call_or_throttle(
    base: &str,
    key: &str,
    model: &str,
    prompt: &str,
    max_tokens: u32,
    timeout: Duration,
) -> Result<ProbeResult, ProbeError> {
    let result = stream_request(
        base, key, model, prompt, max_tokens, true, timeout, true,
    )
    .map_err(ProbeError::Url)?;
    if result.status == "THROTTLE" {
        return Err(ProbeError::Throttled(ProbeThrottled {
            msg: result.msg,
            results: Vec::new(),
        }));
    }
    Ok(result)
}

/// Бенчмарк на нескольких промптах через тот же стриминговый замер.
pub fn bench_model(
    base: &str,
    key: &str,
    model: &str,
    prompts: Option<&[&str]>,
    delay: Option<f64>,
) -> Result<Vec<Value>, ProbeError> {
    let default_prompts = [
        "Write a Python function to merge two sorted lists.",
        "Explain the difference between TCP and UDP in simple terms.",
        "Write a short poem about artificial intelligence.",
    ];
    let prompts: Vec<&str> = match prompts {
        Some(prompts) if !prompts.is_empty() => prompts.to_vec(),
        _ => default_prompts.to_vec(),
    };
    let delay = delay.unwrap_or_else(guard::default_delay);
    let mut rows = Vec::new();
    for (index, prompt) in prompts.iter().enumerate() {
        let r = call_or_throttle(
            base,
            key,
            model,
            prompt,
            200,
            Duration::from_secs(60),
        )?;
        rows.push(json!({
            "prompt": index + 1,
            "status": r.status,
            "ttft": r.ttft,
            "tts": r.tts,
            "tps": effective_tps(&r),
            "total": r.total,
            "tokens": r.tokens,
            "len": r.chars,
            "content": r.content,
            "msg": r.msg,
        }));
        if index + 1 < prompts.len() {
            default_sleep(guard::jitter(delay));
        }
    }
    Ok(rows)
}

/// Тест скорости генерации: `(tokens/s, ошибка)`.
pub fn speed_test(
    base: &str,
    key: &str,
    model: &str,
    prompt_len: usize,
) -> Result<(Option<f64>, String), ProbeError> {
    let prompt = vec!["deep learning"; prompt_len].join(" ");
    let r = call_or_throttle(
        base,
        key,
        model,
        &format!("Summarize: {prompt}"),
        100,
        Duration::from_secs(60),
    )?;
    if r.status != "OK" {
        let message = if r.msg.is_empty() {
            r.status
        } else {
            r.msg
        };
        return Ok((None, message));
    }
    let Some(tps) = effective_tps(&r) else {
        return Ok((None, "нет стриминговых данных".to_string()));
    };
    Ok((Some(tps), String::new()))
}

/// A/B сравнение двух моделей на одинаковых промптах.
pub fn compare_models(
    base: &str,
    key: &str,
    model_a: &str,
    model_b: &str,
    delay: Option<f64>,
) -> Result<Vec<Value>, ProbeError> {
    let prompts = [
        "Write a Python function to sort a list of dictionaries by a key.",
        "Explain quantum computing in simple terms.",
        "Write a haiku about programming.",
    ];
    let delay = delay.unwrap_or_else(guard::default_delay);
    let mut results = Vec::new();
    let mut calls = 0usize;
    for (index, prompt) in prompts.iter().enumerate() {
        let mut row = Map::new();
        row.insert("prompt".to_string(), json!(index + 1));
        for (label, model) in [("A", model_a), ("B", model_b)] {
            let r = call_or_throttle(
                base,
                key,
                model,
                prompt,
                200,
                Duration::from_secs(60),
            )?;
            calls += 1;
            row.insert(format!("status_{label}"), json!(r.status));
            row.insert(format!("ttft_{label}"), json!(r.ttft));
            row.insert(format!("tts_{label}"), json!(r.tts));
            row.insert(format!("tps_{label}"), json!(effective_tps(&r)));
            row.insert(format!("tokens_{label}"), json!(r.tokens));
            row.insert(format!("len_{label}"), json!(r.chars));
            row.insert(format!("msg_{label}"), json!(r.msg));
            if calls < prompts.len() * 2 {
                default_sleep(guard::jitter(delay));
            }
        }
        results.push(Value::Object(row));
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::settings::Settings;

    fn paths_in(dir: &Path) -> AppPaths {
        AppPaths::new(dir.join("opencode.json"), dir.to_path_buf())
    }

    fn ok_tuple() -> ProbeTuple {
        (
            "OK".to_string(),
            Some(0.5),
            Some(0.6),
            Some(0.9),
            3,
            String::new(),
            String::new(),
        )
    }

    fn enable_telemetry(paths: &AppPaths) {
        let mut settings = Settings::default();
        settings.telemetry_enabled = true;
        settings.save(&paths.settings()).unwrap();
    }

    #[test]
    fn throttle_detection_matches_python() {
        for msg in [
            "catalog_probe_detected",
            "token_concurrency_limit",
            "HTTP 429",
            "rate limit exceeded",
            "too many requests",
            "temporarily blocked",
        ] {
            assert!(is_throttle_error(msg), "{msg}");
        }
        for msg in ["no_channel_for_model", "HTTP 500", "timeout", ""] {
            assert!(!is_throttle_error(msg), "{msg}");
        }
        assert!(is_hard_block("catalog_probe_detected"));
        assert!(is_hard_block("Probe Detected"));
        assert!(!is_hard_block("rate_limit"));
    }

    #[test]
    fn effective_tps_uses_generation_window() {
        let r = ProbeResult {
            status: "OK".to_string(),
            ttft: Some(1.0),
            tts: Some(1.2),
            total: Some(2.0),
            tokens: 20,
            chars: 80,
            ..ProbeResult::default()
        };
        assert_eq!(effective_tps(&r), Some(20.0));
        let single = ProbeResult {
            status: "OK".to_string(),
            ttft: Some(1.0),
            tts: None,
            total: Some(1.0),
            tokens: 4,
            chars: 10,
            ..ProbeResult::default()
        };
        assert_eq!(effective_tps(&single), Some(4.0));
        let empty = ProbeResult {
            status: "OK".to_string(),
            ttft: Some(1.0),
            tts: Some(1.1),
            total: Some(0.0),
            tokens: 0,
            chars: 0,
            ..ProbeResult::default()
        };
        assert_eq!(effective_tps(&empty), None);
    }

    #[test]
    fn parses_stream_timing_usage_and_fingerprint() {
        let lines = [
            r#"data: {"choices":[{"delta":{"role":"assistant"}}]}"#,
            r#"data: {"choices":[{"delta":{"content":"o"}}]}"#,
            r#"data: {"choices":[{"delta":{"content":"k"}}],"system_fingerprint":"fp_1"}"#,
            r#"data: {"choices":[],"usage":{"total_tokens":5}}"#,
            "data: [DONE]",
        ];
        let mut clock = [10.0f64, 10.2, 10.9].into_iter();
        let stats = read_stream_lines(lines, || clock.next().unwrap_or(10.9));
        assert_eq!(stats.ttft, Some(10.0));
        assert_eq!(stats.tts, Some(10.2));
        assert_eq!(stats.total, 10.9);
        assert_eq!(stats.tokens, 5);
        assert_eq!(stats.chars, 2);
        assert_eq!(stats.content, "ok");
        assert_eq!(stats.fp, "fp_1");
    }

    #[test]
    fn reasoning_only_stream_counts_reasoning_chunks() {
        let lines = [
            r#"data: {"choices":[{"delta":{"reasoning_content":"думаю"}}]}"#,
            r#"data: {"choices":[{"delta":{"reasoning":"ещё думаю"}}]}"#,
            "data: [DONE]",
        ];
        let stats = read_stream_lines(lines, || 1.0);
        assert_eq!(stats.ttft, None);
        assert_eq!(stats.chars, 0);
        assert_eq!(stats.reasoning_chunks, 2);
        assert_eq!(stats.tokens, 0);
    }

    #[test]
    fn rejects_file_scheme() {
        let error = stream_request(
            "file:///etc",
            "k",
            "m",
            "go",
            200,
            true,
            Duration::from_secs(1),
            true,
        );
        assert!(error.is_err());
    }

    #[test]
    fn weird_reasons_match_python() {
        assert_eq!(weird_reason("NO", REASONING_ONLY_MSG), REASONING_ONLY_MSG);
        assert_eq!(weird_reason("NO", EMPTY_ANSWER_MSG), EMPTY_ANSWER_MSG);
        assert!(weird_reason("ERR", "upstream_model_unavailable").contains("апстрима"));
        assert!(!weird_reason("ERR", "do_request_failed").is_empty());
        assert_eq!(weird_reason("OK", ""), "");
        assert_eq!(weird_reason("ERR", "no_channel_for_model"), "");
    }

    #[test]
    fn probe_with_metrics_records_anonymous_measurement() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        enable_telemetry(&paths);
        let mut calls = 0;
        let result = probe_with_metrics_using(
            &paths,
            "m",
            1,
            |_| {
                calls += 1;
                ok_tuple()
            },
            |_| {},
        );
        assert_eq!(calls, 1);
        assert_eq!(result.0, "OK");
        let events = telemetry::events(&paths);
        assert_eq!(events.len(), 1);
        let event = &events[0];
        assert_eq!(event["kind"], "probe");
        assert_eq!(event["model"], "m");
        assert_eq!(event["status"], "OK");
        assert_eq!(event["tokens"].as_f64(), Some(3.0));
        assert_eq!(event["tps"], 7.5);
        assert!(event.get("msg").is_none());
        assert!(event.get("key").is_none());
    }

    #[test]
    fn throttle_is_recorded_without_error_text() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        enable_telemetry(&paths);
        let result = probe_with_metrics_using(
            &paths,
            "m",
            0,
            |_| {
                (
                    "THROTTLE".to_string(),
                    None,
                    None,
                    Some(0.1),
                    0,
                    String::new(),
                    "catalog_probe_detected secret-blocked".to_string(),
                )
            },
            |_| {},
        );
        assert_eq!(result.0, "THROTTLE");
        let text = std::fs::read_to_string(paths.telemetry()).unwrap();
        assert!(text.contains("THROTTLE"));
        assert!(!text.contains("secret-blocked"));
    }

    #[test]
    fn rate_limit_is_retried_then_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        let mut calls = 0;
        let mut sleeps = Vec::new();
        let result = probe_with_metrics_using(
            &paths,
            "m",
            0,
            |_| {
                calls += 1;
                (
                    "THROTTLE".to_string(),
                    None,
                    None,
                    Some(0.1),
                    0,
                    String::new(),
                    "rate_limited".to_string(),
                )
            },
            |seconds| sleeps.push(seconds),
        );
        assert_eq!(calls, RATE_ATTEMPTS);
        assert_eq!(result.0, "SKIP");
        assert_eq!(result.4, 0);
        assert_eq!(sleeps.len(), 2);
    }

    #[test]
    fn rate_limit_recovers_on_retry() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        let mut calls = 0;
        let result = probe_with_metrics_using(
            &paths,
            "m",
            0,
            |_| {
                calls += 1;
                if calls == 1 {
                    (
                        "THROTTLE".to_string(),
                        None,
                        None,
                        Some(0.1),
                        0,
                        String::new(),
                        "rate_limited".to_string(),
                    )
                } else {
                    ok_tuple()
                }
            },
            |_| {},
        );
        assert_eq!(result.0, "OK");
        assert_eq!(calls, 2);
    }

    #[test]
    fn retries_transient_but_not_protection_or_model_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        let mut calls = 0;
        let result = probe_with_metrics_using(
            &paths,
            "m",
            1,
            |_| {
                calls += 1;
                if calls == 1 {
                    (
                        "ERR".to_string(),
                        None,
                        None,
                        Some(0.1),
                        0,
                        String::new(),
                        "HTTP 503".to_string(),
                    )
                } else {
                    ok_tuple()
                }
            },
            |_| {},
        );
        assert_eq!(result.0, "OK");
        assert_eq!(calls, 2);

        let mut calls = 0;
        let result = probe_with_metrics_using(
            &paths,
            "m",
            3,
            |_| {
                calls += 1;
                (
                    "THROTTLE".to_string(),
                    None,
                    None,
                    Some(0.1),
                    0,
                    String::new(),
                    "catalog_probe_detected".to_string(),
                )
            },
            |_| {},
        );
        assert_eq!(result.0, "THROTTLE");
        assert_eq!(calls, 1);

        let mut calls = 0;
        let _ = probe_with_metrics_using(
            &paths,
            "m",
            3,
            |_| {
                calls += 1;
                (
                    "ERR".to_string(),
                    None,
                    None,
                    Some(0.1),
                    0,
                    String::new(),
                    "no_channel_for_model".to_string(),
                )
            },
            |_| {},
        );
        assert_eq!(calls, 1);
    }

    #[test]
    fn probe_all_stops_on_throttle_and_keeps_partial_results() {
        let mut calls = Vec::new();
        let result = probe_all_using(
            &["a".to_string(), "b".to_string(), "c".to_string()],
            Some(0.0),
            None,
            false,
            |model| {
                calls.push(model.to_string());
                if model == "b" {
                    (
                        "THROTTLE".to_string(),
                        None,
                        None,
                        Some(0.1),
                        0,
                        String::new(),
                        "catalog_probe_detected".to_string(),
                    )
                } else {
                    ok_tuple()
                }
            },
            |_| {},
        );
        let error = result.unwrap_err();
        assert_eq!(error.msg, "catalog_probe_detected");
        assert_eq!(error.results.len(), 1);
        assert_eq!(error.results[0].0, "a");
        assert_eq!(calls, vec!["a", "b"]);
    }

    #[test]
    fn probe_all_budget_and_sleeps() {
        let mut calls = Vec::new();
        let mut sleeps = Vec::new();
        let results = probe_all_using(
            &["a".to_string(), "b".to_string(), "c".to_string()],
            Some(1.0),
            Some(2),
            false,
            |model| {
                calls.push(model.to_string());
                ok_tuple()
            },
            |seconds| sleeps.push(seconds),
        )
        .unwrap();
        assert_eq!(calls, vec!["a", "b"]);
        assert_eq!(results.len(), 2);
        let (_, _, _, _, _, tokens, fp, msg) = &results[0];
        assert_eq!(tokens, &3);
        assert!(fp.is_empty());
        assert!(msg.is_empty());
        assert_eq!(sleeps.len(), 1);
        assert!(sleeps[0] >= 1.0);
    }

    #[test]
    fn probe_all_keeps_skip_and_continues() {
        let results = probe_all_using(
            &["a".to_string(), "b".to_string()],
            Some(0.0),
            None,
            false,
            |model| {
                if model == "a" {
                    (
                        "SKIP".to_string(),
                        None,
                        None,
                        Some(0.1),
                        0,
                        String::new(),
                        "rate_limited".to_string(),
                    )
                } else {
                    ok_tuple()
                }
            },
            |_| {},
        )
        .unwrap();
        assert_eq!(results[0].1, "SKIP");
        assert_eq!(results[1].1, "OK");
    }
}
