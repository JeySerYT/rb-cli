//! HTTP-клиент на ureq: JSON-запросы и построчный SSE-стрим.
//!
//! Порт `rb_tui/api.py` и части `probe.py`, но без глобального состояния:
//! таймауты и заголовки задаёт вызывающий код. Все ошибки несут HTTP-статус,
//! если он был, чтобы CLI мог отличить `401` от обрыва сети.

use std::fmt;
use std::io::{BufRead, BufReader};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde_json::Value;

pub const USER_AGENT: &str = concat!("rb-tui/", env!("CARGO_PKG_VERSION"));
const ERROR_BODY_LIMIT: usize = 8_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpError {
    pub status: Option<u16>,
    pub message: String,
}

impl HttpError {
    pub fn transport(message: impl Into<String>) -> Self {
        Self {
            status: None,
            message: message.into(),
        }
    }

    pub fn status(code: u16, message: impl Into<String>) -> Self {
        Self {
            status: Some(code),
            message: message.into(),
        }
    }

    pub fn is_status(&self, code: u16) -> bool {
        self.status == Some(code)
    }
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.status {
            Some(code) => write!(f, "HTTP {code}: {}", self.message),
            None => write!(f, "{}", self.message),
        }
    }
}

impl std::error::Error for HttpError {}

/// Проверить адрес до запроса: только http/https и непустой хост.
pub fn check_url(url: &str) -> Result<(), HttpError> {
    let text = url.trim();
    let Some((scheme, rest)) = text.split_once("://") else {
        return Err(HttpError::transport(format!(
            "недопустимый URL: {text:?}"
        )));
    };
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err(HttpError::transport(format!(
            "недопустимый URL: {text:?}"
        )));
    }
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    if host.is_empty() || host.contains(char::is_whitespace) {
        return Err(HttpError::transport(format!(
            "недопустимый URL: {text:?}"
        )));
    }
    Ok(())
}

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10).min(timeout))
        .timeout(timeout)
        .user_agent(USER_AGENT)
        .build()
}

fn agent_stream(read_timeout: Duration) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(read_timeout)
        .user_agent(USER_AGENT)
        .build()
}

fn request(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    timeout: Duration,
) -> Result<ureq::Response, HttpError> {
    check_url(url)?;
    let mut req = agent(timeout).request(method, url);
    for (name, value) in headers {
        req = req.set(name, value);
    }
    let result = match body {
        Some(bytes) => req.send_bytes(bytes),
        None => req.call(),
    };
    match result {
        Ok(response) => Ok(response),
        Err(ureq::Error::Status(code, response)) => {
            let mut text = response.into_string().unwrap_or_default();
            if text.chars().count() > ERROR_BODY_LIMIT {
                text = text.chars().take(ERROR_BODY_LIMIT).collect::<String>() + "…";
            }
            Err(HttpError::status(code, text))
        }
        Err(ureq::Error::Transport(error)) => Err(HttpError::transport(error.to_string())),
    }
}

/// GET и вернуть тело как строку.
pub fn get(url: &str, headers: &[(&str, &str)], timeout: Duration) -> Result<String, HttpError> {
    let response = request("GET", url, headers, None, timeout)?;
    response
        .into_string()
        .map_err(|error| HttpError::transport(error.to_string()))
}

/// GET и разобрать JSON.
pub fn get_json<T: DeserializeOwned>(
    url: &str,
    headers: &[(&str, &str)],
    timeout: Duration,
) -> Result<T, HttpError> {
    let text = get(url, headers, timeout)?;
    serde_json::from_str(&text)
        .map_err(|error| HttpError::transport(format!("ответ не JSON: {error}")))
}

/// POST JSON и вернуть `(статус, тело)`.
pub fn post_json(
    url: &str,
    headers: &[(&str, &str)],
    body: &Value,
    timeout: Duration,
) -> Result<(u16, String), HttpError> {
    let bytes = serde_json::to_vec(body)
        .map_err(|error| HttpError::transport(format!("JSON не собрался: {error}")))?;
    let response = request("POST", url, headers, Some(&bytes), timeout)?;
    let status = response.status();
    let text = response
        .into_string()
        .map_err(|error| HttpError::transport(error.to_string()))?;
    Ok((status, text))
}

/// Прочитать SSE-поток строками. `on_line` возвращает `false`, чтобы остановиться.
///
/// Пустые строки тоже приходят: SSE разделяет события именно ими, а разбор
/// `data:` остаётся за вызывающим кодом, как в Python-версии.
pub fn stream_lines(
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    read_timeout: Duration,
    mut on_line: impl FnMut(&str) -> bool,
) -> Result<(), HttpError> {
    check_url(url)?;
    let mut req = agent_stream(read_timeout).request("POST", url);
    for (name, value) in headers {
        req = req.set(name, value);
    }
    let result = match body {
        Some(bytes) => req.send_bytes(bytes),
        None => req.call(),
    };
    let response = match result {
        Ok(response) => response,
        Err(ureq::Error::Status(code, response)) => {
            let text = response.into_string().unwrap_or_default();
            return Err(HttpError::status(code, text));
        }
        Err(ureq::Error::Transport(error)) => {
            return Err(HttpError::transport(error.to_string()));
        }
    };
    let reader = BufReader::new(response.into_reader());
    for line in reader.lines() {
        let line = line.map_err(|error| HttpError::transport(error.to_string()))?;
        if !on_line(&line) {
            break;
        }
    }
    Ok(())
}

/// Значение заголовка `Authorization: Bearer ...`, если ключ не пуст.
pub fn bearer(key: Option<&str>) -> Option<String> {
    key.filter(|value| !value.trim().is_empty())
        .map(|value| format!("Bearer {value}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_url_accepts_http_and_https() {
        assert!(check_url("https://api.reformboss.com/v1/models").is_ok());
        assert!(check_url("http://127.0.0.1:8787/status").is_ok());
    }

    #[test]
    fn check_url_rejects_file_and_garbage() {
        assert!(check_url("file:///etc/passwd").is_err());
        assert!(check_url("ftp://example.test").is_err());
        assert!(check_url("api.reformboss.com/v1").is_err());
        assert!(check_url("https://").is_err());
        assert!(check_url("https://bad host/v1").is_err());
    }

    #[test]
    fn bearer_skips_empty_key() {
        assert_eq!(bearer(None), None);
        assert_eq!(bearer(Some("  ")), None);
        assert_eq!(bearer(Some("abc")), Some("Bearer abc".to_string()));
    }
}
