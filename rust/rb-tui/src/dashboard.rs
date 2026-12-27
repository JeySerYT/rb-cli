//! Локальный HTTP-дашборд: HTML-панель, JSON API и экспорт метрик.
//!
//! Порт `rb_tui/dashboard.py`. Сервер построен на `tiny_http`, пути к кешу
//! передаются через [`AppPaths`], а данные для ответа читаются из тех же
//! файлов, что и в Python-версии. Служебное состояние `serve.json` позволяет
//! `rb-tui serve stop` и `serve status` найти и снять запущенный дашборд.

use std::collections::BTreeSet;
use std::fs;
use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::Local;
use serde_json::{json, Map, Value};

use crate::app::AppPaths;
use crate::console;
use crate::dashboard_view::{build_model_detail, build_view, DEFAULT_HISTORY_LIMIT};
use crate::debug;
use crate::export::{export_csv, export_json};
use crate::metrics::{full_stats, health_score, load_history, load_metrics};
use crate::sync::load_catalog_owned;
use crate::utils::{atomic_write, load_tags, Paint};

/// Порт локального дашборда по умолчанию.
pub const DEFAULT_PORT: u16 = 9090;
/// Адрес, на котором дашборд слушает без явного `--host`.
pub const DEFAULT_HOST: &str = "127.0.0.1";
/// Хосты, которым разрешено обращаться к дашборду в локальном режиме.
pub const LOCAL_HOSTS: [&str; 3] = ["127.0.0.1", "localhost", "::1"];

const MODEL_PREFIX: &str = "/api/model/";
const CACHE_CONTROL: (&str, &str) = ("Cache-Control", "no-store");

/// Готовый HTTP-ответ: статус, тип содержимого, тело и дополнительные заголовки.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub content_type: String,
    pub body: String,
    pub extra_headers: Vec<(String, String)>,
}

impl HttpResponse {
    fn send(status: u16, body: String, content_type: &str) -> Self {
        Self {
            status,
            content_type: content_type.to_string(),
            body,
            extra_headers: Vec::new(),
        }
    }

    fn json(status: u16, data: &Value) -> Self {
        let body = serde_json::to_string(data).unwrap_or_else(|_| "null".to_string());
        Self::send(status, body, "application/json; charset=utf-8")
    }

    fn download(filename: &str, content_type: &str, body: String) -> Self {
        let mut response = Self::send(200, body, content_type);
        response.extra_headers.push((
            "Content-Disposition".to_string(),
            format!("attachment; filename=\"{filename}\""),
        ));
        response
    }

    /// Заголовки для `tiny_http`: Content-Type, Cache-Control и доп. поля.
    fn headers(&self) -> Vec<(&str, &str)> {
        let mut headers = vec![("Content-Type", self.content_type.as_str()), CACHE_CONTROL];
        for (name, value) in &self.extra_headers {
            headers.push((name.as_str(), value.as_str()));
        }
        headers
    }
}

/// Сервер дашборда, привязанный к конкретному кешу и моменту старта.
#[derive(Clone, Debug)]
pub struct Dashboard {
    pub paths: AppPaths,
    pub started: Instant,
    pub allowed_hosts: Option<BTreeSet<String>>,
}

impl Dashboard {
    /// Создать дашборд; аптайм считается от текущего момента.
    pub fn new(paths: AppPaths) -> Self {
        Self {
            paths,
            started: Instant::now(),
            allowed_hosts: None,
        }
    }

    /// Создать дашборд с заданной точкой старта (нужно тестам).
    pub fn with_started(paths: AppPaths, started: Instant) -> Self {
        Self {
            paths,
            started,
            allowed_hosts: None,
        }
    }

    /// Ограничить запросы только локальными Host-заголовками.
    pub fn local_only(mut self) -> Self {
        self.allowed_hosts = Some(LOCAL_HOSTS.iter().map(|host| (*host).to_string()).collect());
        self
    }

    /// Собрать представление метрик с владельцами и тегами из кеша.
    fn view(&self) -> Value {
        let metrics = load_metrics(&self.paths.metrics_history());
        let owned = load_catalog_owned(&self.paths.state());
        let tags = load_tags(&self.paths.cache);
        build_view(&metrics, Some(&owned), Some(&tags))
    }

    /// Обработать запрос: проверить Host и выполнить маршрутизацию пути.
    pub fn handle(&self, method: &str, target: &str, host: Option<&str>) -> HttpResponse {
        if method != "GET" {
            return HttpResponse::json(405, &json!({"error": "method not allowed"}));
        }
        if let Some(allowed) = &self.allowed_hosts {
            if !host_matches(host, allowed) {
                return HttpResponse::json(400, &json!({"error": "forbidden host"}));
            }
        }
        let path = request_path(target);

        if path == "/health" {
            let metrics = load_metrics(&self.paths.metrics_history());
            let now = Local::now();
            return HttpResponse::json(
                200,
                &json!({
                    "status": "ok",
                    "version": env!("CARGO_PKG_VERSION"),
                    "uptime_seconds": self.started.elapsed().as_secs(),
                    "health_score": health_score(&metrics),
                    "models": metrics.len(),
                    "timestamp": now.format("%Y-%m-%dT%H:%M:%S%.6f").to_string(),
                }),
            );
        }

        if path == "/api/view" {
            return HttpResponse::json(200, &self.view());
        }

        if let Some(rest) = path.strip_prefix(MODEL_PREFIX) {
            let model_id = percent_decode(rest);
            let metrics = load_metrics(&self.paths.metrics_history());
            let history = load_history(
                &self.paths.metrics_history(),
                &self.paths.metrics_log(),
                Some(&model_id),
                Some(DEFAULT_HISTORY_LIMIT),
            );
            let detail =
                build_model_detail(&metrics, &model_id, Some(&history), DEFAULT_HISTORY_LIMIT);
            return match detail {
                Some(detail) => HttpResponse::json(200, &detail),
                None => HttpResponse::json(404, &json!({"error": "not found"})),
            };
        }

        if path == "/api/metrics" {
            let metrics = load_metrics(&self.paths.metrics_history());
            let mut data = Map::new();
            for mid in metrics.keys() {
                if let Some(stats) = full_stats(&metrics, mid) {
                    data.insert(mid.clone(), stats);
                }
            }
            return HttpResponse::json(200, &Value::Object(data));
        }

        if path == "/export.csv" {
            let metrics = load_metrics(&self.paths.metrics_history());
            let body = export_csv(&metrics, None).unwrap_or_default();
            return HttpResponse::download("rb-tui-metrics.csv", "text/csv; charset=utf-8", body);
        }

        if path == "/export.json" {
            let metrics = load_metrics(&self.paths.metrics_history());
            let body = export_json(&metrics, None).unwrap_or_default();
            return HttpResponse::download(
                "rb-tui-metrics.json",
                "application/json; charset=utf-8",
                body,
            );
        }

        if path == "/" || path == "/index.html" {
            return HttpResponse::send(200, render_html(&self.view()), "text/html; charset=utf-8");
        }

        HttpResponse::json(404, &json!({"error": "not found"}))
    }
}

/// Встроить начальное состояние в HTML-страницу без риска закрыть `<script>`.
pub fn render_html(view: &Value) -> String {
    let initial = serde_json::to_string(view)
        .unwrap_or_else(|_| "null".to_string())
        .replace('<', "\\u003c")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    HTML.replace("__INITIAL__", &initial)
}

/// Путь запроса без строки запроса и якоря.
fn request_path(target: &str) -> &str {
    let end = target
        .find(|ch| ch == '?' || ch == '#')
        .unwrap_or(target.len());
    &target[..end]
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// `urllib.parse.unquote`: раскодировать `%XX`, не трогая `+`.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) =
                (hex_digit(bytes[index + 1]), hex_digit(bytes[index + 2]))
            {
                out.push(high * 16 + low);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Проверить Host-заголовок, включая IPv6-случай `[::1]:9090`.
fn host_matches(raw_host: Option<&str>, allowed: &BTreeSet<String>) -> bool {
    let Some(raw) = raw_host else {
        return false;
    };
    let raw = raw.trim();
    let host = if raw.starts_with('[') && raw.contains(']') {
        let end = raw.find(']').unwrap_or(raw.len());
        raw[1..end].to_lowercase()
    } else {
        let base = raw.rsplit_once(':').map(|(head, _)| head).unwrap_or(raw);
        base.trim_matches(|ch| ch == '[' || ch == ']')
            .to_lowercase()
    };
    allowed.contains(&host)
}

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs_f64())
        .unwrap_or(0.0)
}

/// Слушает ли кто-то `host:port`: дешевле и честнее, чем гадать по pid.
pub fn port_open(host: &str, port: u16, timeout: Duration) -> bool {
    let Ok(addresses) = (host, port).to_socket_addrs() else {
        return false;
    };
    for address in addresses {
        if TcpStream::connect_timeout(&address, timeout).is_ok() {
            return true;
        }
    }
    false
}

/// Прочитать `serve.json`; отсутствие файла не ошибка, битый файл даёт предупреждение.
pub fn state_read(path: &Path) -> Option<Value> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            debug::warn(
                "dashboard",
                "serve.json не читается",
                &[("error", &error.to_string())],
            );
            return None;
        }
    };
    let value: Value = match serde_json::from_str(&text) {
        Ok(Value::Object(_)) => serde_json::from_str(&text).unwrap_or(Value::Null),
        Ok(_) => return None,
        Err(error) => {
            debug::warn(
                "dashboard",
                "serve.json не читается",
                &[("error", &error.to_string())],
            );
            return None;
        }
    };
    if value.is_object() {
        Some(value)
    } else {
        None
    }
}

/// Записать pid, адрес и время старта дашборда для `serve stop`.
pub fn state_write(path: &Path, host: &str, port: u16) {
    let payload = json!({
        "pid": std::process::id(),
        "host": host,
        "port": port,
        "started": unix_now(),
    });
    if let Ok(text) = serde_json::to_string(&payload) {
        if let Err(error) = atomic_write(path, &text) {
            debug::warn(
                "dashboard",
                "не удалось записать serve.json",
                &[("error", &error.to_string())],
            );
        }
    }
}

/// Убрать `serve.json`; отсутствие файла не ошибка.
pub fn state_clear(path: &Path) {
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => debug::warn(
            "dashboard",
            "не удалось убрать serve.json",
            &[("error", &error.to_string())],
        ),
    }
}

/// Снять процесс дашборда: на Windows через `taskkill`, на POSIX через `kill`.
pub fn kill_pid(pid: Option<i64>) -> bool {
    let Some(pid) = pid.filter(|value| *value > 0) else {
        return false;
    };
    if cfg!(windows) {
        match Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .output()
        {
            Ok(done) => done.status.success(),
            Err(error) => {
                debug::warn(
                    "dashboard",
                    "taskkill не запустился",
                    &[("error", &error.to_string())],
                );
                false
            }
        }
    } else {
        match Command::new("kill")
            .arg("-TERM")
            .arg(pid.to_string())
            .output()
        {
            Ok(done) => done.status.success(),
            Err(error) => {
                debug::warn(
                    "dashboard",
                    "SIGTERM не прошёл",
                    &[("error", &error.to_string()), ("pid", &pid.to_string())],
                );
                false
            }
        }
    }
}

/// Состояние дашборда: работает ли, где слушает и сколько живёт.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServeStatus {
    pub running: bool,
    pub host: String,
    pub port: u16,
    pub pid: Option<i64>,
    pub url: String,
    pub uptime: Option<i64>,
}

impl ServeStatus {
    /// Представить в виде JSON-объекта с теми же полями, что в Python.
    pub fn to_value(&self) -> Value {
        json!({
            "running": self.running,
            "host": self.host,
            "port": self.port,
            "pid": self.pid,
            "url": self.url,
            "uptime": self.uptime,
        })
    }
}

fn state_port(state: &Value) -> Option<u16> {
    let value = state.get("port")?;
    let number = match value {
        Value::Number(number) => number.as_u64(),
        Value::String(text) => text.trim().parse::<u64>().ok(),
        _ => None,
    }?;
    u16::try_from(number).ok()
}

/// Работает ли дашборд, на каком адресе и сколько живёт.
pub fn serve_status(paths: &AppPaths, host: Option<&str>, port: Option<u16>) -> ServeStatus {
    let state = state_read(&paths.serve_state()).unwrap_or_else(|| json!({}));
    let state_host = state
        .get("host")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let host = host
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or(state_host)
        .unwrap_or_else(|| DEFAULT_HOST.to_string());
    let port = port
        .filter(|value| *value != 0)
        .or_else(|| state_port(&state))
        .unwrap_or(DEFAULT_PORT);
    let running = port_open(&host, port, Duration::from_millis(400));
    let pid = state.get("pid").and_then(Value::as_i64);
    let started = state
        .get("started")
        .and_then(Value::as_f64)
        .filter(|value| *value != 0.0);
    let uptime = if running {
        started.map(|value| (unix_now() - value) as i64)
    } else {
        None
    };
    ServeStatus {
        running,
        url: format!("http://{host}:{port}"),
        host,
        port,
        pid,
        uptime,
    }
}

fn pid_text(state: &Value) -> String {
    match state.get("pid") {
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) | None => "None".to_string(),
        Some(other) => other.to_string(),
    }
}

/// Остановить дашборд. Возвращает `(ok, сообщение)`.
pub fn stop_serve(paths: &AppPaths, host: Option<&str>, port: Option<u16>) -> (bool, String) {
    let state_path = paths.serve_state();
    let Some(state) = state_read(&state_path) else {
        return (
            false,
            "дашборд не запущен: serve.json в папке кеша нет".to_string(),
        );
    };
    let info = serve_status(paths, host, port);
    if !info.running {
        state_clear(&state_path);
        return (
            false,
            format!("на {} никто не слушает, запись кеша убрана", info.url),
        );
    }
    let pid = state.get("pid").and_then(Value::as_i64);
    if !kill_pid(pid) {
        return (
            false,
            format!("не удалось снять процесс {}", pid_text(&state)),
        );
    }
    for _ in 0..10 {
        if !port_open(&info.host, info.port, Duration::from_millis(300)) {
            break;
        }
        thread::sleep(Duration::from_millis(200));
    }
    state_clear(&state_path);
    (
        true,
        format!(
            "дашборд остановлен: {} (pid {})",
            info.url,
            pid_text(&state)
        ),
    )
}

fn respond_request(request: tiny_http::Request, dashboard: &Dashboard) {
    let method = if request.method() == &tiny_http::Method::Get {
        "GET"
    } else {
        "OTHER"
    };
    let host = request
        .headers()
        .iter()
        .find(|header| header.field.equiv("Host"))
        .map(|header| header.value.as_str().to_string());
    let response = dashboard.handle(method, request.url(), host.as_deref());
    let mut reply = tiny_http::Response::from_data(response.body.clone().into_bytes())
        .with_status_code(tiny_http::StatusCode(response.status));
    for (name, value) in response.headers() {
        if let Ok(header) = tiny_http::Header::from_bytes(name.as_bytes(), value.as_bytes()) {
            reply = reply.with_header(header);
        }
    }
    let _ = request.respond(reply);
}

fn serve_loop(server: &tiny_http::Server, dashboard: &Dashboard, stop: &AtomicBool) {
    while !stop.load(Ordering::Relaxed) {
        match server.recv_timeout(Duration::from_millis(100)) {
            Ok(Some(request)) => respond_request(request, dashboard),
            Ok(None) => {}
            Err(_) => break,
        }
    }
}

fn run_server(
    server: &tiny_http::Server,
    dashboard: &Dashboard,
    paths: &AppPaths,
    host: &str,
    port: u16,
    stop: &AtomicBool,
) {
    state_write(&paths.serve_state(), host, port);
    serve_loop(server, dashboard, stop);
    state_clear(&paths.serve_state());
}

/// Запустить HTTP-дашборд.
///
/// Pid и порт пишутся в `serve.json`, иначе `rb-tui serve stop` не знает,
/// что убивать.
pub fn serve(paths: &AppPaths, host: &str, port: u16) {
    let paint = Paint::new(console::color_enabled());
    if !LOCAL_HOSTS.contains(&host) {
        println!(
            "{}",
            paint.yellow(&format!(
                "  ⚠ {host} – дашборд без авторизации будет доступен по сети"
            ))
        );
        println!(
            "{}",
            paint.yellow("    для локальной работы оставь --host 127.0.0.1")
        );
    }
    let server = match tiny_http::Server::http((host, port)) {
        Ok(server) => server,
        Err(error) => {
            println!("  ❌ не смог занять {host}:{port} – {error}");
            println!("  порт держит прошлый дашборд? останови: rb-tui serve stop");
            println!("  или возьми другой порт: rb-tui serve --port 9091");
            return;
        }
    };
    let mut dashboard = Dashboard::new(paths.clone());
    if LOCAL_HOSTS.contains(&host) {
        dashboard.allowed_hosts =
            Some(LOCAL_HOSTS.iter().map(|item| (*item).to_string()).collect());
    }
    state_write(&paths.serve_state(), host, port);
    println!("  🌐 Дашборд: http://{host}:{port}");
    println!("  📡 API:     http://{host}:{port}/api/view");
    println!("  ❤️  Health:  http://{host}:{port}/health");
    println!("  {}", paint.dim("Ctrl+C или rb-tui serve stop для выхода"));
    let stop = AtomicBool::new(false);
    run_server(&server, &dashboard, paths, host, port, &stop);
}

const HTML: &str = r##"<!DOCTYPE html>
<html lang="ru">
<head>
<meta charset="UTF-8">
<meta name="viewport" content="width=device-width, initial-scale=1.0">
<meta name="color-scheme" content="dark">
<title>ReformBoss – мониторинг моделей</title>
<link rel="icon" href="data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 32 32'%3E%3Crect width='32' height='32' rx='8' fill='%230e1012'/%3E%3Ctext x='16' y='21' font-family='monospace' font-size='12' fill='%23d6f264' text-anchor='middle'%3Erb%3C/text%3E%3C/svg%3E">
<link rel="preconnect" href="https://fonts.googleapis.com">
<link rel="preconnect" href="https://fonts.gstatic.com" crossorigin>
<link href="https://fonts.googleapis.com/css2?family=Geist:wght@400;500;600&family=JetBrains+Mono:wght@400;500&display=swap" rel="stylesheet">
<style>
  :root{
    color-scheme: dark;
    --bg:#08090a;
    --surface:#0e1012;
    --surface-2:#13171a;
    --line:#1e2328;
    --line-strong:#2b3238;
    --text:#e9ecef;
    --muted:#8f98a3;
    --accent:#d6f264;
    --ok:#5ecf87;
    --warn:#e0b341;
    --bad:#e5675f;
    --radius:14px;
    --font:"Geist", ui-sans-serif, system-ui, -apple-system, "Segoe UI", sans-serif;
    --mono:"JetBrains Mono", ui-monospace, SFMono-Regular, Menlo, monospace;
  }
  *{box-sizing:border-box}
  html{-webkit-text-size-adjust:100%}
  body{
    margin:0;
    min-height:100vh;
    background:var(--bg);
    color:var(--text);
    font-family:var(--font);
    font-size:15px;
    line-height:1.45;
    -webkit-font-smoothing:antialiased;
  }
  a{color:var(--accent);text-decoration:none}
  a:hover{text-decoration:underline}
  :focus-visible{outline:2px solid var(--accent);outline-offset:2px;border-radius:4px}
  .sr-only{
    position:absolute;width:1px;height:1px;padding:0;margin:-1px;
    overflow:hidden;clip:rect(0,0,0,0);white-space:nowrap;border:0;
  }
  .skip{
    position:absolute;left:12px;top:-60px;z-index:10;
    background:var(--accent);color:#0a0b09;padding:8px 14px;border-radius:8px;
    font-weight:600;transition:top .15s ease;
  }
  .skip:focus{top:12px}
  .wrap{max-width:1280px;margin:0 auto;padding:28px 24px 40px}
  header.top{
    display:flex;align-items:center;justify-content:space-between;
    gap:20px;flex-wrap:wrap;margin-bottom:26px;
  }
  .brand{display:flex;align-items:center;gap:12px}
  .mark{
    display:grid;place-items:center;width:38px;height:38px;border-radius:11px;
    border:1px solid var(--line-strong);background:var(--surface);
    color:var(--accent);font-family:var(--mono);font-size:.82rem;font-weight:500;
    letter-spacing:-.04em;
  }
  h1{font-size:1.06rem;font-weight:600;letter-spacing:-.01em;margin:0}
  .sub{
    margin:1px 0 0;font-size:.7rem;letter-spacing:.13em;text-transform:uppercase;
    color:var(--muted);
  }
  .top-right{display:flex;align-items:center;gap:16px;flex-wrap:wrap}
  .live{
    display:inline-flex;align-items:center;gap:7px;
    font-family:var(--mono);font-size:.72rem;letter-spacing:.06em;
    text-transform:uppercase;color:var(--muted);
  }
  .live .dot{
    width:7px;height:7px;border-radius:50%;background:var(--ok);
    box-shadow:0 0 0 3px rgba(94,207,135,.14);
    animation:pulse 2.4s ease-in-out infinite;
  }
  .live.offline .dot{background:var(--bad);box-shadow:0 0 0 3px rgba(229,103,95,.14);animation:none}
  @keyframes pulse{50%{opacity:.45}}
  .updated{font-family:var(--mono);font-size:.72rem;color:var(--muted)}
  .btn{
    appearance:none;font:inherit;font-size:.8rem;font-weight:500;
    color:var(--text);background:var(--surface);
    border:1px solid var(--line-strong);border-radius:10px;
    padding:8px 14px;cursor:pointer;
    transition:border-color .15s ease,background .15s ease;
  }
  .btn:hover{border-color:var(--muted);background:var(--surface-2)}
  .btn:disabled{opacity:.5;cursor:progress}

  .kpis{
    display:grid;grid-template-columns:repeat(4,minmax(0,1fr));
    gap:10px;margin:0 0 22px;padding:0;
  }
  .kpi{
    background:var(--surface);border:1px solid var(--line);
    border-radius:var(--radius);padding:14px 16px;
  }
  .kpi dt{
    font-size:.7rem;letter-spacing:.09em;text-transform:uppercase;color:var(--muted);
  }
  .kpi dd{
    margin:7px 0 0;font-family:var(--mono);font-size:1.45rem;font-weight:500;
    line-height:1.1;font-variant-numeric:tabular-nums;letter-spacing:-.02em;
  }
  .kpi dd .unit{font-size:.72rem;color:var(--muted);letter-spacing:0;margin-left:3px}
  .kpi--health dd{color:var(--accent)}
  .kpi--ok dd{color:var(--ok)}
  .kpi--warn dd{color:var(--warn)}
  .kpi--bad dd{color:var(--bad)}

  .panel{
    background:var(--surface);border:1px solid var(--line);
    border-radius:var(--radius);overflow:hidden;
  }
  .panel-head{
    display:flex;align-items:baseline;justify-content:space-between;gap:12px;
    padding:16px 18px 0;
  }
  .panel-head h2{font-size:.95rem;font-weight:600;margin:0;letter-spacing:-.01em}
  .count{font-family:var(--mono);font-size:.72rem;color:var(--muted)}
  .toolbar{
    display:flex;align-items:center;justify-content:space-between;gap:14px;
    flex-wrap:wrap;padding:14px 18px 16px;
  }
  .search input{
    width:min(320px,76vw);font:inherit;font-size:.82rem;
    color:var(--text);background:var(--bg);
    border:1px solid var(--line-strong);border-radius:10px;
    padding:9px 12px;
  }
  .search input::placeholder{color:var(--muted)}
  .chips{display:flex;gap:6px;flex-wrap:wrap}
  .chip{
    appearance:none;font:inherit;font-size:.76rem;font-weight:500;
    color:var(--muted);background:transparent;
    border:1px solid var(--line);border-radius:999px;
    padding:6px 11px;cursor:pointer;
    transition:color .15s ease,border-color .15s ease,background .15s ease;
  }
  .chip:hover{color:var(--text);border-color:var(--line-strong)}
  .chip[aria-pressed="true"]{
    color:var(--accent);border-color:rgba(214,242,100,.55);
    background:rgba(214,242,100,.08);
  }
  .chip .n{font-family:var(--mono);opacity:.7;margin-left:4px}
  .selects{display:flex;gap:8px;flex-wrap:wrap;align-items:center}
  .selects select{
    font:inherit;font-size:.76rem;color:var(--text);background:var(--bg);
    border:1px solid var(--line-strong);border-radius:9px;padding:7px 9px;
    max-width:180px;
  }
  .selects label{font-size:.72rem;color:var(--muted)}
  .export{display:flex;gap:8px;flex-wrap:wrap}
  .btn--sm{padding:6px 10px;font-size:.74rem}

  .table-wrap{max-height:min(62vh,640px);overflow:auto}
  table{width:100%;border-collapse:collapse;font-size:.83rem}
  caption{caption-side:top}
  thead th{
    position:sticky;top:0;z-index:2;padding:0;
    background:var(--surface);border-top:1px solid var(--line);
    border-bottom:1px solid var(--line-strong);text-align:left;
  }
  thead th button{
    appearance:none;width:100%;font:inherit;font-size:.7rem;font-weight:500;
    letter-spacing:.08em;text-transform:uppercase;color:var(--muted);
    background:transparent;border:0;padding:11px 14px;cursor:pointer;
    text-align:left;white-space:nowrap;
  }
  thead th button:hover{color:var(--text)}
  .th-unit{
    text-transform:none;letter-spacing:0;font-weight:400;
    opacity:.65;margin-left:2px;
  }
  th.num button{text-align:right}
  th[aria-sort="ascending"] button,
  th[aria-sort="descending"] button{color:var(--accent)}
  th[aria-sort="ascending"] button::after{content:" ↑"}
  th[aria-sort="descending"] button::after{content:" ↓"}
  tbody td{
    padding:10px 14px;border-bottom:1px solid var(--line);
    white-space:nowrap;vertical-align:middle;
  }
  tbody tr:last-child td{border-bottom:0}
  tbody tr:hover td{background:var(--surface-2)}
  .num{text-align:right;font-family:var(--mono);font-variant-numeric:tabular-nums}
  .model{
    font-family:var(--mono);font-size:.79rem;color:var(--text);
    display:inline-block;max-width:360px;overflow:hidden;
    text-overflow:ellipsis;vertical-align:bottom;
  }
  .model-link{
    appearance:none;border:0;background:transparent;padding:0;margin:0;
    font:inherit;color:inherit;cursor:pointer;text-align:left;
    display:inline-flex;align-items:center;gap:6px;max-width:380px;
  }
  .model-link:hover{color:var(--accent)}
  .model-link code{overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
  .flag{font-size:.72rem;line-height:1}
  .flag.err{color:var(--bad)}
  .flag.fp{color:var(--warn)}
  .tag{font-family:var(--mono);font-size:.66rem;color:var(--muted);
    border:1px solid var(--line);border-radius:999px;padding:1px 7px}
  .when{font-family:var(--mono);font-size:.74rem;color:var(--muted)}
  .muted{color:var(--muted)}
  .v-ok{color:var(--ok)}
  .v-warn{color:var(--warn)}
  .v-bad{color:var(--bad)}
  .badge{
    display:inline-flex;align-items:center;gap:6px;
    font-size:.7rem;font-weight:600;letter-spacing:.02em;
    padding:3px 9px;border-radius:999px;border:1px solid;
  }
  .badge::before{content:"";width:5px;height:5px;border-radius:50%;background:currentColor}
  .badge.stable{color:var(--ok);border-color:rgba(94,207,135,.35);background:rgba(94,207,135,.1)}
  .badge.unstable{color:var(--warn);border-color:rgba(224,179,65,.35);background:rgba(224,179,65,.1)}
  .badge.dead{color:var(--bad);border-color:rgba(229,103,95,.35);background:rgba(229,103,95,.1)}
  .badge.unknown{color:var(--muted);border-color:var(--line-strong);background:rgba(143,152,163,.08)}
  .empty{
    padding:40px 24px 48px;text-align:center;color:var(--muted);font-size:.86rem;
  }
  .empty strong{display:block;color:var(--text);font-weight:500;margin-bottom:6px}
  .note{padding:0 18px 16px;font-size:.74rem;color:var(--muted);min-height:1em}
  .note.err{color:var(--bad)}
  footer{
    display:flex;justify-content:space-between;gap:14px;flex-wrap:wrap;
    margin-top:20px;font-size:.74rem;color:var(--muted);
  }
  footer .links{display:flex;gap:14px}

  .backdrop{
    position:fixed;inset:0;background:rgba(0,0,0,.55);z-index:20;
    opacity:0;transition:opacity .16s ease;
  }
  .backdrop[hidden]{display:none}
  .backdrop.open{opacity:1}
  .drawer{
    position:fixed;top:0;right:0;bottom:0;width:min(560px,94vw);z-index:21;
    background:var(--surface);border-left:1px solid var(--line-strong);
    transform:translateX(102%);transition:transform .18s ease;
    display:flex;flex-direction:column;
  }
  .drawer.open{transform:none}
  .drawer-head{
    display:flex;align-items:center;justify-content:space-between;gap:12px;
    padding:18px 20px;border-bottom:1px solid var(--line);
  }
  .drawer-head h2{font-size:.95rem;margin:0;font-family:var(--mono);overflow:hidden;text-overflow:ellipsis}
  .drawer-body{padding:18px 20px 28px;overflow:auto}
  .detail-kpis{display:grid;grid-template-columns:repeat(3,minmax(0,1fr));gap:8px;margin:0 0 18px}
  .detail-kpis div{background:var(--bg);border:1px solid var(--line);border-radius:10px;padding:9px 11px}
  .detail-kpis dt{font-size:.64rem;letter-spacing:.08em;text-transform:uppercase;color:var(--muted)}
  .detail-kpis dd{margin:4px 0 0;font-family:var(--mono);font-size:1rem}
  .chart-row{display:grid;grid-template-columns:52px 1fr;gap:10px;align-items:center;margin:0 0 12px}
  .chart-row .label{font-size:.68rem;color:var(--muted);text-transform:uppercase;letter-spacing:.06em}
  .chart-row svg{width:100%;height:44px;display:block}
  .detail-table{width:100%;border-collapse:collapse;font-size:.74rem;margin-top:6px}
  .detail-table th{position:static;padding:6px 8px;border-bottom:1px solid var(--line-strong);color:var(--muted);text-align:left;font-weight:500}
  .detail-table td{padding:6px 8px;border-bottom:1px solid var(--line);white-space:nowrap}
  .detail-table td.msg{max-width:170px;overflow:hidden;text-overflow:ellipsis;color:var(--bad)}
  .detail-empty{color:var(--muted);font-size:.8rem;padding:10px 0}
  body.locked{overflow:hidden}

  @media (max-width:900px){
    .kpis{grid-template-columns:repeat(2,minmax(0,1fr))}
  }
  @media (max-width:640px){
    .wrap{padding:20px 14px 32px}
    .model{max-width:220px}
  }
  @media (prefers-reduced-motion: reduce){
    *{animation:none !important;transition:none !important}
  }
</style>
</head>
<body>
<a class="skip" href="#models">Перейти к таблице</a>
<div class="wrap">
  <header class="top">
    <div class="brand">
      <span class="mark" aria-hidden="true">rb</span>
      <div>
        <h1>ReformBoss</h1>
        <p class="sub">Мониторинг моделей</p>
      </div>
    </div>
    <div class="top-right">
      <span class="live" id="live"><span class="dot" aria-hidden="true"></span>live</span>
      <span class="updated" id="updated">–</span>
      <button class="btn" id="refresh" type="button">Обновить</button>
    </div>
  </header>

  <main>
    <dl class="kpis" aria-label="Ключевые показатели">
      <div class="kpi"><dt>Моделей</dt><dd id="kpi-models">–</dd></div>
      <div class="kpi kpi--health"><dt>Health</dt><dd id="kpi-health">–</dd></div>
      <div class="kpi kpi--ok"><dt>Stable</dt><dd id="kpi-stable">–</dd></div>
      <div class="kpi kpi--warn"><dt>Unstable</dt><dd id="kpi-unstable">–</dd></div>
      <div class="kpi kpi--bad"><dt>Dead</dt><dd id="kpi-dead">–</dd></div>
      <div class="kpi"><dt>Ср. TTFT</dt><dd id="kpi-ttft">–</dd></div>
      <div class="kpi"><dt>Ср. TTS</dt><dd id="kpi-tts">–</dd></div>
      <div class="kpi"><dt>Ср. TPS</dt><dd id="kpi-tps">–</dd></div>
    </dl>

    <section class="panel" aria-labelledby="models-title">
      <div class="panel-head">
        <h2 id="models-title">Модели</h2>
        <span class="count" id="count">–</span>
      </div>
      <div class="toolbar">
        <div class="search">
          <label class="sr-only" for="q">Поиск по названию модели</label>
          <input id="q" type="search" placeholder="Поиск модели…" autocomplete="off" spellcheck="false">
        </div>
        <div class="selects">
          <label for="owner">Провайдер</label>
          <select id="owner"><option value="">все</option></select>
          <label for="tag">Тег</label>
          <select id="tag"><option value="">все</option></select>
        </div>
        <div class="chips" role="group" aria-label="Фильтр по статусу">
          <button class="chip" type="button" data-status="all" aria-pressed="true">Все <span class="n" id="n-all">0</span></button>
          <button class="chip" type="button" data-status="stable" aria-pressed="false">Stable <span class="n" id="n-stable">0</span></button>
          <button class="chip" type="button" data-status="unstable" aria-pressed="false">Unstable <span class="n" id="n-unstable">0</span></button>
          <button class="chip" type="button" data-status="dead" aria-pressed="false">Dead <span class="n" id="n-dead">0</span></button>
        </div>
        <div class="export">
          <a class="btn btn--sm" href="/export.csv" download>CSV</a>
          <a class="btn btn--sm" href="/export.json" download>JSON</a>
        </div>
      </div>
      <div class="table-wrap">
        <table id="models">
          <caption class="sr-only">Модели: статус, доля успешных проб, задержки TTFT и TTS, скорость TPS, число проверок.</caption>
          <thead>
            <tr>
              <th scope="col" aria-sort="none"><button type="button" data-sort="id" title="Идентификатор модели">Модель</button></th>
              <th scope="col" aria-sort="ascending"><button type="button" data-sort="status" title="Статус по последним проверкам">Статус</button></th>
              <th scope="col" class="num" aria-sort="none"><button type="button" data-sort="success_rate" title="Доля успешных проверок">Success</button></th>
              <th scope="col" class="num" aria-sort="none"><button type="button" data-sort="avg_ttft" title="Время до первого токена">TTFT <span class="th-unit">s</span></button></th>
              <th scope="col" class="num" aria-sort="none"><button type="button" data-sort="avg_tts" title="Время до второго токена">TTS <span class="th-unit">s</span></button></th>
              <th scope="col" class="num" aria-sort="none"><button type="button" data-sort="avg_tps" title="Эффективная скорость: токенов в секунду за всё время ответа">TPS <span class="th-unit">tok/s</span></button></th>
              <th scope="col" class="num" aria-sort="none"><button type="button" data-sort="total" title="Всего проверок и успешных">Проверки</button></th>
              <th scope="col" aria-sort="none"><button type="button" data-sort="last_seen" title="Время последней проверки">Последний</button></th>
            </tr>
          </thead>
          <tbody id="rows"></tbody>
        </table>
        <div class="empty" id="empty" hidden></div>
      </div>
      <p class="note" id="note" aria-live="polite"></p>
    </section>
  </main>

  <div class="backdrop" id="backdrop" hidden></div>
  <aside class="drawer" id="drawer" aria-hidden="true" aria-labelledby="drawer-title">
    <div class="drawer-head">
      <h2 id="drawer-title">Модель</h2>
      <button class="btn btn--sm" id="drawer-close" type="button">Закрыть</button>
    </div>
    <div class="drawer-body" id="drawer-body"></div>
  </aside>

  <footer>
    <span>rb-tui · автообновление каждые 30 с</span>
    <span class="links">
      <a href="/api/view">JSON /api/view</a>
      <a href="/health">health</a>
    </span>
  </footer>
</div>

<script>
(() => {
  "use strict";

  const INITIAL = __INITIAL__;
  const STATUS_ORDER = {stable: 0, unstable: 1, dead: 2, unknown: 3};
  const state = {
    view: INITIAL,
    query: "",
    status: "all",
    owner: "",
    tag: "",
    sort: {key: "status", dir: 1},
  };

  const $ = (id) => document.getElementById(id);
  const rowsEl = $("rows");
  const emptyEl = $("empty");
  const noteEl = $("note");
  const liveEl = $("live");
  const refreshEl = $("refresh");
  const ownerEl = $("owner");
  const tagEl = $("tag");
  const drawerEl = $("drawer");
  const drawerBody = $("drawer-body");
  const drawerTitle = $("drawer-title");
  const backdropEl = $("backdrop");
  const closeEl = $("drawer-close");

  function esc(value) {
    return String(value).replace(/[&<>"']/g, (c) => (
      {"&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;"}[c]
    ));
  }

  function num(value, digits) {
    if (value === null || value === undefined) return "–";
    return Number(value).toLocaleString("ru-RU", {
      minimumFractionDigits: digits,
      maximumFractionDigits: digits,
    });
  }

  function unit(value, suffix) {
    return value === null || value === undefined
      ? '<span class="muted">–</span>'
      : num(value, suffix === " tok/s" ? 1 : 3) + `<span class="unit">${suffix}</span>`;
  }

  function level(value, ok, warn) {
    if (value === null || value === undefined) return "muted";
    if (value >= ok) return "v-ok";
    if (value >= warn) return "v-warn";
    return "v-bad";
  }

  function delayLevel(value) {
    if (value === null || value === undefined) return "muted";
    if (value < 2) return "v-ok";
    if (value < 5) return "v-warn";
    return "v-bad";
  }

  function fmt(value, digits, suffix) {
    return value === null || value === undefined
      ? "–"
      : num(value, digits) + (suffix || "");
  }

  function fillSelect(el, values, current) {
    const keep = values.includes(current) ? current : "";
    el.innerHTML = '<option value="">все</option>' + values
      .map((v) => `<option value="${esc(v)}">${esc(v)}</option>`)
      .join("");
    el.value = keep;
    return keep;
  }

  function renderFilterOptions() {
    const models = state.view.models || [];
    const owners = [...new Set(models.map((m) => m.owner).filter(Boolean))].sort();
    const tags = [...new Set(models.map((m) => m.tag).filter(Boolean))].sort();
    state.owner = fillSelect(ownerEl, owners, state.owner);
    state.tag = fillSelect(tagEl, tags, state.tag);
  }

  function renderKpis(v) {
    const c = v.counts || {};
    const a = v.averages || {};
    $("kpi-models").textContent = v.models.length;
    $("kpi-health").textContent = v.health;
    $("kpi-stable").textContent = c.stable || 0;
    $("kpi-unstable").textContent = c.unstable || 0;
    $("kpi-dead").textContent = c.dead || 0;
    $("kpi-ttft").innerHTML = unit(a.ttft, " s");
    $("kpi-tts").innerHTML = unit(a.tts, " s");
    $("kpi-tps").innerHTML = unit(a.tps, " tok/s");
    $("n-all").textContent = v.models.length;
    $("n-stable").textContent = c.stable || 0;
    $("n-unstable").textContent = c.unstable || 0;
    $("n-dead").textContent = c.dead || 0;
    const fp = v.fp_changed || 0;
    $("updated").textContent = "данные на " + v.generated_at
      + (fp ? ` · fingerprint ⚠ ${fp}` : "");
  }

  function visibleRows() {
    const q = state.query.trim().toLowerCase();
    const rows = state.view.models.filter((m) => {
      if (state.status !== "all" && m.status !== state.status) return false;
      if (state.owner && m.owner !== state.owner) return false;
      if (state.tag && m.tag !== state.tag) return false;
      return !q || m.id.toLowerCase().includes(q);
    });

    const {key, dir} = state.sort;
    rows.sort((a, b) => {
      if (key === "status") {
        const d = (STATUS_ORDER[a.status] ?? 9) - (STATUS_ORDER[b.status] ?? 9);
        if (d !== 0) return d * dir;
        if (a.avg_ttft === null || a.avg_ttft === undefined) return 1;
        if (b.avg_ttft === null || b.avg_ttft === undefined) return -1;
        return ((a.avg_ttft - b.avg_ttft) * dir) || a.id.localeCompare(b.id);
      }
      if (key === "id" || key === "last_seen") {
        return String(a[key]).localeCompare(String(b[key])) * dir;
      }
      const av = a[key];
      const bv = b[key];
      if (av === null || av === undefined) return 1;
      if (bv === null || bv === undefined) return -1;
      return (av - bv) * dir;
    });
    return rows;
  }

  function rowHtml(m) {
    const flags =
      (m.last_error ? `<span class="flag err" title="Последняя ошибка: ${esc(m.last_error)}">⚠</span>` : "")
      + (m.fp_changed ? '<span class="flag fp" title="fingerprint менялся: модель могли подменить">◆</span>' : "");
    const tag = m.tag ? `<span class="tag">${esc(m.tag)}</span>` : "";
    return `<tr>
      <td><button class="model-link" type="button" data-model="${esc(m.id)}" title="Открыть карточку модели">
        <code>${esc(m.id)}</code>${flags}${tag}
      </button></td>
      <td><span class="badge ${esc(m.status)}">${esc(m.status)}</span></td>
      <td class="num ${level(m.success_rate, 80, 30)}">${m.success_rate}%</td>
      <td class="num ${delayLevel(m.avg_ttft)}">${num(m.avg_ttft, 3)}</td>
      <td class="num ${delayLevel(m.avg_tts)}">${num(m.avg_tts, 3)}</td>
      <td class="num ${level(m.avg_tps, 15, 5)}">${num(m.avg_tps, 1)}</td>
      <td class="num">${m.total}<span class="muted"> · ${m.ok} ok</span></td>
      <td class="when">${esc(m.last_seen)}</td>
    </tr>`;
  }

  function sparkline(values, color) {
    const points = [];
    let lo = Infinity, hi = -Infinity;
    values.forEach((v) => {
      if (v === null || v === undefined) return;
      lo = Math.min(lo, v);
      hi = Math.max(hi, v);
    });
    if (!Number.isFinite(lo)) return '<div class="detail-empty">нет данных</div>';
    const w = 260, h = 40, pad = 4, span = hi - lo || 1;
    values.forEach((v, i) => {
      if (v === null || v === undefined) return;
      points.push([
        pad + i * (w - pad * 2) / Math.max(1, values.length - 1),
        h - pad - (v - lo) / span * (h - pad * 2),
      ]);
    });
    if (points.length < 2) return '<div class="detail-empty">мало данных для графика</div>';
    const d = points.map((p, i) => `${i ? "L" : "M"}${p[0].toFixed(1)} ${p[1].toFixed(1)}`).join(" ");
    return `<svg viewBox="0 0 ${w} ${h}" preserveAspectRatio="none" role="img" aria-label="график">
      <path d="${d}" fill="none" stroke="${color}" stroke-width="1.6" vector-effect="non-scaling-stroke"/>
    </svg>`;
  }

  function openDrawer() {
    backdropEl.hidden = false;
    requestAnimationFrame(() => {
      backdropEl.classList.add("open");
      drawerEl.classList.add("open");
    });
    drawerEl.setAttribute("aria-hidden", "false");
    document.body.classList.add("locked");
    closeEl.focus();
  }

  function closeDrawer() {
    drawerEl.classList.remove("open");
    backdropEl.classList.remove("open");
    drawerEl.setAttribute("aria-hidden", "true");
    document.body.classList.remove("locked");
    setTimeout(() => { backdropEl.hidden = true; }, 180);
  }

  function renderDetail(data) {
    const s = data.stats || {};
    const hist = data.history || [];
    const fp = s.fp_changed;
    const rows = hist.slice().reverse().slice(0, 12).map((e) => `<tr>
      <td class="when">${esc(e.ts || "")}</td>
      <td class="${e.status === "OK" ? "v-ok" : "v-bad"}">${esc(e.status || "")}</td>
      <td class="num">${fmt(e.ttft, 3)}</td>
      <td class="num">${fmt(e.tts, 3)}</td>
      <td class="num">${fmt(e.tps, 1)}</td>
      <td class="msg" title="${esc(e.msg || "")}">${esc(e.msg || "")}</td>
    </tr>`).join("");

    drawerBody.innerHTML = `
      <dl class="detail-kpis">
        <div><dt>Статус</dt><dd class="${s.status === "stable" ? "v-ok" : (s.status === "dead" ? "v-bad" : "v-warn")}">${esc(s.status || "–")}</dd></div>
        <div><dt>Success</dt><dd>${s.success_rate != null ? s.success_rate + "%" : "–"}</dd></div>
        <div><dt>Проверок</dt><dd>${s.total ?? "–"}</dd></div>
        <div><dt>Ср. TTFT</dt><dd>${fmt(s.avg_ttft, 3, "s")}</dd></div>
        <div><dt>Ср. TTS</dt><dd>${fmt(s.avg_tts, 3, "s")}</dd></div>
        <div><dt>Ср. TPS</dt><dd>${fmt(s.avg_tps, 1)}</dd></div>
      </dl>
      <div class="chart-row"><span class="label">TTFT</span>${sparkline(hist.map((e) => e.ttft), "#e9ecef")}</div>
      <div class="chart-row"><span class="label">TTS</span>${sparkline(hist.map((e) => e.tts), "#8f98a3")}</div>
      <div class="chart-row"><span class="label">TPS</span>${sparkline(hist.map((e) => e.tps), "#d6f264")}</div>
      ${fp ? `<p class="note err">fingerprint сменился: ${esc(fp.from || "")} → ${esc(fp.to || "")}</p>` : ""}
      ${s.last_error ? `<p class="note err">последняя ошибка: ${esc(s.last_error)}</p>` : ""}
      <table class="detail-table">
        <thead><tr><th>Когда</th><th>Статус</th><th>TTFT</th><th>TTS</th><th>TPS</th><th>Ошибка</th></tr></thead>
        <tbody>${rows || '<tr><td colspan="6" class="detail-empty">проб ещё нет</td></tr>'}</tbody>
      </table>`;
  }

  async function openModel(modelId) {
    drawerTitle.textContent = modelId;
    drawerBody.innerHTML = '<div class="detail-empty">загружаю историю…</div>';
    openDrawer();
    try {
      const res = await fetch("/api/model/" + encodeURIComponent(modelId), {cache: "no-store"});
      if (!res.ok) throw new Error("HTTP " + res.status);
      renderDetail(await res.json());
    } catch (err) {
      drawerBody.innerHTML = `<div class="detail-empty v-bad">не удалось загрузить модель: ${esc(err.message)}</div>`;
    }
  }

  function render() {
    const v = state.view;
    renderKpis(v);

    const rows = visibleRows();
    rowsEl.innerHTML = rows.map(rowHtml).join("");
    $("count").textContent = rows.length === v.models.length
      ? `${v.models.length} моделей`
      : `${rows.length} из ${v.models.length}`;

    if (rows.length === 0) {
      emptyEl.hidden = false;
      if (v.models.length === 0) {
        emptyEl.innerHTML = "<strong>Пока нет данных</strong>Запусти <code>rb-tui sync</code> или <code>rb-tui test</code>, чтобы собрать первые метрики.";
      } else {
        emptyEl.innerHTML = "<strong>Ничего не найдено</strong>Измени поиск или сбрось фильтры.";
      }
    } else {
      emptyEl.hidden = true;
    }

    document.querySelectorAll("th[aria-sort]").forEach((th) => {
      const button = th.querySelector("button[data-sort]");
      if (!button) return;
      if (button.dataset.sort === state.sort.key) {
        th.setAttribute("aria-sort", state.sort.dir === 1 ? "ascending" : "descending");
      } else {
        th.setAttribute("aria-sort", "none");
      }
    });
  }

  async function refresh() {
    refreshEl.disabled = true;
    try {
      const res = await fetch("/api/view", {cache: "no-store"});
      if (!res.ok) throw new Error("HTTP " + res.status);
      state.view = await res.json();
      renderFilterOptions();
      render();
      liveEl.classList.remove("offline");
      noteEl.classList.remove("err");
      noteEl.textContent = "обновлено " + new Date().toLocaleTimeString("ru-RU");
    } catch (err) {
      liveEl.classList.add("offline");
      noteEl.classList.add("err");
      noteEl.textContent = "нет связи с сервером: " + err.message;
    } finally {
      refreshEl.disabled = false;
    }
  }

  $("q").addEventListener("input", (e) => {
    state.query = e.target.value;
    render();
  });

  ownerEl.addEventListener("change", (e) => {
    state.owner = e.target.value;
    render();
  });

  tagEl.addEventListener("change", (e) => {
    state.tag = e.target.value;
    render();
  });

  rowsEl.addEventListener("click", (e) => {
    const button = e.target.closest("[data-model]");
    if (button) openModel(button.dataset.model);
  });

  closeEl.addEventListener("click", closeDrawer);
  backdropEl.addEventListener("click", closeDrawer);
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && drawerEl.classList.contains("open")) closeDrawer();
  });

  document.querySelectorAll(".chip").forEach((chip) => {
    chip.addEventListener("click", () => {
      state.status = chip.dataset.status;
      document.querySelectorAll(".chip").forEach((c) => {
        c.setAttribute("aria-pressed", String(c === chip));
      });
      render();
    });
  });

  document.querySelectorAll("th button[data-sort]").forEach((button) => {
    button.addEventListener("click", () => {
      const key = button.dataset.sort;
      if (state.sort.key === key) {
        state.sort.dir *= -1;
      } else {
        state.sort = {key, dir: 1};
      }
      render();
    });
  });

  refreshEl.addEventListener("click", refresh);

  setInterval(() => {
    if (!document.hidden) refresh();
  }, 30000);

  renderFilterOptions();
  render();
  noteEl.textContent = "данные на " + state.view.generated_at;
})();
</script>
</body>
</html>
"##;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::{add_metric, save_metrics, Metrics};
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::Arc;

    fn paths_in(directory: &Path) -> AppPaths {
        AppPaths::new(directory.join("opencode.json"), directory.to_path_buf())
    }

    fn sample_metrics() -> Metrics {
        let mut data = Metrics::new();
        for _ in 0..3 {
            add_metric(
                &mut data,
                "alpha/model",
                "OK",
                Some(1.0),
                Some(2.0),
                11,
                "",
                "",
                Some(1.5),
            );
        }
        for _ in 0..3 {
            add_metric(
                &mut data,
                "beta/model",
                "ERR",
                None,
                Some(0.2),
                0,
                "",
                "no_channel_for_model",
                None,
            );
        }
        data
    }

    fn dashboard_in(directory: &Path) -> Dashboard {
        let paths = paths_in(directory);
        paths.ensure_cache().unwrap();
        save_metrics(&paths.metrics_history(), &sample_metrics()).unwrap();
        fs::write(paths.state(), r#"{"owned":{"alpha/model":"deepseek"}}"#).unwrap();
        fs::write(paths.tags(), r#"{"alpha/model":"coding"}"#).unwrap();
        Dashboard::new(paths)
    }

    fn listen() -> (tiny_http::Server, u16) {
        let server = tiny_http::Server::http("127.0.0.1:0").expect("локальный сервер");
        let port = server.server_addr().to_ip().expect("IPv4-адрес").port();
        (server, port)
    }

    #[test]
    fn status_without_state_is_not_running() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        let info = serve_status(&paths, None, None);
        assert!(!info.running);
        assert_eq!(info.url, "http://127.0.0.1:9090");
        assert_eq!(info.pid, None);
        assert_eq!(info.uptime, None);
        let value = info.to_value();
        assert_eq!(value["running"], false);
        assert!(value["pid"].is_null());
    }

    #[test]
    fn state_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        let (_server, port) = listen();
        state_write(&paths.serve_state(), "127.0.0.1", port);
        let info = serve_status(&paths, None, None);
        assert!(info.running);
        assert_eq!(info.port, port);
        assert_eq!(info.pid, Some(std::process::id() as i64));
        assert!(info.uptime.unwrap_or(-1) >= 0);
    }

    #[test]
    fn stop_falls_back_to_the_port_when_pid_is_gone() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        let (_server, port) = listen();
        state_write(&paths.serve_state(), "127.0.0.1", port);
        let mut payload: Value =
            serde_json::from_str(&fs::read_to_string(paths.serve_state()).unwrap()).unwrap();
        payload["pid"] = json!(99_999_999);
        fs::write(paths.serve_state(), payload.to_string()).unwrap();
        let (ok, message) = stop_serve(&paths, None, None);
        assert!(!ok, "{message}");
        assert!(message.contains("99999999"), "{message}");
    }

    #[test]
    fn stop_without_state_reports_and_keeps_quiet() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        let (ok, message) = stop_serve(&paths, None, None);
        assert!(!ok);
        assert!(message.contains("не запущен"), "{message}");
    }

    #[test]
    fn stale_state_is_dropped() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        let (_server, port) = listen();
        let free = {
            let probe = TcpListener::bind("127.0.0.1:0").unwrap();
            probe.local_addr().unwrap().port()
        };
        assert_ne!(free, port);
        state_write(&paths.serve_state(), "127.0.0.1", free);
        let (ok, message) = stop_serve(&paths, None, None);
        assert!(!ok);
        assert!(message.contains("никто не слушает"), "{message}");
        assert!(!paths.serve_state().exists());
    }

    #[test]
    fn broken_state_file_is_not_fatal() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        fs::write(paths.serve_state(), "{ не json").unwrap();
        assert!(!serve_status(&paths, None, None).running);
        let (ok, _message) = stop_serve(&paths, None, None);
        assert!(!ok);
    }

    #[test]
    fn kill_rejects_junk_pids() {
        assert!(!kill_pid(None));
        assert!(!kill_pid(Some(0)));
        assert!(!kill_pid(Some(-1)));
    }

    #[test]
    fn serve_writes_state_then_removes_it() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        let (server, port) = listen();
        let dashboard = Dashboard::new(paths.clone());
        let stop = Arc::new(AtomicBool::new(false));
        let state_path = paths.serve_state();
        thread::scope(|scope| {
            let stop_ref = stop.clone();
            let server_ref = &server;
            let dashboard_ref = &dashboard;
            let paths_ref = &paths;
            let handle = scope.spawn(move || {
                run_server(
                    server_ref,
                    dashboard_ref,
                    paths_ref,
                    "127.0.0.1",
                    port,
                    &stop_ref,
                );
            });
            for _ in 0..100 {
                if state_path.exists() {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            let seen: Value =
                serde_json::from_str(&fs::read_to_string(&state_path).unwrap()).unwrap();
            assert_eq!(seen["port"], port);
            assert_eq!(seen["pid"], std::process::id() as i64);
            stop.store(true, Ordering::Relaxed);
            handle.join().unwrap();
        });
        assert!(!state_path.exists());
    }

    #[test]
    fn health_reports_version_and_uptime() {
        let tmp = tempfile::tempdir().unwrap();
        let dashboard = dashboard_in(tmp.path());
        let response = dashboard.handle("GET", "/health", None);
        assert_eq!(response.status, 200);
        assert!(response.content_type.starts_with("application/json"));
        let data: Value = serde_json::from_str(&response.body).unwrap();
        assert_eq!(data["status"], "ok");
        assert_eq!(data["version"], env!("CARGO_PKG_VERSION"));
        assert!(data["uptime_seconds"].is_number());
        assert_eq!(data["models"], 2);
    }

    #[test]
    fn api_view_has_owner_tag_and_error_fields() {
        let tmp = tempfile::tempdir().unwrap();
        let dashboard = dashboard_in(tmp.path());
        let response = dashboard.handle("GET", "/api/view", None);
        assert_eq!(response.status, 200);
        let data: Value = serde_json::from_str(&response.body).unwrap();
        let models = data["models"].as_array().unwrap();
        let alpha = models
            .iter()
            .find(|model| model["id"] == "alpha/model")
            .unwrap();
        let beta = models
            .iter()
            .find(|model| model["id"] == "beta/model")
            .unwrap();
        assert_eq!(alpha["owner"], "deepseek");
        assert_eq!(alpha["tag"], "coding");
        assert!(alpha.get("last_error").is_some());
        assert_eq!(beta["last_error"], "no_channel_for_model");
    }

    #[test]
    fn api_model_returns_detail() {
        let tmp = tempfile::tempdir().unwrap();
        let dashboard = dashboard_in(tmp.path());
        let response = dashboard.handle("GET", "/api/model/alpha%2Fmodel", None);
        assert_eq!(response.status, 200);
        let data: Value = serde_json::from_str(&response.body).unwrap();
        assert_eq!(data["model"], "alpha/model");
        assert_eq!(data["history"].as_array().unwrap().len(), 3);
        let missing = dashboard.handle("GET", "/api/model/missing", None);
        assert_eq!(missing.status, 404);
    }

    #[test]
    fn api_metrics_lists_full_stats() {
        let tmp = tempfile::tempdir().unwrap();
        let dashboard = dashboard_in(tmp.path());
        let response = dashboard.handle("GET", "/api/metrics", None);
        assert_eq!(response.status, 200);
        let data: Value = serde_json::from_str(&response.body).unwrap();
        assert_eq!(data["alpha/model"]["status"], "stable");
        assert_eq!(data["alpha/model"]["total"], 3);
        assert_eq!(data["beta/model"]["status"], "dead");
    }

    #[test]
    fn export_routes_return_attachments() {
        let tmp = tempfile::tempdir().unwrap();
        let dashboard = dashboard_in(tmp.path());
        let csv = dashboard.handle("GET", "/export.csv", None);
        assert_eq!(csv.status, 200);
        assert_eq!(csv.content_type, "text/csv; charset=utf-8");
        assert!(csv
            .extra_headers
            .iter()
            .any(|(name, value)| name == "Content-Disposition"
                && value.contains("rb-tui-metrics.csv")));
        assert!(csv.body.lines().next().unwrap().starts_with("model,status"));
        assert!(csv.body.contains("alpha/model"));

        let json_response = dashboard.handle("GET", "/export.json", None);
        assert_eq!(json_response.status, 200);
        assert_eq!(
            json_response.content_type,
            "application/json; charset=utf-8"
        );
        assert!(json_response.extra_headers.iter().any(|(name, value)| {
            name == "Content-Disposition" && value.contains("rb-tui-metrics.json")
        }));
        let data: Value = serde_json::from_str(&json_response.body).unwrap();
        assert_eq!(data["total_models"], 2);
        assert_eq!(data["models"]["alpha/model"]["status"], "stable");
    }

    #[test]
    fn query_string_is_ignored_and_unknown_path_is_404() {
        let tmp = tempfile::tempdir().unwrap();
        let dashboard = dashboard_in(tmp.path());
        let response = dashboard.handle("GET", "/api/view?x=1", None);
        assert_eq!(response.status, 200);
        let missing = dashboard.handle("GET", "/nope", None);
        assert_eq!(missing.status, 404);
        let data: Value = serde_json::from_str(&missing.body).unwrap();
        assert_eq!(data["error"], "not found");
        let post = dashboard.handle("POST", "/health", None);
        assert_eq!(post.status, 405);
    }

    #[test]
    fn index_has_drawer_and_assets() {
        let tmp = tempfile::tempdir().unwrap();
        let dashboard = dashboard_in(tmp.path());
        for target in ["/", "/index.html"] {
            let response = dashboard.handle("GET", target, None);
            assert_eq!(response.status, 200);
            assert_eq!(response.content_type, "text/html; charset=utf-8");
            assert!(response.body.contains("id=\"drawer\""));
            assert!(response.body.contains("href=\"/export.csv\""));
        }
    }

    #[test]
    fn rejects_non_loopback_host_and_accepts_ipv6() {
        let tmp = tempfile::tempdir().unwrap();
        let dashboard = dashboard_in(tmp.path()).local_only();
        let denied = dashboard.handle("GET", "/health", Some("evil.example"));
        assert_eq!(denied.status, 400);
        let data: Value = serde_json::from_str(&denied.body).unwrap();
        assert_eq!(data["error"], "forbidden host");
        for host in ["127.0.0.1:9090", "localhost", "[::1]:9090", " 127.0.0.1 "] {
            let response = dashboard.handle("GET", "/health", Some(host));
            assert_eq!(response.status, 200, "хост {host}");
        }
        let missing = dashboard.handle("GET", "/health", None);
        assert_eq!(missing.status, 400);
    }

    #[test]
    fn render_html_embeds_initial_data() {
        let view = build_view(&sample_metrics(), None, None);
        let html = render_html(&view);
        assert!(!html.contains("__INITIAL__"));
        assert!(html.contains("alpha/model"));
        assert!(html.contains("id=\"kpi-tts\""));
        assert!(html.contains("id=\"drawer\""));
        assert!(html.contains("href=\"/export.csv\""));
    }

    #[test]
    fn render_html_escapes_script_breakout() {
        let mut data = Metrics::new();
        add_metric(
            &mut data,
            "bad</script><b>x",
            "OK",
            Some(1.0),
            Some(2.0),
            11,
            "",
            "",
            Some(1.5),
        );
        let html = render_html(&build_view(&data, None, None));
        assert!(!html.contains("bad</script>"));
        assert!(html.contains("bad\\u003c/script"));
    }

    #[test]
    fn percent_decode_handles_utf8_and_plus() {
        assert_eq!(percent_decode("alpha%2Fmodel"), "alpha/model");
        assert_eq!(percent_decode("a+b"), "a+b");
        assert_eq!(percent_decode("%D0%BC"), "м");
        assert_eq!(percent_decode("%ZZ"), "%ZZ");
        assert_eq!(request_path("/api/view?x=1#top"), "/api/view");
    }

    fn raw_get(port: u16, request: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("подключение");
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut response = String::new();
        let _ = stream.read_to_string(&mut response);
        response
    }

    #[test]
    fn real_server_serves_health_and_checks_host() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = paths_in(tmp.path());
        let (server, port) = listen();
        let dashboard = dashboard_in(tmp.path()).local_only();
        let stop = Arc::new(AtomicBool::new(false));
        thread::scope(|scope| {
            let stop_ref = stop.clone();
            let server_ref = &server;
            let dashboard_ref = &dashboard;
            let paths_ref = &paths;
            let handle = scope.spawn(move || {
                run_server(
                    server_ref,
                    dashboard_ref,
                    paths_ref,
                    "127.0.0.1",
                    port,
                    &stop_ref,
                );
            });
            // Даём циклу сервера встать на приём запросов.
            for _ in 0..100 {
                if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            let ok = raw_get(
                port,
                "GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
            );
            assert!(ok.starts_with("HTTP/1.1 200"), "{ok}");
            assert!(ok.contains("\"status\":\"ok\""), "{ok}");
            let denied = raw_get(
                port,
                "GET /health HTTP/1.1\r\nHost: evil.example\r\nConnection: close\r\n\r\n",
            );
            assert!(denied.starts_with("HTTP/1.1 400"), "{denied}");
            stop.store(true, Ordering::Relaxed);
            handle.join().unwrap();
        });
        assert!(!paths.serve_state().exists());
    }
}
