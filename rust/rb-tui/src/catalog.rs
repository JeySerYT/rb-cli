//! Каталог моделей: IDE-кеш, API и общий формат деталей.
//!
//! Порт `rb_tui/catalog.py`. Порядок источников фиксирован: `auto` сначала
//! пробует кеш ИИШКО IDE (без сети и без ключа), затем API. Детали модели
//! (`details`) нужны другим агентам для выгрузки конфигов, поэтому формат
//! повторяет Python-словари один в один.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::api;
use crate::debug;
use crate::ide;
use crate::paths;
use crate::utils::pretty_name;

/// Допустимые значения `--source`.
pub const SOURCES: [&str; 3] = ["auto", "api", "ide"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatalogSource {
    Ide,
    Api,
}

impl CatalogSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ide => "ide",
            Self::Api => "api",
        }
    }
}

/// Одна запись каталога в том же виде, что `ide._normalize` в Python.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelDetail {
    pub id: String,
    pub name: String,
    pub provider: String,
    pub context_window: Option<u64>,
    pub max_tokens: Option<u64>,
    pub input: Vec<String>,
    pub base_url: Option<String>,
    pub reasoning: bool,
}

impl ModelDetail {
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "provider": self.provider,
            "context_window": self.context_window,
            "max_tokens": self.max_tokens,
            "input": self.input,
            "base_url": self.base_url,
            "reasoning": self.reasoning,
        })
    }
}

/// Откуда взялся каталог и насколько он свежий.
#[derive(Clone, Debug, PartialEq)]
pub struct CatalogMeta {
    pub source: CatalogSource,
    pub path: Option<PathBuf>,
    pub mtime: Option<f64>,
    pub age_seconds: Option<u64>,
    pub fetched_at: Option<f64>,
}

impl CatalogMeta {
    /// Каталог из кеша IDE: путь, время правки файла и `fetchedAt` кеша.
    pub fn ide(
        path: Option<PathBuf>,
        mtime: Option<f64>,
        age_seconds: Option<u64>,
        fetched_at: Option<f64>,
    ) -> Self {
        Self {
            source: CatalogSource::Ide,
            path,
            mtime,
            age_seconds,
            fetched_at,
        }
    }

    /// Каталог из API: файла нет, возраст неизвестен.
    pub fn api() -> Self {
        Self {
            source: CatalogSource::Api,
            path: None,
            mtime: None,
            age_seconds: None,
            fetched_at: None,
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "source": self.source.as_str(),
            "path": self.path.as_ref().map(|path| path.display().to_string()),
            "mtime": self.mtime,
            "age_seconds": self.age_seconds,
            "fetched_at": self.fetched_at,
        })
    }
}

/// Результат `fetch`: идентификаторы, владельцы, метаданные и детали.
#[derive(Clone, Debug, PartialEq)]
pub struct Catalog {
    pub models: Vec<String>,
    pub owned: BTreeMap<String, String>,
    pub meta: CatalogMeta,
    pub details: Vec<ModelDetail>,
}

/// `fetch("auto", ...)` с окружением текущего процесса.
pub fn fetch(
    source: &str,
    base: Option<&str>,
    key: Option<&str>,
    ide_cache: Option<&Path>,
) -> Result<Catalog, String> {
    let env = paths::env_map();
    let home = paths::home_dir(&env);
    fetch_with(source, base, key, ide_cache, &env, &home)
}

/// Вариант `fetch` с явным окружением: нужен тестам и агентам.
pub fn fetch_with(
    source: &str,
    base: Option<&str>,
    key: Option<&str>,
    ide_cache: Option<&Path>,
    env: &HashMap<String, String>,
    home: &Path,
) -> Result<Catalog, String> {
    let normalized = source.trim().to_lowercase();
    let source = if normalized.is_empty() {
        "auto".to_string()
    } else {
        normalized
    };
    if !SOURCES.contains(&source.as_str()) {
        debug::warn("catalog", &format!("неизвестный источник: {source}"), &[]);
        return Err(format!("неизвестный источник каталога: {source}"));
    }

    let mut ide_err = None;
    if source == "auto" || source == "ide" {
        match ide::load_catalog(ide_cache, env, home) {
            Ok((details, meta)) => {
                let models = details.iter().map(|model| model.id.clone()).collect();
                let owned = details
                    .iter()
                    .map(|model| (model.id.clone(), model.provider.clone()))
                    .collect();
                return Ok(Catalog {
                    models,
                    owned,
                    meta,
                    details,
                });
            }
            Err(error) => {
                if source == "ide" {
                    debug::warn("catalog", &format!("IDE-кеш недоступен: {error}"), &[]);
                    return Err(error);
                }
                ide_err = Some(error);
            }
        }
    }

    let Some(key) = key.filter(|value| !value.trim().is_empty()) else {
        let suffix = ide_err
            .as_ref()
            .map(|error| format!("; {error}"))
            .unwrap_or_default();
        debug::warn("catalog", &format!("нет ключа и IDE-кеша{suffix}"), &[]);
        return Err(format!("нет apiKey для источника api{suffix}"));
    };

    let base = base
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(api::DEFAULT_BASE);
    let catalog = api::fetch_catalog(base, key).map_err(|error| {
        let error = match &ide_err {
            Some(ide) => format!("{error}; {ide}"),
            None => error,
        };
        debug::error(
            "catalog",
            &format!("каталог по API недоступен: {error}"),
            &[],
        );
        error
    })?;

    let details = catalog
        .models
        .iter()
        .map(|mid| ModelDetail {
            id: mid.clone(),
            name: pretty_name(mid),
            provider: catalog
                .owned
                .get(mid)
                .cloned()
                .unwrap_or_else(|| "unknown".to_string()),
            ..ModelDetail::default()
        })
        .collect();

    Ok(Catalog {
        models: catalog.models,
        owned: catalog.owned,
        meta: CatalogMeta::api(),
        details,
    })
}
