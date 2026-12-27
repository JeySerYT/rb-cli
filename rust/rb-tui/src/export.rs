//! Экспорт метрик: JSON, CSV и HTML-отчёт.
//!
//! Порт `rb_tui/export.py`. Функции возвращают либо путь, куда записан файл,
//! либо готовый текст, если путь не задан: так же, как Python-версия.
//! CSV экранирует формулы Excel, HTML экранирует идентификаторы моделей.

use std::fs;
use std::path::Path;

use chrono::Local;
use serde_json::{json, Map, Value};

use crate::metrics::{full_stats, health_score, model_status, Metrics};

pub const SCHEMA_VERSION: u32 = 1;

fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            other => out.push(other),
        }
    }
    out
}

fn as_f64(value: Option<&Value>) -> Option<f64> {
    match value {
        Some(Value::Number(number)) => number.as_f64(),
        _ => None,
    }
}

fn num_text(value: Option<&Value>, fallback: &str) -> String {
    match value {
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::String(text)) => text.clone(),
        _ => fallback.to_string(),
    }
}

/// Значение как в Python `value or ""`: ноль и null дают пустую строку.
fn or_empty(value: Option<&Value>) -> String {
    match value {
        Some(Value::Number(number)) => {
            if number.as_f64() == Some(0.0) {
                String::new()
            } else {
                number.to_string()
            }
        }
        Some(Value::String(text)) => text.clone(),
        _ => String::new(),
    }
}

/// Значение как в Python `value or "–"`: ноль и null дают прочерк.
fn or_dash(value: Option<&Value>) -> String {
    match value {
        Some(Value::Number(number)) if number.as_f64() != Some(0.0) => number.to_string(),
        _ => "–".to_string(),
    }
}

fn write_or_return(path: Option<&Path>, content: &str) -> Result<String, String> {
    match path {
        Some(path) => {
            fs::write(path, content).map_err(|error| error.to_string())?;
            Ok(path.display().to_string())
        }
        None => Ok(content.to_string()),
    }
}

/// Экспорт всех метрик в JSON. При `path = None` вернуть текст.
pub fn export_json(metrics: &Metrics, path: Option<&Path>) -> Result<String, String> {
    let mut stats = Map::new();
    for mid in metrics.keys() {
        if let Some(item) = full_stats(metrics, mid) {
            stats.insert(mid.clone(), item);
        }
    }

    let payload = json!({
        "schema_version": SCHEMA_VERSION,
        "tool_version": env!("CARGO_PKG_VERSION"),
        "exported_at": Local::now().format("%Y-%m-%dT%H:%M:%S%.6f").to_string(),
        "health_score": health_score(metrics),
        "total_models": metrics.len(),
        "models": Value::Object(stats),
    });
    let text = serde_json::to_string_pretty(&payload).map_err(|error| error.to_string())?;
    write_or_return(path, &text)
}

fn csv_field(field: &str) -> String {
    let needs_quotes = field
        .chars()
        .any(|ch| matches!(ch, ',' | '"' | '\n' | '\r'));
    if needs_quotes {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_string()
    }
}

fn csv_row(fields: &[String]) -> String {
    let cells: Vec<String> = fields.iter().map(|field| csv_field(field)).collect();
    format!("{}\n", cells.join(","))
}

/// Экранирование имени модели от формул Excel: `=`, `+`, `-`, `@`.
pub fn csv_safe_mid(mid: &str) -> String {
    match mid.chars().next() {
        Some('=') | Some('+') | Some('-') | Some('@') => format!("'{mid}"),
        _ => mid.to_string(),
    }
}

/// Экспорт метрик в CSV. При `path = None` вернуть текст.
pub fn export_csv(metrics: &Metrics, path: Option<&Path>) -> Result<String, String> {
    let mut out = String::new();
    let header = [
        "model",
        "status",
        "success_rate",
        "avg_ttft",
        "avg_tts",
        "avg_tps",
        "min_ttft",
        "max_ttft",
        "total_checks",
        "ok",
        "err",
        "no",
    ];
    out.push_str(&csv_row(
        &header
            .iter()
            .map(|item| (*item).to_string())
            .collect::<Vec<_>>(),
    ));
    for mid in metrics.keys() {
        let Some(stats) = full_stats(metrics, mid) else {
            continue;
        };
        let row = vec![
            csv_safe_mid(mid),
            stats["status"].as_str().unwrap_or("unknown").to_string(),
            stats["success_rate"].to_string(),
            or_empty(stats.get("avg_ttft")),
            or_empty(stats.get("avg_tts")),
            or_empty(stats.get("avg_tps")),
            or_empty(stats.get("min_ttft")),
            or_empty(stats.get("max_ttft")),
            stats["total"].to_string(),
            stats["ok"].to_string(),
            stats["err"].to_string(),
            stats["no"].to_string(),
        ];
        out.push_str(&csv_row(&row));
    }
    write_or_return(path, &out)
}

fn status_color(status: &str) -> &'static str {
    match status {
        "stable" => "#22c55e",
        "unstable" => "#eab308",
        "dead" => "#ef4444",
        _ => "#6b7280",
    }
}

/// Экспорт HTML-отчёта. При `path = None` вернуть текст.
pub fn export_html(metrics: &Metrics, path: Option<&Path>) -> Result<String, String> {
    let hs = health_score(metrics);
    let mut rows = String::new();
    for mid in metrics.keys() {
        let Some(stats) = full_stats(metrics, mid) else {
            continue;
        };
        let status = stats["status"].as_str().unwrap_or("unknown");
        let color = status_color(status);
        let avg_t = or_dash(stats.get("avg_ttft"));
        let ttft_bar = match as_f64(stats.get("avg_ttft")).filter(|value| *value != 0.0) {
            Some(value) => {
                let width = (value / 5.0 * 100.0).min(100.0);
                format!("<div class=\"bar\" style=\"width:{width}%\"></div>")
            }
            None => String::new(),
        };
        let avg_s = or_dash(stats.get("avg_tts"));
        let avg_p = or_dash(stats.get("avg_tps"));
        let first = escape_html(&num_text(stats.get("first_seen"), "None"));
        let last = escape_html(&num_text(stats.get("last_seen"), "None"));
        let total = stats["total"].to_string();
        let ok = stats["ok"].to_string();
        let err = stats["err"].to_string();
        let rate = stats["success_rate"].to_string();
        rows.push_str(&format!(
            "\n        <tr>\n            <td><code>{}</code></td>\n            <td><span class=\"badge\" style=\"background:{color}\">{}</span></td>\n            <td>{rate}%</td>\n            <td>{avg_t}s{ttft_bar}</td>\n            <td>{avg_s}s</td>\n            <td>{avg_p}</td>\n            <td>{total} ({ok} OK / {err} ERR)</td>\n            <td title=\"first: {first}, last: {last}\">{first}</td>\n        </tr>",
            escape_html(mid),
            escape_html(status),
        ));
    }

    let stable_n = metrics
        .keys()
        .filter(|mid| model_status(metrics, mid) == "stable")
        .count();
    let unstable_n = metrics
        .keys()
        .filter(|mid| model_status(metrics, mid) == "unstable")
        .count();
    let dead_n = metrics
        .keys()
        .filter(|mid| model_status(metrics, mid) == "dead")
        .count();
    let health_color = if hs >= 70 { "#22c55e" } else { "#eab308" };
    let stamp = Local::now().format("%d.%m.%Y %H:%M").to_string();

    let html = format!(
        r#"<!DOCTYPE html>
<html lang="ru">
<head>
<meta charset="UTF-8">
<meta name="viewport" content="width=device-width, initial-scale=1.0">
<title>ReformBoss Dashboard</title>
<style>
  * {{ margin:0; padding:0; box-sizing:border-box; }}
  body {{ font-family:system-ui,-apple-system,sans-serif; background:#0f172a; color:#e2e8f0; padding:2rem; }}
  h1 {{ font-size:1.5rem; margin-bottom:0.5rem; }}
  .stats {{ display:flex; gap:1rem; margin:1.5rem 0; flex-wrap:wrap; }}
  .stat-card {{ background:#1e293b; padding:1rem 1.5rem; border-radius:12px; min-width:120px; }}
  .stat-card .num {{ font-size:2rem; font-weight:700; }}
  .stat-card .label {{ font-size:0.8rem; color:#94a3b8; }}
  table {{ width:100%; border-collapse:collapse; margin-top:1rem; }}
  th, td {{ text-align:left; padding:0.6rem 0.8rem; border-bottom:1px solid #1e293b; font-size:0.85rem; }}
  th {{ color:#94a3b8; font-weight:600; cursor:pointer; }}
  th:hover {{ color:#e2e8f0; }}
  tr:hover td {{ background:#1e293b; }}
  code {{ font-family:'JetBrains Mono','Fira Code',monospace; }}
  .badge {{ display:inline-block; padding:2px 8px; border-radius:999px; color:#fff; font-size:0.75rem; font-weight:600; }}
  .bar {{ height:4px; background:#3b82f6; border-radius:2px; margin-top:4px; }}
  .footer {{ margin-top:2rem; font-size:0.8rem; color:#64748b; text-align:center; }}
  .green {{ color:#22c55e; }}
  .red {{ color:#ef4444; }}
</style>
</head>
<body>
<h1>🤖 ReformBoss Dashboard</h1>
<p style="color:#94a3b8;">{stamp}</p>
<div class="stats">
  <div class="stat-card">
    <div class="num" style="color:#3b82f6;">{count}</div>
    <div class="label">Моделей</div>
  </div>
  <div class="stat-card">
    <div class="num green">{stable_n}</div>
    <div class="label">Stable</div>
  </div>
  <div class="stat-card">
    <div class="num" style="color:#eab308;">{unstable_n}</div>
    <div class="label">Unstable</div>
  </div>
  <div class="stat-card">
    <div class="num red">{dead_n}</div>
    <div class="label">Dead</div>
  </div>
  <div class="stat-card">
    <div class="num" style="color:{health_color}">{hs}</div>
    <div class="label">Health Score</div>
  </div>
</div>
<table id="table">
<thead>
  <tr><th>Модель</th><th>Статус</th><th>Success</th><th>TTFT</th><th>TTS</th><th>TPS</th><th>Проверки</th><th>Появилась</th></tr>
</thead>
<tbody>
{rows}
</tbody>
</table>
<div class="footer">rb-tui · обновлено {stamp}</div>
<script>
  // Сортировка по клику на заголовок
  document.querySelectorAll('th').forEach((th, i) => {{
    th.addEventListener('click', () => {{
      const tbody = document.querySelector('tbody');
      const rows = Array.from(tbody.querySelectorAll('tr'));
      const dir = th.classList.toggle('asc') ? 1 : -1;
      rows.sort((a, b) => {{
        const ca = a.cells[i].textContent.trim();
        const cb = b.cells[i].textContent.trim();
        const na = parseFloat(ca), nb = parseFloat(cb);
        return (isNaN(na) || isNaN(nb) ? ca.localeCompare(cb) : na - nb) * dir;
      }});
      rows.forEach(r => tbody.appendChild(r));
    }});
  }});
</script>
</body>
</html>"#,
        count = metrics.len(),
    );
    write_or_return(path, &html)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::{add_metric, Metrics};
    use serde_json::Value;

    fn sample() -> Metrics {
        let mut data = Metrics::new();
        for _ in 0..3 {
            add_metric(
                &mut data,
                "model-x",
                "OK",
                Some(1.0),
                Some(1.0),
                3,
                "",
                "",
                None,
            );
        }
        data
    }

    fn one_model(mid: &str) -> Metrics {
        let mut data = Metrics::new();
        let history = sample().remove("model-x").unwrap_or_default();
        data.insert(mid.to_string(), history);
        data
    }

    #[test]
    fn json_to_stdout_and_file() {
        let tmp = tempfile::tempdir().unwrap();
        let text = export_json(&sample(), None).unwrap();
        let data: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(data["total_models"], 1);
        assert_eq!(data["models"]["model-x"]["status"], "stable");
        assert_eq!(data["schema_version"], 1);
        assert_eq!(data["tool_version"], env!("CARGO_PKG_VERSION"));

        let path = tmp.path().join("out.json");
        assert_eq!(
            export_json(&sample(), Some(&path)).unwrap(),
            path.display().to_string()
        );
        let saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert!(saved["models"].get("model-x").is_some());
    }

    #[test]
    fn csv_to_stdout_and_file() {
        let tmp = tempfile::tempdir().unwrap();
        let text = export_csv(&sample(), None).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert!(lines[0].starts_with("model,status"));
        assert!(lines[1].contains("model-x"));
        assert_eq!(lines.len(), 2);

        let path = tmp.path().join("out.csv");
        assert_eq!(
            export_csv(&sample(), Some(&path)).unwrap(),
            path.display().to_string()
        );
        assert!(fs::read_to_string(&path).unwrap().contains("model-x"));
    }

    #[test]
    fn csv_quotes_commas_and_neutralizes_formulas() {
        let text = export_csv(&one_model("vendor,model"), None).unwrap();
        assert!(text.lines().nth(1).unwrap().contains("\"vendor,model\""));

        let text = export_csv(&one_model("=HYPERLINK(1)"), None).unwrap();
        assert!(text.lines().nth(1).unwrap().contains("'=HYPERLINK(1)"));

        for prefix in ["+", "-", "@"] {
            let locked = csv_safe_mid(&format!("{prefix}cmd"));
            assert!(locked.starts_with('\''));
        }
        assert_eq!(csv_safe_mid("safe.model"), "safe.model");
    }

    #[test]
    fn html_to_stdout_and_file() {
        let tmp = tempfile::tempdir().unwrap();
        let html = export_html(&sample(), None).unwrap();
        assert!(html.contains("<!DOCTYPE html>"));
        assert!(html.contains("model-x"));
        assert!(html.contains("ReformBoss Dashboard"));

        let path = tmp.path().join("out.html");
        assert_eq!(
            export_html(&sample(), Some(&path)).unwrap(),
            path.display().to_string()
        );
        assert!(fs::read_to_string(&path)
            .unwrap()
            .contains("ReformBoss Dashboard"));
    }

    #[test]
    fn html_escapes_model_id() {
        let evil = "<img src=x onerror=alert(1)>";
        let html = export_html(&one_model(evil), None).unwrap();
        assert!(!html.contains(evil));
        assert!(html.contains("&lt;img"));
    }

    #[test]
    fn json_keeps_health_as_number() {
        let value: Value = serde_json::from_str(&export_json(&sample(), None).unwrap()).unwrap();
        assert!(value["health_score"].is_number());
        assert_eq!(value["models"]["model-x"]["total"], 3);
    }
}
