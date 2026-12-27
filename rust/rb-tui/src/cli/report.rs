//! Синхронизация, проба одной модели, отчёт и интерактивный запуск.

use std::path::Path;

use super::helpers;
use super::parser::Args;
use crate::app::AppPaths;
use crate::catalog;
use crate::config;
use crate::interactive;
use crate::sync;
use crate::utils::Paint;

/// Основная ветка после чтения конфига: каталог, `probe`, `sync`, отчёт,
/// тесты и интерактивный экран. Всегда возвращает код выхода.
pub fn dispatch(
    paint: &Paint,
    paths: &AppPaths,
    args: &Args,
    cfg_models: &[String],
    base: &str,
    key: Option<&str>,
) -> i32 {
    let catalog_data = match catalog::fetch(&args.source, Some(base), key, helpers::ide_cache(args))
    {
        Ok(value) => value,
        Err(err) => return helpers::fail(paint, &format!("  каталог недоступен: {err}")),
    };
    let live = catalog_data.models;
    let owned = catalog_data.owned;
    let meta = catalog_data.meta;

    let new: Vec<String> = live
        .iter()
        .filter(|model| !cfg_models.contains(model))
        .cloned()
        .collect();
    let gone: Vec<String> = cfg_models
        .iter()
        .filter(|model| !live.contains(model))
        .cloned()
        .collect();

    let (prev_date, prev) = sync::load_prev_catalog(&paths.state());
    let (appeared, disappeared) = match &prev {
        None => (Vec::new(), Vec::new()),
        Some(prev) => (
            live.iter()
                .filter(|model| !prev.contains(model))
                .cloned()
                .collect(),
            prev.iter()
                .filter(|model| !live.contains(model))
                .cloned()
                .collect(),
        ),
    };
    let _ = sync::save_catalog(&paths.state(), &live, Some(&owned));

    if let Some(mid) = &args.probe_model {
        return super::report_ops::run_probe_model(paint, paths, live.as_slice(), base, key, mid);
    }

    if args.sync {
        return super::report_ops::run_sync(
            paint, paths, args, &live, &new, &gone, &meta, base, key,
        );
    }

    if args.report || args.test || !helpers::interactive() {
        return super::report_ops::run_report(
            paint,
            paths,
            args,
            cfg_models,
            &live,
            &new,
            &gone,
            &appeared,
            &disappeared,
            prev_date.as_deref(),
            &meta,
            base,
            key,
        );
    }

    let source = args.source.clone();
    let base_owned = base.to_string();
    let ide = args.ide_cache.clone();
    let paths_for_refresh = paths.clone();
    let mut refresh = || -> Result<interactive::RefreshState, String> {
        let found = catalog::fetch(
            &source,
            Some(&base_owned),
            key,
            ide.as_deref().map(Path::new),
        )
        .map_err(|err| {
            if err.is_empty() {
                "каталог недоступен".to_string()
            } else {
                err
            }
        })?;
        let loaded =
            config::load_config(&paths_for_refresh.config).map_err(|err| err.to_string())?;
        let new_live = found.models;
        let new_models: Vec<String> = new_live
            .iter()
            .filter(|model| !loaded.models.contains(model))
            .cloned()
            .collect();
        let gone_models: Vec<String> = loaded
            .models
            .iter()
            .filter(|model| !new_live.contains(model))
            .cloned()
            .collect();
        let (prev_date, prev) = sync::load_prev_catalog(&paths_for_refresh.state());
        let (appeared, disappeared) = match prev {
            None => (Vec::new(), Vec::new()),
            Some(prev) => (
                new_live
                    .iter()
                    .filter(|model| !prev.contains(model))
                    .cloned()
                    .collect(),
                prev.iter()
                    .filter(|model| !new_live.contains(model))
                    .cloned()
                    .collect(),
            ),
        };
        let _ = sync::save_catalog(&paths_for_refresh.state(), &new_live, Some(&found.owned));
        Ok(interactive::RefreshState {
            live: new_live,
            new: new_models,
            gone: gone_models,
            cfg_models: loaded.models,
            prev_date,
            appeared,
            disappeared,
            source_meta: Some(found.meta),
        })
    };

    let run_args = interactive::RunArgs {
        base: base.to_string(),
        key: key.unwrap_or_default().to_string(),
        live,
        new,
        gone,
        prev_date,
        appeared,
        disappeared,
        cfg_models: cfg_models.to_vec(),
        probe_budget: args.probe_budget,
        source_meta: Some(meta),
    };
    let mut host = interactive::SystemHost;
    interactive::run(&mut host, paths, paint, run_args, Some(&mut refresh));
    0
}
