//! Защита проб: cooldown, суточный бюджет и ротация моделей.
//!
//! Порт `rb_tui/guard.py`. Состояние лежит в `probe-state.json` каталога
//! кеша; путь передаётся явно, чтобы тесты не писали в домашний кеш.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::Local;
use rand::Rng;
use serde_json::{json, Map, Value};

use crate::debug;
use crate::utils::atomic_write;

pub const ENV_BUDGET: &str = "REFORMBOSS_PROBE_BUDGET";
pub const ENV_DELAY: &str = "REFORMBOSS_PROBE_DELAY";
pub const ENV_COOLDOWN: &str = "REFORMBOSS_COOLDOWN";
pub const ENV_DAILY_BUDGET: &str = "REFORMBOSS_DAILY_BUDGET";

pub const DEFAULT_BUDGET: usize = 50;
pub const DEFAULT_DELAY: f64 = 1.0;
pub const DEFAULT_COOLDOWN: i64 = 15 * 60;
pub const DEFAULT_DAILY_BUDGET: i64 = 0;

/// Сколько моделей проверять за один прогон (из окружения).
pub fn default_budget() -> usize {
    env_parsed(ENV_BUDGET).unwrap_or(DEFAULT_BUDGET).max(0)
}

/// Пауза между запросами в секундах (из окружения).
pub fn default_delay() -> f64 {
    env_parsed(ENV_DELAY).unwrap_or(DEFAULT_DELAY).max(0.0)
}

/// Длительность блокировки после детекта зондирования.
pub fn default_cooldown() -> i64 {
    env_parsed(ENV_COOLDOWN).unwrap_or(DEFAULT_COOLDOWN).max(0)
}

/// Суточный лимит проб; 0 - без лимита.
pub fn daily_budget() -> i64 {
    env_parsed(ENV_DAILY_BUDGET)
        .unwrap_or(DEFAULT_DAILY_BUDGET)
        .max(0)
}

fn env_parsed<T: std::str::FromStr>(name: &str) -> Option<T> {
    env::var(name).ok()?.trim().parse::<T>().ok()
}

fn now_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs_f64())
        .unwrap_or(0.0)
}

fn today() -> String {
    Local::now().format("%Y-%m-%d").to_string()
}

/// Состояние защиты, как в `probe-state.json`.
#[derive(Clone, Debug)]
pub struct State {
    pub cooldown_until: f64,
    pub reason: String,
    pub last_run: f64,
    pub last_probe: BTreeMap<String, f64>,
    pub detections: u64,
    pub total_probes: i64,
    pub day: String,
    pub day_probes: i64,
}

impl Default for State {
    fn default() -> Self {
        Self {
            cooldown_until: 0.0,
            reason: String::new(),
            last_run: 0.0,
            last_probe: BTreeMap::new(),
            detections: 0,
            total_probes: 0,
            day: String::new(),
            day_probes: 0,
        }
    }
}

fn as_f64(value: Option<&Value>) -> Option<f64> {
    match value {
        Some(Value::Number(number)) => number.as_f64(),
        _ => None,
    }
}

fn as_i64(value: Option<&Value>) -> Option<i64> {
    match value {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value as i64)),
        _ => None,
    }
}

impl State {
    fn from_value(value: &Value) -> Self {
        let mut state = State::default();
        let Some(object) = value.as_object() else {
            return state;
        };
        if let Some(value) = as_f64(object.get("cooldown_until")) {
            state.cooldown_until = value;
        }
        if let Some(value) = object.get("reason").and_then(Value::as_str) {
            state.reason = value.to_string();
        }
        if let Some(value) = as_f64(object.get("last_run")) {
            state.last_run = value;
        }
        if let Some(value) = object.get("last_probe").and_then(Value::as_object) {
            for (mid, stamp) in value {
                if let Some(stamp) = as_f64(Some(stamp)) {
                    state.last_probe.insert(mid.clone(), stamp);
                }
            }
        }
        if let Some(value) = as_i64(object.get("detections")) {
            state.detections = value.max(0) as u64;
        }
        if let Some(value) = as_i64(object.get("total_probes")) {
            state.total_probes = value;
        }
        if let Some(value) = object.get("day").and_then(Value::as_str) {
            state.day = value.to_string();
        }
        if let Some(value) = as_i64(object.get("day_probes")) {
            state.day_probes = value;
        }
        state
    }

    fn to_value(&self) -> Value {
        let mut last_probe = Map::new();
        for (mid, stamp) in &self.last_probe {
            last_probe.insert(mid.clone(), json!(stamp));
        }
        json!({
            "cooldown_until": self.cooldown_until,
            "reason": self.reason,
            "last_run": self.last_run,
            "last_probe": Value::Object(last_probe),
            "detections": self.detections,
            "total_probes": self.total_probes,
            "day": self.day,
            "day_probes": self.day_probes,
        })
    }
}

/// Прочитать состояние; отсутствие или порча дают дефолты.
pub fn load_state(path: &Path) -> State {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return State::default(),
        Err(error) => {
            debug::error(
                "guard",
                "не прочитал probe-state.json",
                &[("error", &error.to_string())],
            );
            return State::default();
        }
    };
    match serde_json::from_str::<Value>(&text) {
        Ok(value) if value.is_object() => State::from_value(&value),
        Ok(_) => State::default(),
        Err(error) => {
            debug::error(
                "guard",
                "не прочитал probe-state.json",
                &[("error", &error.to_string())],
            );
            State::default()
        }
    }
}

/// Записать состояние атомарно; ошибка не должна ронять команду.
pub fn save_state(path: &Path, state: &State) {
    let text = match serde_json::to_string_pretty(&state.to_value()) {
        Ok(text) => text + "\n",
        Err(error) => {
            debug::error(
                "guard",
                "не записал probe-state.json",
                &[("error", &error.to_string())],
            );
            return;
        }
    };
    if let Err(error) = atomic_write(path, &text) {
        debug::error(
            "guard",
            "не записал probe-state.json",
            &[("error", &error.to_string())],
        );
    }
}

/// Сколько секунд осталось до конца cooldown (0 – можно пробовать).
pub fn cooldown_remaining(path: &Path, state: Option<&State>) -> i64 {
    let loaded;
    let state = match state {
        Some(state) => state,
        None => {
            loaded = load_state(path);
            &loaded
        }
    };
    (state.cooldown_until - now_seconds()).floor().max(0.0) as i64
}

/// Человеческая длительность: «1 ч 1 мин», «2 мин», «30 сек».
pub fn human_left(seconds: i64) -> String {
    let seconds = seconds.max(0);
    if seconds >= 3600 {
        format!("{} ч {} мин", seconds / 3600, seconds % 3600 / 60)
    } else if seconds >= 60 {
        format!("{} мин", seconds / 60)
    } else {
        format!("{seconds} сек")
    }
}

/// Заблокировать пробы на N секунд (по умолчанию 15 минут).
pub fn set_cooldown(path: &Path, seconds: Option<i64>, reason: &str) -> i64 {
    let seconds = seconds.unwrap_or_else(default_cooldown).max(0);
    let mut state = load_state(path);
    state.cooldown_until = now_seconds() + seconds as f64;
    state.reason = reason.to_string();
    state.detections += 1;
    save_state(path, &state);
    seconds
}

/// Снять блокировку досрочно.
pub fn clear_cooldown(path: &Path) {
    let mut state = load_state(path);
    state.cooldown_until = 0.0;
    state.reason.clear();
    save_state(path, &state);
}

/// Готовая строка для CLI или None, если блокировки нет.
pub fn cooldown_status_line(path: &Path) -> Option<String> {
    let state = load_state(path);
    let left = cooldown_remaining(path, Some(&state));
    if left <= 0 {
        return None;
    }
    let reason = if state.reason.is_empty() {
        "сработала защита API"
    } else {
        state.reason.as_str()
    };
    Some(format!(
        "пробы на паузе ещё {} ({reason}). Снять досрочно: rb-tui test --probe-reset",
        human_left(left)
    ))
}

/// Сколько проб израсходовано сегодня.
pub fn daily_used(path: &Path, state: Option<&State>) -> i64 {
    let loaded;
    let state = match state {
        Some(state) => state,
        None => {
            loaded = load_state(path);
            &loaded
        }
    };
    if state.day != today() {
        return 0;
    }
    state.day_probes.max(0)
}

/// Остаток суточного бюджета; без лимита - большое число.
pub fn daily_remaining(path: &Path, state: Option<&State>) -> i64 {
    let budget = daily_budget();
    if budget <= 0 {
        return 1_000_000_000;
    }
    (budget - daily_used(path, state)).max(0)
}

/// Остаток суточного бюджета при заданном лимите (для тестов и расчётов).
pub fn daily_remaining_with(path: &Path, state: Option<&State>, budget: i64) -> i64 {
    if budget <= 0 {
        return 1_000_000_000;
    }
    (budget - daily_used(path, state)).max(0)
}

/// Урезать порцию так, чтобы не превысить суточный лимит.
pub fn clamp_budget(path: &Path, budget: i64) -> i64 {
    budget.max(0).min(daily_remaining(path, None))
}

/// Выбрать модели для прогона: кого давно не проверяли, не длиннее budget.
pub fn pick_targets(path: &Path, live: &[String], budget: Option<usize>) -> Vec<String> {
    let budget = budget.unwrap_or_else(default_budget);
    let state = load_state(path);
    let now = now_seconds();
    let age = |mid: &str| -> f64 {
        match state.last_probe.get(mid) {
            Some(stamp) => now - stamp,
            None => f64::INFINITY,
        }
    };
    let mut ordered: Vec<String> = live.to_vec();
    ordered.sort_by(|left, right| {
        let left_age = age(left);
        let right_age = age(right);
        // Непроверенные (inf) первыми, дальше самые «забытые».
        right_age
            .partial_cmp(&left_age)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.cmp(right))
    });
    ordered.truncate(budget);
    ordered
}

/// Запомнить, когда модели проверяли; count – сколько запросов ушло.
pub fn mark_probed(path: &Path, models: &[String], count: Option<i64>) {
    let mut state = load_state(path);
    let now = now_seconds();
    let today = today();
    if state.day != today {
        state.day = today;
        state.day_probes = 0;
    }
    for mid in models {
        state.last_probe.insert(mid.clone(), now);
    }
    state.last_run = now;
    let spent = match count {
        Some(count) => count.max(0),
        None => models.len() as i64,
    };
    state.total_probes += spent;
    state.day_probes += spent;
    let cutoff = now - 90.0 * 86400.0;
    state.last_probe.retain(|_, stamp| *stamp >= cutoff);
    save_state(path, &state);
}

/// Проверить cooldown и бюджет, не списывая запросы.
pub fn can_reserve(path: &Path, count: i64) -> (bool, String) {
    let count = count.max(0);
    if let Some(line) = cooldown_status_line(path) {
        return (false, line);
    }
    let remaining = daily_remaining(path, None);
    if remaining < count {
        return (
            false,
            format!(
                "суточный лимит проб: осталось {remaining}, нужно {count}. Продолжу завтра."
            ),
        );
    }
    (true, String::new())
}

/// Проверка бюджета при заданном лимите (без записи состояния).
pub fn can_reserve_with(path: &Path, count: i64, budget: i64) -> (bool, String) {
    let count = count.max(0);
    if let Some(line) = cooldown_status_line(path) {
        return (false, line);
    }
    let remaining = daily_remaining_with(path, None, budget);
    if remaining < count {
        return (
            false,
            format!(
                "суточный лимит проб: осталось {remaining}, нужно {count}. Продолжу завтра."
            ),
        );
    }
    (true, String::new())
}

/// Списать бюджет после реально выполненных запросов.
pub fn commit(path: &Path, count: i64, models: &[String]) {
    mark_probed(path, models, Some(count));
}

/// Проверить и списать бюджет заранее.
pub fn reserve(path: &Path, count: i64, models: &[String]) -> (bool, String) {
    let (ok, message) = can_reserve(path, count);
    if ok {
        commit(path, count, models);
    }
    (ok, message)
}

/// Небольшой разброс паузы, чтобы запросы не шли строго по метроному.
pub fn jitter(delay: f64) -> f64 {
    let delay = delay.max(0.0);
    let spread = (delay * 0.4).max(0.3);
    delay + rand::thread_rng().gen_range(0.0..spread)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn models(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_string()).collect()
    }

    #[test]
    fn defaults_when_state_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("probe-state.json");
        let state = load_state(&path);
        assert_eq!(state.cooldown_until, 0.0);
        assert!(state.last_probe.is_empty());
        assert_eq!(state.day_probes, 0);
    }

    #[test]
    fn corrupt_state_falls_back_to_defaults() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("probe-state.json");
        fs::write(&path, "{это не json").unwrap();
        let state = load_state(&path);
        assert_eq!(state.total_probes, 0);
        assert!(state.last_probe.is_empty());
    }

    #[test]
    fn rotation_prefers_unprobed_models() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("probe-state.json");
        let live = models(&["a", "b", "c", "d", "e"]);
        let first = pick_targets(&path, &live, Some(2));
        assert_eq!(first, models(&["a", "b"]));
        mark_probed(&path, &first, None);

        let second = pick_targets(&path, &live, Some(2));
        assert_eq!(second, models(&["c", "d"]));
        assert!(first.iter().all(|item| !second.contains(item)));
        mark_probed(&path, &second, None);

        assert_eq!(pick_targets(&path, &live, Some(2)), models(&["e", "a"]));
    }

    #[test]
    fn budget_never_exceeds_available_models() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("probe-state.json");
        assert_eq!(
            pick_targets(&path, &models(&["only"]), Some(10)),
            models(&["only"])
        );
    }

    #[test]
    fn daily_limit_and_clamp() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("probe-state.json");
        mark_probed(&path, &models(&["a", "b"]), None);
        assert_eq!(daily_used(&path, None), 2);
        assert_eq!(daily_remaining_with(&path, None, 2), 0);
        assert_eq!(
            can_reserve_with(&path, 1, 2).0,
            false
        );
        let fresh = tmp.path().join("fresh.json");
        mark_probed(&fresh, &models(&["a", "b"]), None);
        assert_eq!(daily_used(&fresh, None), 2);
        assert_eq!(daily_remaining_with(&fresh, None, 2), 0);
        // При выключенном лимите остаток огромен.
        assert!(daily_remaining_with(&path, None, 0) > 1_000);
    }

    #[test]
    fn reserve_counts_every_request() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("probe-state.json");
        let (ok, msg) = reserve(&path, 3, &models(&["a"]));
        assert!(ok, "{msg}");
        assert_eq!(daily_used(&path, None), 3);
        let state = load_state(&path);
        assert_eq!(state.total_probes, 3);
        assert!(state.last_probe.contains_key("a"));
    }

    #[test]
    fn can_reserve_does_not_spend_until_commit() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("probe-state.json");
        let (ok, msg) = can_reserve(&path, 3);
        assert!(ok, "{msg}");
        assert_eq!(daily_used(&path, None), 0);
        commit(&path, 3, &models(&["a"]));
        assert_eq!(daily_used(&path, None), 3);
        assert!(load_state(&path).last_probe.contains_key("a"));
    }

    #[test]
    fn reserve_refuses_over_daily_limit_without_spending() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("probe-state.json");
        let (ok, msg) = can_reserve_with(&path, 3, 2);
        assert!(!ok);
        assert!(msg.contains("лимит"));
        assert_eq!(daily_used(&path, None), 0);
    }

    #[test]
    fn reserve_refuses_during_cooldown() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("probe-state.json");
        set_cooldown(&path, Some(60), "catalog_probe_detected");
        let (ok, msg) = reserve(&path, 1, &models(&["a"]));
        assert!(!ok);
        assert!(msg.contains("паузе"));
        assert_eq!(daily_used(&path, None), 0);
    }

    #[test]
    fn daily_counter_resets_on_new_day() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("probe-state.json");
        mark_probed(&path, &models(&["a"]), None);
        let mut state = load_state(&path);
        state.day = "2000-01-01".to_string();
        state.day_probes = 99;
        save_state(&path, &state);
        assert_eq!(daily_used(&path, None), 0);
    }

    #[test]
    fn cooldown_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("probe-state.json");
        assert!(cooldown_status_line(&path).is_none());
        set_cooldown(&path, Some(60), "catalog_probe_detected");
        let line = cooldown_status_line(&path).unwrap();
        assert!(line.contains("паузе"));
        assert!(cooldown_remaining(&path, None) > 0);
        clear_cooldown(&path);
        assert!(cooldown_status_line(&path).is_none());
    }

    #[test]
    fn human_left_formats_units() {
        assert_eq!(human_left(30), "30 сек");
        assert_eq!(human_left(120), "2 мин");
        assert_eq!(human_left(3660), "1 ч 1 мин");
    }

    #[test]
    fn jitter_stays_within_bounds() {
        for _ in 0..20 {
            let value = jitter(3.0);
            assert!(value >= 3.0);
            assert!(value <= 3.0 + 1.2 + 1e-9);
        }
    }
}
