"""Тесты каталога из локального кеша ИИШКО IDE."""

import json
import os
import tempfile
import time
import unittest
from unittest import mock

from rb_tui import ide


def write(path, payload):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as f:
        json.dump(payload, f, ensure_ascii=False)


def model(mid, name=None, **extra):
    value = {"id": mid, "name": name or mid, "provider": "iishko"}
    value.update(extra)
    return value


class CandidatesTest(unittest.TestCase):
    def test_default_home(self):
        home = os.path.join(os.sep, "Users", "me")
        self.assertEqual(ide.ide_home({}, home), os.path.join(home, ".iishko-ide"))
        for path in ide.cache_candidates({}, home):
            self.assertIn(".iishko-ide", path)
            self.assertIn("iishko", path)
            self.assertTrue(path.endswith("models-cache.json"))

    def test_iishko_home_wins(self):
        home = os.path.join(os.sep, "home", "me")
        env = {"IISHKO_HOME": "~/custom"}
        self.assertEqual(ide.ide_home(env, home), os.path.join(home, "custom"))

    def test_explicit_cache_file(self):
        path = os.path.join(os.sep, "tmp", "models.json")
        self.assertEqual(ide.cache_candidates({"RB_TUI_IDE_CACHE": path}), [path])

    def test_explicit_cache_dir(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = os.path.join(tmp, "cache")
            os.makedirs(path)
            candidates = ide.cache_candidates({"RB_TUI_IDE_CACHE": path})
            self.assertEqual(
                candidates,
                [os.path.join(path, "iishko", "models-cache.json"),
                 os.path.join(path, "models-cache.json")],
            )


class DiscoverTest(unittest.TestCase):
    def test_picks_newest(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = os.path.join(tmp, ".iishko-ide")
            old = os.path.join(base, "userdata", "iishko", "models-cache.json")
            new = os.path.join(base, "dev", "iishko", "models-cache.json")
            write(old, {})
            write(new, {})
            now = time.time()
            os.utime(old, (now - 100, now - 100))
            os.utime(new, (now, now))
            self.assertEqual(ide.discover_cache({}, home=tmp), new)

    def test_missing_returns_none(self):
        with tempfile.TemporaryDirectory() as tmp:
            self.assertIsNone(ide.discover_cache({}, home=tmp))


class ParseCatalogTest(unittest.TestCase):
    def test_ide_cache_shape(self):
        payload = {
            "abc": {
                "fetchedAt": 1000,
                "models": [
                    model("gpt-6-luna", name="GPT-6 Luna", contextWindow=1000000,
                          maxTokens=65536, input=["text", "image"], reasoning=True),
                    {"id": ""},
                    {"name": "no id"},
                    None,
                ],
            },
        }
        details, fetched = ide.parse_catalog(payload)
        self.assertEqual(fetched, 1000)
        self.assertEqual([m["id"] for m in details], ["gpt-6-luna"])
        self.assertEqual(details[0]["name"], "GPT-6 Luna")
        self.assertEqual(details[0]["context_window"], 1000000)
        self.assertEqual(details[0]["input"], ["text", "image"])
        self.assertTrue(details[0]["reasoning"])

    def test_api_dump_shape(self):
        payload = {"data": [model("a"), {"id": "b", "owned_by": "x"}]}
        details, fetched = ide.parse_catalog(payload)
        self.assertIsNone(fetched)
        self.assertEqual([m["id"] for m in details], ["a", "b"])
        self.assertEqual(details[1]["provider"], "x")

    def test_newer_entry_wins_duplicate(self):
        payload = {
            "old": {"fetchedAt": 1, "models": [model("dup", name="old")]},
            "new": {"fetchedAt": 2, "models": [model("dup", name="new")]},
        }
        details, fetched = ide.parse_catalog(payload)
        self.assertEqual(fetched, 2)
        self.assertEqual(len(details), 1)
        self.assertEqual(details[0]["name"], "new")

    def test_single_entry_with_models(self):
        payload = {"fetchedAt": 5, "models": [model("x")]}
        details, fetched = ide.parse_catalog(payload)
        self.assertEqual([m["id"] for m in details], ["x"])
        self.assertEqual(fetched, 5)

    def test_garbage_does_not_crash(self):
        self.assertEqual(ide.parse_catalog("nope"), ([], None))
        self.assertEqual(ide.parse_catalog({"weird": 1}), ([], None))


class LoadCatalogTest(unittest.TestCase):
    def test_load_from_explicit_path(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = os.path.join(tmp, "models-cache.json")
            write(path, {"k": {"fetchedAt": 1, "models": [model("m1")]}})
            details, meta, err = ide.load_catalog(path)
            self.assertIsNone(err)
            self.assertEqual([m["id"] for m in details], ["m1"])
            self.assertEqual(meta["source"], "ide")
            self.assertEqual(meta["path"], path)

    def test_missing_path(self):
        details, meta, err = ide.load_catalog(os.path.join(os.sep, "missing.json"))
        self.assertIsNone(details)
        self.assertIn("не найден", err)

    def test_empty_catalog(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = os.path.join(tmp, "models-cache.json")
            write(path, {"k": {"models": []}})
            details, _meta, err = ide.load_catalog(path)
            self.assertIsNone(details)
            self.assertIn("нет моделей", err)

    def test_broken_json(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = os.path.join(tmp, "models-cache.json")
            with open(path, "w", encoding="utf-8") as f:
                f.write("{")
            details, _meta, err = ide.load_catalog(path)
            self.assertIsNone(details)
            self.assertIn("не смог разобрать", err)

    def test_size_limit(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = os.path.join(tmp, "models-cache.json")
            with open(path, "wb") as f:
                f.write(b"{" + b"0" * (ide.MAX_CACHE_BYTES + 1))
            details, _meta, err = ide.load_catalog(path)
            self.assertIsNone(details)
            self.assertIn("разобрать", err)

    def test_discovers_cache(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = os.path.join(tmp, ".iishko-ide", "userdata", "iishko",
                                "models-cache.json")
            write(path, {"k": {"models": [model("found")]}})
            details, meta, err = ide.load_catalog(env={}, home=tmp)
            self.assertIsNone(err)
            self.assertEqual(details[0]["id"], "found")
            self.assertEqual(meta["path"], path)


class NoSecretsTest(unittest.TestCase):
    def test_load_does_not_touch_device_token(self):
        """Каталог читается только из models-cache.json, device.json не трогаем."""
        with tempfile.TemporaryDirectory() as tmp:
            base = os.path.join(tmp, ".iishko-ide", "userdata", "iishko")
            write(os.path.join(base, "models-cache.json"),
                  {"k": {"models": [model("m")]}})
            write(os.path.join(base, "device.json"), {"deviceToken": "secret"})
            with mock.patch("builtins.open", wraps=open) as opened:
                ide.load_catalog(env={}, home=tmp)
            paths = [str(call.args[0]) for call in opened.call_args_list]
            self.assertFalse(any("device.json" in p for p in paths))


if __name__ == "__main__":
    unittest.main()
