# TODO

Отложенные задачи. Короткая запись здесь, подробности и обсуждение – в issue.

- [ ] Коды ошибок шлюза в понятные сообщения в `--setup`, `--doctor` и
  `--probe-model` (`ide_only`, `ide_no_key`, `ide_session_invalid`,
  `provider_forbidden`, `model_not_found`, `token_concurrency_limit`,
  `catalog_probe_detected`), плюс строка «прямой API» в `--doctor`.
  Issue: [#10](https://github.com/JeySerYT/rb-tui/issues/10)
- [ ] Проверить на ключе младшего ранга, что `--setup` не печатает сырой JSON
  (зависит от #10).