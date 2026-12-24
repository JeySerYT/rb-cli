//! Выбор основной и малой модели по каталогу и статусу шлюза.
//!
//! Порт `rb_tui/picker.py`. Порядок предпочтений не задаёт конкретную
//! модель навсегда: каталог ReformBoss меняется каждый день. Модуль считает
//! очки по семейству (DeepSeek в приоритете), классу модели (pro/opus/max
//! умнее flash/lite), свежему uptime, задержке и скорости токенов из
//! `/api/usage.json`. Модели со статусом `down` и записи с `probe_forbidden`
//! не выбираются: это либо сбой, либо отказ в пробе.
//!
//! `rank` - чистая функция без сети. Ей достаточно отчёта статуса, который
//! агент уже положил в кеш, поэтому выбор работает и в фоне, и в `sync`,
//! и в `rb-tui models`. В Rust-порте отчёт шире `status::StatusReport`:
//! локальный [`Report`] хранит скорость, задержку и uptime за час, а
//! [`Report::from_status`] переводит кешированный отчёт без потерь по полям,
//! которые в нём есть.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::status;

/// Семейства: DeepSeek - осознанный приоритет пользователя, остальные
/// отсортированы по силе модели. Числа - базовые очки, не проценты.
pub const FAMILY: [(&str, f64); 11] = [
    ("deepseek", 52.0),
    ("claude", 42.0),
    ("gpt", 40.0),
    ("kimi", 36.0),
    ("qwen", 32.0),
    ("glm", 30.0),
    ("minimax", 24.0),
    ("gemini", 22.0),
    ("mimo", 18.0),
    ("fh", 12.0),
    ("ovh", 10.0),
];
pub const DEEPSEEK_BONUS: f64 = 22.0;
/// Класс модели внутри семейства: pro/opus/max - умнее, flash - быстрее.
pub const CLASS_SMART: [&str; 7] = ["pro", "opus", "max", "ultra", "397b", "70b", "235b"];
pub const CLASS_NORMAL: [&str; 10] = [
    "sonnet",
    "sol",
    "astra",
    "luna",
    "terra",
    "prime",
    "carbon",
    "hydrogen",
    "argon",
    "ember",
];
pub const CLASS_FAST: [&str; 13] = [
    "flash",
    "fast",
    "highspeed",
    "turbo",
    "lite",
    "mini",
    "nano",
    "small",
    "9b",
    "27b",
    "30b",
    "26b",
    "24b",
];
pub const SMALL_HINTS: [&str; 13] = CLASS_FAST;
pub const SMART_HINTS: [&str; 7] = CLASS_SMART;

/// `deepseek-v4.1-flash-1017` - свежий снимок: чуть выше обычного flash.
pub const SNAPSHOT_BONUS: f64 = 8.0;
/// Статус: up важнее любых теоретических очков, down не выбираем.
pub const UP_BONUS: f64 = 45.0;
pub const DEGRADED_PENALTY: f64 = -40.0;
pub const UNKNOWN_REPORTED_PENALTY: f64 = -10.0;
pub const UNKNOWN_UNREPORTED_PENALTY: f64 = -28.0;
/// Скорость и задержка: tps ограничен, чтобы 90 t/s не перекрывали ум.
pub const TPS_WEIGHT: f64 = 0.6;
pub const TPS_CAP: f64 = 60.0;
pub const UPTIME_WEIGHT: f64 = 0.25;
pub const LATENCY_BONUS: f64 = 20.0;
pub const LATENCY_MS_PER_POINT: f64 = 1000.0;

/// Статус одной модели для выбора: состояние, uptime, скорость и задержка.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelInfo {
    #[serde(default)]
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uptime: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uptime_1h: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uptime_24h: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tps: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    #[serde(default)]
    pub probe_forbidden: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requests_7d: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_7d: Option<i64>,
}

impl ModelInfo {
    pub fn state(&self) -> &str {
        if self.state.is_empty() {
            "unknown"
        } else {
            &self.state
        }
    }
}

/// Отчёт для выбора моделей. В Python это `status_page.StatusReport`
/// с полями скорости; здесь достаточно `ok`, `models` и удобств.
#[derive(Clone, Debug, Default)]
pub struct Report {
    pub ok: bool,
    pub gateway: String,
    pub uptime: Option<f64>,
    pub models: BTreeMap<String, ModelInfo>,
}

impl Report {
    pub fn new(models: BTreeMap<String, ModelInfo>) -> Self {
        Self {
            ok: true,
            gateway: "up".to_string(),
            uptime: None,
            models,
        }
    }

    /// Перенести кешированный отчёт статуса со всеми полями модели.
    pub fn from_status(report: &status::StatusReport) -> Self {
        let models = report
            .models
            .iter()
            .map(|(mid, info)| {
                (
                    mid.clone(),
                    ModelInfo {
                        state: info.state.clone(),
                        uptime: info.uptime,
                        uptime_1h: info.uptime_1h,
                        uptime_24h: info.uptime_24h,
                        tps: info.tps,
                        latency_ms: info
                            .latency_ms
                            .and_then(|value| u64::try_from(value).ok()),
                        probe_forbidden: info.probe_forbidden,
                        requests_7d: info.requests_7d,
                        tokens_7d: None,
                    },
                )
            })
            .collect();
        Self {
            ok: report.ok,
            gateway: report.gateway.clone(),
            uptime: report.uptime,
            models,
        }
    }

    pub fn info(&self, mid: &str) -> Option<&ModelInfo> {
        self.models.get(mid)
    }
}

/// Одна модель с очками и объяснением выбора.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Candidate {
    pub model: String,
    pub score: f64,
    pub quality: f64,
    pub state: String,
    pub uptime: Option<f64>,
    pub tps: Option<f64>,
    pub latency_ms: Option<u64>,
    pub probe_forbidden: bool,
    pub reason: String,
}

impl Candidate {
    pub fn to_dict(&self) -> Value {
        let mut data = Map::new();
        data.insert("model".to_string(), Value::String(self.model.clone()));
        data.insert(
            "score".to_string(),
            Value::from((self.score * 10.0).round() / 10.0),
        );
        data.insert("state".to_string(), Value::String(self.state.clone()));
        if let Some(uptime) = self.uptime {
            data.insert("uptime".to_string(), Value::from(uptime));
        }
        if let Some(tps) = self.tps {
            data.insert("tps".to_string(), Value::from(tps));
        }
        if let Some(latency) = self.latency_ms {
            data.insert("latency_ms".to_string(), Value::from(latency));
        }
        if !self.reason.is_empty() {
            data.insert("reason".to_string(), Value::String(self.reason.clone()));
        }
        Value::Object(data)
    }
}

fn norm(mid: &str) -> String {
    mid.to_lowercase().replace('_', "-")
}

pub fn family(mid: &str) -> (&'static str, f64) {
    let low = norm(mid);
    for (needle, bonus) in FAMILY {
        if low.contains(needle) {
            return (needle, bonus);
        }
    }
    ("", 6.0)
}

pub fn class_bonus(mid: &str) -> f64 {
    let low = norm(mid);
    if CLASS_SMART.iter().any(|hint| low.contains(hint)) {
        return 30.0;
    }
    // flash/fast и размеры - быстрые, но не самые умные.
    if CLASS_FAST.iter().any(|hint| low.contains(hint)) {
        return 8.0;
    }
    if CLASS_NORMAL.iter().any(|hint| low.contains(hint)) {
        return 22.0;
    }
    16.0
}

pub fn quality(mid: &str) -> f64 {
    let (_name, family_bonus) = family(mid);
    let mut quality = family_bonus;
    let low = norm(mid);
    if low.contains("deepseek") {
        quality += DEEPSEEK_BONUS;
    }
    quality += class_bonus(mid);
    if low.contains("1017") {
        quality += SNAPSHOT_BONUS;
    }
    quality
}

pub fn candidate(mid: &str, report: Option<&Report>) -> Candidate {
    let info = report.and_then(|report| report.info(mid));
    let state = info
        .map(|info| info.state().to_string())
        .unwrap_or_else(|| "unknown".to_string());
    let uptime = info.and_then(|info| info.uptime);
    let uptime_1h = info.and_then(|info| info.uptime_1h);
    let tps = info.and_then(|info| info.tps);
    let latency = info.and_then(|info| info.latency_ms);
    let forbidden = info.map(|info| info.probe_forbidden).unwrap_or(false);
    let quality = quality(mid);
    let mut score = quality;
    let reason: String;

    if info.is_none() {
        score += UNKNOWN_UNREPORTED_PENALTY;
        reason = "нет статуса".to_string();
    } else if forbidden {
        return Candidate {
            model: mid.to_string(),
            score: -1.0,
            quality,
            state: "forbidden".to_string(),
            uptime,
            tps,
            latency_ms: latency,
            probe_forbidden: true,
            reason: "проба запрещена".to_string(),
        };
    } else if state == "up" {
        score += UP_BONUS;
        reason = "тест прошёл".to_string();
    } else if state == "degraded" {
        score += DEGRADED_PENALTY;
        reason = "деградация".to_string();
    } else if state == "down" {
        reason = "недоступна".to_string();
    } else {
        // unknown без явного отказа: смотрим на свежий uptime, если он есть.
        let probe = uptime_1h.or(uptime);
        match probe {
            Some(value) if value >= 90.0 => {
                score += UP_BONUS * 0.5;
                reason = "тесты идут".to_string();
            }
            _ => {
                score += UNKNOWN_REPORTED_PENALTY;
                reason = "статус неясен".to_string();
            }
        }
    }

    let probe_uptime = uptime.or(uptime_1h);
    if let Some(value) = probe_uptime {
        score += value.clamp(0.0, 100.0) * UPTIME_WEIGHT;
    }
    if let Some(value) = tps {
        score += value.clamp(0.0, TPS_CAP) * TPS_WEIGHT;
    }
    if let Some(value) = latency {
        score += (LATENCY_BONUS - value as f64 / LATENCY_MS_PER_POINT).max(0.0);
    }
    Candidate {
        model: mid.to_string(),
        score,
        quality,
        state,
        uptime,
        tps,
        latency_ms: latency,
        probe_forbidden: forbidden,
        reason,
    }
}

/// Отсортировать модели по пригодности.
///
/// `report` - отчёт статуса; скорость уже слита в [`ModelInfo`].
pub fn rank(models: &[String], report: Option<&Report>, include_down: bool) -> Vec<Candidate> {
    let mut rows: Vec<Candidate> = Vec::new();
    for mid in models {
        if mid.is_empty() {
            continue;
        }
        let row = candidate(mid, report);
        if row.state == "forbidden" {
            continue;
        }
        if row.state == "down" && !include_down {
            continue;
        }
        rows.push(row);
    }
    rows.sort_by(|left, right| {
        right
            .score
            .partial_cmp(&left.score)
            .unwrap_or(Ordering::Equal)
            .then_with(|| left.model.cmp(&right.model))
    });
    rows
}

fn small_candidate(mid: &str, report: Option<&Report>) -> Candidate {
    let base = candidate(mid, report);
    if base.state == "forbidden" || base.state == "down" {
        return base;
    }
    let low = norm(mid);
    let mut score = 0.0;
    if SMALL_HINTS.iter().any(|hint| low.contains(hint)) {
        score += 30.0;
    }
    if low.contains("deepseek") {
        score += 18.0;
    }
    if SMART_HINTS.iter().any(|hint| low.contains(hint)) {
        score -= 25.0;
    }
    let tps = base.tps.unwrap_or(0.0);
    score += tps.min(TPS_CAP) * 2.0;
    if let Some(uptime) = base.uptime {
        score += uptime * 0.3;
    }
    if base.state == "up" {
        score += 20.0;
    } else if base.state == "degraded" {
        score -= 20.0;
    }
    score += base.quality * 0.2;
    Candidate {
        score,
        ..base
    }
}

fn pinned(name: &str) -> Option<String> {
    let raw = std::env::var(name).unwrap_or_default();
    let mut value = raw.trim().to_string();
    if let Some((_, rest)) = value.split_once('/') {
        value = rest.to_string();
    }
    if value.is_empty() {
        None
    } else {
        Some(value)
    }
}

fn pinned_usable(mid: &str, report: Option<&Report>) -> bool {
    let Some(info) = report.and_then(|report| report.info(mid)) else {
        return true;
    };
    if info.probe_forbidden {
        return false;
    }
    if matches!(info.state(), "down" | "forbidden") {
        return false;
    }
    info.uptime.map(|uptime| uptime >= 50.0).unwrap_or(true)
}

/// Вернуть `(основная, малая)`. Обе - из переданного каталога.
///
/// `REFORMBOSS_MODEL` фиксирует основную модель, `REFORMBOSS_SMALL_MODEL` -
/// малую. Значения с префиксом `reformboss/` тоже принимаются.
pub fn choose(models: &[String], report: Option<&Report>) -> (Option<String>, Option<String>) {
    choose_with_pins(
        models,
        report,
        pinned("REFORMBOSS_MODEL").as_deref(),
        pinned("REFORMBOSS_SMALL_MODEL").as_deref(),
    )
}

pub fn choose_with_pins(
    models: &[String],
    report: Option<&Report>,
    pinned_primary: Option<&str>,
    pinned_small: Option<&str>,
) -> (Option<String>, Option<String>) {
    let ids: Vec<String> = models
        .iter()
        .filter(|mid| !mid.is_empty())
        .cloned()
        .collect();
    if ids.is_empty() {
        return (None, None);
    }
    let rows = rank(&ids, report, false);
    if rows.is_empty() {
        // Весь каталог лежит: лучше не трогать ссылки, чем выбрать мёртвую.
        return (None, None);
    }

    let primary = match pinned_primary {
        Some(pin) if ids.iter().any(|mid| mid == pin) && pinned_usable(pin, report) => {
            pin.to_string()
        }
        _ => rows[0].model.clone(),
    };

    let small = match pinned_small {
        Some(pin) if ids.iter().any(|mid| mid == pin) && pinned_usable(pin, report) => {
            pin.to_string()
        }
        _ => {
            let mut small_rows: Vec<Candidate> = ids
                .iter()
                .map(|mid| small_candidate(mid, report))
                .filter(|row| row.state != "down" && row.state != "forbidden")
                .collect();
            small_rows.sort_by(|left, right| {
                right
                    .score
                    .partial_cmp(&left.score)
                    .unwrap_or(Ordering::Equal)
                    .then_with(|| left.model.cmp(&right.model))
            });
            small_rows
                .first()
                .map(|row| row.model.clone())
                .unwrap_or_else(|| primary.clone())
        }
    };
    (Some(primary), Some(small))
}

/// Вариант `choose` для любого набора ссылок на идентификаторы.
pub fn choose_refs<I, S>(models: I, report: Option<&Report>) -> (Option<String>, Option<String>)
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let ids: Vec<String> = models
        .into_iter()
        .map(|model| model.as_ref().to_string())
        .collect();
    choose(&ids, report)
}

/// Вариант `choose` для кешированного `status::StatusReport`.
pub fn choose_status(
    models: &[String],
    report: Option<&status::StatusReport>,
) -> (Option<String>, Option<String>) {
    let converted = report.map(Report::from_status);
    choose(models, converted.as_ref())
}

/// Строки для `rb-tui models`: место, модель, статус, tps и очки.
pub fn explain(
    models: &[String],
    report: Option<&Report>,
    limit: usize,
    include_down: bool,
) -> Vec<String> {
    let rows = rank(models, report, include_down);
    let mut lines = Vec::new();
    for (index, row) in rows.iter().take(limit.max(1)).enumerate() {
        let mut bits = vec![
            format!("{:>2}.", index + 1),
            format!("{:<32}", row.model),
            format!("{:<9}", row.state),
        ];
        if let Some(uptime) = row.uptime {
            bits.push(format!("uptime {:5.1}%", uptime));
        }
        if let Some(tps) = row.tps {
            bits.push(format!("{:5.1} t/s", tps));
        }
        if let Some(latency) = row.latency_ms {
            bits.push(format!("{:5.1} с", latency as f64 / 1000.0));
        }
        bits.push(format!("очки {:5.1}", row.score));
        if !row.reason.is_empty() {
            bits.push(row.reason.clone());
        }
        lines.push(bits.join("  "));
    }
    lines
}

/// `explain` с дефолтами `rb-tui models`: первые 10 строк без `down`.
pub fn explain_default(models: &[String], report: Option<&Report>) -> Vec<String> {
    explain(models, report, 10, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    fn up(uptime: Option<f64>, tps: Option<f64>, latency_ms: Option<u64>) -> ModelInfo {
        ModelInfo {
            state: "up".to_string(),
            uptime,
            tps,
            latency_ms,
            ..ModelInfo::default()
        }
    }

    fn make_report(entries: &[(&str, ModelInfo)]) -> Report {
        Report::new(
            entries
                .iter()
                .map(|(mid, info)| (mid.to_string(), info.clone()))
                .collect(),
        )
    }

    #[test]
    fn deepseek_snapshot_wins_when_up() {
        let _guard = ENV_LOCK.lock().unwrap();
        let models = strings(&[
            "deepseek-v4.1-flash",
            "deepseek-v4.1-flash-1017",
            "claude-opus-5-5",
            "kimi-k3",
        ]);
        let report = make_report(&[
            (
                "deepseek-v4.1-flash",
                up(Some(92.3), Some(20.2), Some(3304)),
            ),
            (
                "deepseek-v4.1-flash-1017",
                up(Some(96.6), Some(26.3), Some(2303)),
            ),
            ("claude-opus-5-5", up(Some(82.9), Some(19.4), Some(8946))),
            ("kimi-k3", up(Some(80.8), Some(22.6), Some(3339))),
        ]);
        let (primary, small) = choose(&models, Some(&report));
        assert_eq!(primary.as_deref(), Some("deepseek-v4.1-flash-1017"));
        assert_eq!(small.as_deref(), Some("deepseek-v4.1-flash-1017"));
    }

    #[test]
    fn down_and_forbidden_are_never_chosen() {
        let models = strings(&[
            "deepseek-v4-pro",
            "deepseek-v4.1-flash",
            "claude-opus-5-5",
        ]);
        let report = make_report(&[
            (
                "deepseek-v4-pro",
                ModelInfo {
                    state: "down".to_string(),
                    uptime: Some(0.7),
                    ..ModelInfo::default()
                },
            ),
            (
                "deepseek-v4.1-flash",
                ModelInfo {
                    state: "unknown".to_string(),
                    uptime: Some(0.0),
                    probe_forbidden: true,
                    ..ModelInfo::default()
                },
            ),
            ("claude-opus-5-5", up(Some(82.9), Some(19.4), Some(8946))),
        ]);
        let (primary, _small) = choose_with_pins(&models, Some(&report), None, None);
        assert_eq!(primary.as_deref(), Some("claude-opus-5-5"));
    }

    #[test]
    fn fallback_when_deepseek_down() {
        let models = strings(&["deepseek-v4.1-flash", "claude-opus-5-5", "gpt-6.2-astra"]);
        let report = make_report(&[
            (
                "deepseek-v4.1-flash",
                ModelInfo {
                    state: "down".to_string(),
                    uptime: Some(0.0),
                    ..ModelInfo::default()
                },
            ),
            ("claude-opus-5-5", up(Some(82.9), Some(19.4), None)),
            ("gpt-6.2-astra", up(Some(95.0), Some(12.0), Some(9000))),
        ]);
        let (primary, _small) = choose_with_pins(&models, Some(&report), None, None);
        assert_eq!(primary.as_deref(), Some("claude-opus-5-5"));
    }

    #[test]
    fn speed_breaks_tie_inside_family() {
        let models = strings(&["deepseek-v4-flash", "deepseek-v4.1-flash"]);
        let report = make_report(&[
            ("deepseek-v4-flash", up(Some(90.0), Some(8.0), None)),
            ("deepseek-v4.1-flash", up(Some(90.0), Some(30.0), None)),
        ]);
        let (primary, _small) = choose_with_pins(&models, Some(&report), None, None);
        assert_eq!(primary.as_deref(), Some("deepseek-v4.1-flash"));
    }

    #[test]
    fn all_down_returns_none() {
        let models = strings(&["deepseek-v4.1-flash", "qwen-max"]);
        let down = ModelInfo {
            state: "down".to_string(),
            uptime: Some(0.0),
            ..ModelInfo::default()
        };
        let report = make_report(&[
            ("deepseek-v4.1-flash", down.clone()),
            ("qwen-max", down),
        ]);
        assert_eq!(
            choose_with_pins(&models, Some(&report), None, None),
            (None, None)
        );
    }

    #[test]
    fn env_pin_overrides_selection() {
        let _guard = ENV_LOCK.lock().unwrap();
        let models = strings(&["deepseek-v4.1-flash-1017", "kimi-k3"]);
        let report = make_report(&[
            (
                "deepseek-v4.1-flash-1017",
                up(Some(96.6), Some(26.3), None),
            ),
            ("kimi-k3", up(Some(80.8), Some(22.6), None)),
        ]);
        std::env::set_var("REFORMBOSS_MODEL", "reformboss/kimi-k3");
        let (primary, _small) = choose(&models, Some(&report));
        std::env::remove_var("REFORMBOSS_MODEL");
        assert_eq!(primary.as_deref(), Some("kimi-k3"));
    }

    #[test]
    fn env_pin_ignores_dead_or_forbidden_model() {
        let _guard = ENV_LOCK.lock().unwrap();
        let models = strings(&["deepseek-v4.1-flash-1017", "kimi-k3", "qwen-max"]);
        let report = make_report(&[
            (
                "deepseek-v4.1-flash-1017",
                ModelInfo {
                    state: "down".to_string(),
                    uptime: Some(0.0),
                    ..ModelInfo::default()
                },
            ),
            (
                "kimi-k3",
                ModelInfo {
                    state: "unknown".to_string(),
                    uptime: Some(0.0),
                    probe_forbidden: true,
                    ..ModelInfo::default()
                },
            ),
            ("qwen-max", up(Some(80.0), Some(10.0), None)),
        ]);
        std::env::set_var("REFORMBOSS_MODEL", "deepseek-v4.1-flash-1017");
        std::env::set_var("REFORMBOSS_SMALL_MODEL", "kimi-k3");
        let (primary, small) = choose(&models, Some(&report));
        std::env::remove_var("REFORMBOSS_MODEL");
        std::env::remove_var("REFORMBOSS_SMALL_MODEL");
        assert_eq!(primary.as_deref(), Some("qwen-max"));
        assert_eq!(small.as_deref(), Some("qwen-max"));
    }

    #[test]
    fn explain_marks_down_models() {
        let models = strings(&["deepseek-v4.1-flash", "kimi-k3"]);
        let report = make_report(&[
            (
                "deepseek-v4.1-flash",
                ModelInfo {
                    state: "down".to_string(),
                    uptime: Some(0.0),
                    ..ModelInfo::default()
                },
            ),
            ("kimi-k3", up(Some(80.8), Some(22.6), None)),
        ]);
        let lines = explain(&models, Some(&report), 5, true);
        assert!(lines.len() == 2);
        assert!(lines[0].contains("kimi-k3"));
        assert!(lines[1].contains("deepseek-v4.1-flash"));
        assert!(lines[0].contains("t/s"));
        assert!(lines[0].contains("очки"));
    }

    #[test]
    fn choose_refs_accepts_borrowed_ids() {
        let _guard = ENV_LOCK.lock().unwrap();
        let report = make_report(&[
            ("deepseek-v4.1-flash", up(Some(99.0), Some(20.0), None)),
            ("kimi-k3", up(Some(99.0), Some(20.0), None)),
        ]);
        let (primary, _small) =
            choose_refs(["kimi-k3", "deepseek-v4.1-flash"], Some(&report));
        assert_eq!(primary.as_deref(), Some("deepseek-v4.1-flash"));
    }

    #[test]
    fn choose_status_converts_cached_report() {
        let _guard = ENV_LOCK.lock().unwrap();
        let mut report = status::StatusReport::new();
        report.ok = true;
        report.models.insert(
            "deepseek-v4.1-flash".to_string(),
            status::ModelStatus {
                model: "deepseek-v4.1-flash".to_string(),
                uptime: Some(99.0),
                state: "up".to_string(),
                raw: String::new(),
                uptime_1h: Some(100.0),
                uptime_24h: Some(99.0),
                latency_ms: Some(3304),
                tps: Some(20.2),
                requests_7d: Some(149831),
                probe_forbidden: false,
            },
        );
        let models = strings(&["kimi-k3", "deepseek-v4.1-flash"]);
        let (primary, _small) = choose_status(&models, Some(&report));
        assert_eq!(primary.as_deref(), Some("deepseek-v4.1-flash"));

        let converted = Report::from_status(&report);
        let info = converted.info("deepseek-v4.1-flash").unwrap();
        assert_eq!(info.uptime, Some(99.0));
        assert_eq!(info.uptime_1h, Some(100.0));
        assert_eq!(info.uptime_24h, Some(99.0));
        assert_eq!(info.latency_ms, Some(3304));
        assert_eq!(info.tps, Some(20.2));
        assert_eq!(info.requests_7d, Some(149831));
        assert!(!info.probe_forbidden);
    }

    #[test]
    fn choose_status_respects_forbidden_and_latency() {
        let _guard = ENV_LOCK.lock().unwrap();
        let mut report = status::StatusReport::new();
        report.ok = true;
        report.models.insert(
            "deepseek-v4.1-flash".to_string(),
            status::ModelStatus {
                state: "unknown".to_string(),
                uptime: Some(0.0),
                probe_forbidden: true,
                ..status::ModelStatus::default()
            },
        );
        report.models.insert(
            "kimi-k3".to_string(),
            status::ModelStatus {
                state: "up".to_string(),
                uptime: Some(88.0),
                latency_ms: Some(1200),
                tps: Some(25.0),
                ..status::ModelStatus::default()
            },
        );
        let models = strings(&["deepseek-v4.1-flash", "kimi-k3"]);
        let (primary, _small) = choose_status(&models, Some(&report));
        assert_eq!(primary.as_deref(), Some("kimi-k3"));
        let converted = Report::from_status(&report);
        assert!(converted.info("deepseek-v4.1-flash").unwrap().probe_forbidden);
        assert_eq!(
            converted.info("kimi-k3").unwrap().latency_ms,
            Some(1200)
        );
    }

    #[test]
    fn candidate_to_dict_rounds_and_omits_empty_fields() {
        let row = Candidate {
            model: "deepseek-v4.1-flash".to_string(),
            score: 98.26,
            quality: 82.0,
            state: "up".to_string(),
            uptime: Some(92.3),
            tps: None,
            latency_ms: Some(3304),
            probe_forbidden: false,
            reason: "тест прошёл".to_string(),
        };
        let data = row.to_dict();
        assert_eq!(data["model"], "deepseek-v4.1-flash");
        assert_eq!(data["score"].as_f64(), Some(98.3));
        assert_eq!(data["uptime"].as_f64(), Some(92.3));
        assert_eq!(data["latency_ms"].as_u64(), Some(3304));
        assert!(data.get("tps").is_none());
        assert_eq!(data["reason"], "тест прошёл");

        let mut bare = row.clone();
        bare.reason.clear();
        bare.uptime = None;
        bare.latency_ms = None;
        let data = bare.to_dict();
        assert!(data.get("reason").is_none());
        assert!(data.get("uptime").is_none());
        assert!(data.get("latency_ms").is_none());
    }

    #[test]
    fn pinned_value_strips_provider_prefix() {
        let _guard = ENV_LOCK.lock().unwrap();
        std::env::set_var("REFORMBOSS_MODEL", " reformboss/kimi-k3 ");
        assert_eq!(pinned("REFORMBOSS_MODEL").as_deref(), Some("kimi-k3"));
        std::env::remove_var("REFORMBOSS_MODEL");
        assert_eq!(pinned("REFORMBOSS_MODEL"), None);
    }
}
