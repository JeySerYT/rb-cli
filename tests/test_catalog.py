"""Тесты выбора источника каталога: IDE-кеш, API и auto."""

import json
import os
import tempfile
import unittest
from unittest import mock

from rb_tui import catalog


def write(path, payload):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as f:
        json.dump(payload, f, ensure_ascii=False)


def cache_payload(*ids):
    return {
        "key": {
            "fetchedAt": 1000,
            "models": [
                {"id": mid, "name": mid.upper(), "provider": "iishko",
                 "contextWindow": 128000, "maxTokens": 8192,
                 "input": ["text", "image"], "reasoning": True}
                for mid in ids
            ],
        },
    }


class IdeSourceTest(unittest.TestCase):
    def test_ide_reads_cache(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = os.path.join(tmp, "models-cache.json")
            write(path, cache_payload("b-model", "a-model"))
            models, owned, err, meta, details = catalog.fetch("ide", ide_cache=path)
        self.assertIsNone(err)
        self.assertEqual(models, ["a-model", "b-model"])
        self.assertEqual(owned, {"a-model": "iishko", "b-model": "iishko"})
        self.assertEqual(meta["source"], "ide")
        self.assertEqual(len(details), 2)
        self.assertEqual(details[0]["context_window"], 128000)

    def test_ide_does_not_call_api(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = os.path.join(tmp, "models-cache.json")
            write(path, cache_payload("m"))
            with mock.patch.object(catalog, "fetch_catalog") as fetch:
                models, _owned, err, _meta, _details = catalog.fetch(
                    "ide", key="secret", ide_cache=path,
                )
        fetch.assert_not_called()
        self.assertIsNone(err)
        self.assertEqual(models, ["m"])

    def test_ide_missing_reports_error(self):
        models, _owned, err, meta, details = catalog.fetch(
            "ide", ide_cache=os.path.join(os.sep, "missing", "models-cache.json"),
        )
        self.assertIsNone(models)
        self.assertIsNone(meta)
        self.assertIsNone(details)
        self.assertIn("не найден", err)


class AutoSourceTest(unittest.TestCase):
    def test_auto_prefers_ide_cache(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = os.path.join(tmp, "models-cache.json")
            write(path, cache_payload("from-ide"))
            with mock.patch.object(catalog, "fetch_catalog") as fetch:
                models, _owned, err, meta, _details = catalog.fetch("auto", ide_cache=path)
        fetch.assert_not_called()
        self.assertIsNone(err)
        self.assertEqual(models, ["from-ide"])
        self.assertEqual(meta["source"], "ide")

    def test_auto_falls_back_to_api(self):
        with tempfile.TemporaryDirectory() as tmp:
            missing = os.path.join(tmp, "models-cache.json")
            with mock.patch.object(catalog, "fetch_catalog",
                                   return_value=(["api-model"], {"api-model": "x"}, None)):
                models, owned, err, meta, details = catalog.fetch(
                    "auto", "https://x/v1", "key", missing,
                )
        self.assertIsNone(err)
        self.assertEqual(models, ["api-model"])
        self.assertEqual(owned["api-model"], "x")
        self.assertEqual(meta["source"], "api")
        self.assertEqual(details[0]["provider"], "x")

    def test_auto_without_cache_and_key_keeps_ide_error(self):
        with tempfile.TemporaryDirectory() as tmp:
            missing = os.path.join(tmp, "models-cache.json")
            models, _owned, err, _meta, _details = catalog.fetch(
                "auto", ide_cache=missing,
            )
        self.assertIsNone(models)
        self.assertIn("apiKey", err)
        self.assertIn("не найден", err)

    def test_auto_api_failure_keeps_ide_error(self):
        with tempfile.TemporaryDirectory() as tmp:
            missing = os.path.join(tmp, "models-cache.json")
            with mock.patch.object(catalog, "fetch_catalog",
                                   return_value=(None, None, "HTTP 403")):
                models, _owned, err, _meta, _details = catalog.fetch(
                    "auto", "https://x/v1", "key", missing,
                )
        self.assertIsNone(models)
        self.assertIn("HTTP 403", err)
        self.assertIn("не найден", err)


class ApiSourceTest(unittest.TestCase):
    def test_api_ignores_ide_cache(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = os.path.join(tmp, "models-cache.json")
            write(path, cache_payload("from-cache"))
            with mock.patch.object(catalog, "fetch_catalog",
                                   return_value=(["from-api"], {}, None)) as fetch:
                models, _owned, err, meta, _details = catalog.fetch(
                    "api", "https://x/v1", "key", path,
                )
        fetch.assert_called_once_with("https://x/v1", "key")
        self.assertIsNone(err)
        self.assertEqual(models, ["from-api"])
        self.assertEqual(meta["source"], "api")
        self.assertIsNone(meta["path"])

    def test_api_without_key(self):
        models, _owned, err, _meta, _details = catalog.fetch(
            "api", "https://x/v1", None,
        )
        self.assertIsNone(models)
        self.assertIn("apiKey", err)

    def test_api_error_passes_through(self):
        with mock.patch.object(catalog, "fetch_catalog",
                               return_value=(None, None, "boom")):
            models, _owned, err, _meta, _details = catalog.fetch(
                "api", "https://x/v1", "key",
            )
        self.assertIsNone(models)
        self.assertEqual(err, "boom")


class UnknownSourceTest(unittest.TestCase):
    def test_unknown_source(self):
        models, _owned, err, _meta, _details = catalog.fetch("nope")
        self.assertIsNone(models)
        self.assertIn("неизвестный источник", err)


if __name__ == "__main__":
    unittest.main()
