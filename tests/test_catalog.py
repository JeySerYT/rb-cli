from rb_tui import agents
from rb_tui import catalog
from rb_tui import ide
from rb_tui import metrics
from rb_tui import settings
from rb_tui import sync, utils
from unittest import mock
import json
import os
import tempfile
import time
import unittest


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
        self.assertEqual(details[0]["name"], "API Model")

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


class IdeDiscoverTest(unittest.TestCase):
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


DETAILS = [
    {"id": "claude-sonnet-5", "name": "Claude Sonnet 5", "provider": "anthropic",
     "context_window": 200000, "max_tokens": 32000, "input": ["text", "image"],
     "reasoning": True},
    {"id": "deepseek-v4.1-flash", "name": "DeepSeek V4.1 Flash", "provider": "deepseek",
     "context_window": 128000, "max_tokens": 8192, "input": ["text"],
     "reasoning": False},
]

BASE = "https://api.reformboss.com/v1"


class RenderTest(unittest.TestCase):
    def test_all_targets_render(self):
        rendered = agents.render_all(DETAILS, BASE)
        self.assertEqual(set(rendered), set(agents.targets()))
        for target, text in rendered.items():
            self.assertTrue(text.strip(), target)

    def test_unknown_target(self):
        with self.assertRaises(ValueError):
            agents.render("nope", DETAILS, BASE)

    def test_empty_catalog(self):
        with self.assertRaises(ValueError):
            agents.render("opencode", [], BASE)

    def test_unknown_primary(self):
        with self.assertRaises(ValueError):
            agents.render("opencode", DETAILS, BASE, primary="nope")

    def test_trailing_slash_removed(self):
        payload = json.loads(agents.render("openai", DETAILS, BASE + "/"))
        self.assertEqual(payload["baseURL"], BASE)

    def test_string_details_accepted(self):
        text = agents.render("opencode", ["m1", "m2"], BASE)
        payload = json.loads(text)
        self.assertEqual(
            sorted(payload["providers"]["reformboss"]["models"]), ["m1", "m2"],
        )

    def test_broken_entries_skipped(self):
        details = [None, {"name": "no id"}, {"id": " "}, {"id": "ok"}]
        payload = json.loads(agents.render("openai", details, BASE))
        self.assertEqual(payload["models"], ["ok"])

    def test_duplicate_ids_collapsed(self):
        details = [{"id": "dup", "name": "first"}, {"id": "dup", "name": "second"}]
        payload = json.loads(agents.render("opencode", details, BASE))
        self.assertEqual(list(payload["providers"]["reformboss"]["models"]), ["dup"])
        codex = agents.render("codex", details, BASE)
        self.assertEqual(codex.count('[profiles."dup"]'), 1)


class OpenCodeTest(unittest.TestCase):
    def test_fragment_matches_config_shape(self):
        payload = json.loads(agents.render("opencode", DETAILS, BASE))
        provider = payload["providers"]["reformboss"]
        self.assertEqual(provider["package"], agents.OPENCODE_PACKAGE)
        self.assertEqual(provider["name"], "ReformBoss")
        self.assertEqual(provider["settings"]["baseURL"], BASE)
        self.assertEqual(provider["settings"]["apiKey"], "{env:REFORMBOSS_API_KEY}")
        self.assertEqual(
            sorted(provider["models"]),
            ["claude-sonnet-5", "deepseek-v4.1-flash"],
        )
        self.assertEqual(
            provider["models"]["claude-sonnet-5"]["name"], "Claude Sonnet 5",
        )

    def test_explicit_key_is_embedded(self):
        payload = json.loads(agents.render("opencode", DETAILS, BASE, "key"))
        self.assertEqual(payload["providers"]["reformboss"]["settings"]["apiKey"], "key")


class ClaudeTest(unittest.TestCase):
    def test_env_uses_primary_model(self):
        payload = json.loads(agents.render("claude", DETAILS, BASE, "key", "claude-sonnet-5"))
        env = payload["env"]
        self.assertEqual(env["ANTHROPIC_BASE_URL"], BASE)
        self.assertEqual(env["ANTHROPIC_AUTH_TOKEN"], "key")
        self.assertEqual(env["ANTHROPIC_MODEL"], "claude-sonnet-5")
        self.assertEqual(env["ANTHROPIC_SMALL_FAST_MODEL"], "deepseek-v4.1-flash")

    def test_placeholder_key_when_missing(self):
        payload = json.loads(agents.render("claude", DETAILS, BASE))
        self.assertEqual(payload["env"]["ANTHROPIC_AUTH_TOKEN"], "${REFORMBOSS_API_KEY}")


class CodexTest(unittest.TestCase):
    def test_toml_has_provider_and_profiles(self):
        text = agents.render("codex", DETAILS, BASE, primary="deepseek-v4.1-flash")
        self.assertIn('model = "deepseek-v4.1-flash"', text)
        self.assertIn("[model_providers.reformboss]", text)
        self.assertIn(f'base_url = "{BASE}"', text)
        self.assertIn('env_key = "REFORMBOSS_API_KEY"', text)
        self.assertIn('[profiles."claude-sonnet-5"]', text)
        self.assertIn('[profiles."deepseek-v4.1-flash"]', text)


class ContinueTest(unittest.TestCase):
    def test_primary_goes_first(self):
        text = agents.render("continue", DETAILS, BASE, "key", "deepseek-v4.1-flash")
        first = text.split("models:", 1)[1].lstrip().splitlines()[0]
        self.assertIn("DeepSeek V4.1 Flash", first)
        self.assertNotIn("default:", text)

    def test_no_primary_uses_catalog_order(self):
        text = agents.render("continue", DETAILS, BASE, "key")
        first = text.split("models:", 1)[1].lstrip().splitlines()[0]
        self.assertIn("Claude Sonnet 5", first)


class ProfileTest(unittest.TestCase):
    def test_cline_profile_fields(self):
        payload = json.loads(agents.render("cline", DETAILS, BASE, "key"))
        self.assertEqual(payload["apiProvider"], "openai")
        self.assertEqual(payload["openAiBaseUrl"], BASE)
        self.assertEqual(payload["openAiApiKey"], "key")
        self.assertEqual(payload["openAiModelId"], "claude-sonnet-5")
        self.assertEqual(payload["openAiModelInfo"]["contextWindow"], 200000)
        self.assertTrue(payload["openAiModelInfo"]["supportsImages"])

    def test_primary_model(self):
        payload = json.loads(agents.render("roo", DETAILS, BASE, "key", "deepseek-v4.1-flash"))
        self.assertEqual(payload["openAiModelId"], "deepseek-v4.1-flash")
        self.assertFalse(payload["openAiModelInfo"]["supportsImages"])

    def test_cursor_is_instruction_text(self):
        text = agents.render("cursor", DETAILS, BASE, "key", "deepseek-v4.1-flash")
        self.assertIn(BASE, text)
        self.assertIn("deepseek-v4.1-flash", text)
        self.assertIn("claude-sonnet-5", text)


class AiderTest(unittest.TestCase):
    def test_yaml_fields(self):
        text = agents.render("aider", DETAILS, BASE, "key")
        self.assertIn(f'openai-api-base: "{BASE}"', text)
        self.assertIn('openai-api-key: "key"', text)
        self.assertIn('model: "openai/claude-sonnet-5"', text)
        self.assertIn('weak-model: "openai/deepseek-v4.1-flash"', text)


class WriteTest(unittest.TestCase):
    def test_single_file(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = os.path.join(tmp, "nested", "reformboss.toml")
            out = agents.write_output("text\n", path)
            self.assertEqual(out, path)
            with open(path, encoding="utf-8") as f:
                self.assertEqual(f.read(), "text\n")

    def test_single_without_path_returns_text(self):
        self.assertEqual(agents.write_output("text\n", None), "text\n")

    def test_many_into_directory(self):
        rendered = {"opencode": "{}\n", "codex": "a = 1\n"}
        with tempfile.TemporaryDirectory() as tmp:
            out = agents.write_many(rendered, tmp)
            self.assertIn(os.path.join(tmp, "reformboss.opencode.json"), out)
            self.assertIn(os.path.join(tmp, "reformboss.codex.toml"), out)
            self.assertEqual(
                sorted(os.listdir(tmp)),
                ["reformboss.codex.toml", "reformboss.opencode.json"],
            )

    def test_many_into_file_raises(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = os.path.join(tmp, "bundle.txt")
            with open(path, "w", encoding="utf-8") as f:
                f.write("x")
            with self.assertRaises(ValueError):
                agents.write_many({"opencode": "{}\n", "codex": "a = 1\n"}, path)

    def test_many_single_into_file(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = os.path.join(tmp, "bundle.json")
            agents.write_many({"opencode": "{}\n"}, path)
            with open(path, encoding="utf-8") as f:
                self.assertEqual(f.read(), "{}\n")

    def test_many_without_path_returns_text(self):
        text = agents.write_many({"opencode": "{}\n", "codex": "a = 1\n"})
        self.assertIn("# === opencode", text)
        self.assertIn("# === codex", text)


if __name__ == "__main__":
    unittest.main()


class SyncTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.state = os.path.join(self.tmp.name, "catalog-state.json")
        self.missing = os.path.join(self.tmp.name, "missing.json")
        self.log = os.path.join(self.tmp.name, "auto-sync.log")
        for patcher in (
            mock.patch.object(sync, "STATE", self.state),
            mock.patch.object(sync, "MISSING", self.missing),
            mock.patch.object(sync, "LOG", self.log),
            mock.patch.object(metrics, "METRICS_HISTORY",
                              os.path.join(self.tmp.name, "metrics.json")),
            mock.patch.object(sync, "apply_edits", return_value=(True, "bak")),
            mock.patch.object(sync, "log_auto"),
            # auto_sync вызывает auto_cleanup: без этих двух патчей тесты
            # чистили бы мои настоящие бэкапы и читали настоящий settings.json.
            mock.patch.object(utils, "CONFIG",
                              os.path.join(self.tmp.name, "opencode.json")),
            mock.patch.object(settings, "PATH",
                              os.path.join(self.tmp.name, "settings.json")),
        ):
            patcher.start()
            self.addCleanup(patcher.stop)

    def test_catalog_roundtrip_keeps_owners(self):
        sync.save_catalog(["a", "b"], {"a": "deepseek"})
        date, models = sync.load_prev_catalog()
        self.assertEqual(models, ["a", "b"])
        self.assertIsNotNone(date)
        self.assertEqual(sync.load_catalog_owned(), {"a": "deepseek"})

    def test_new_models_are_added(self):
        sync.auto_sync(["new"], [], ["new"])
        sync.apply_edits.assert_called_once()
        kwargs = sync.apply_edits.call_args.kwargs
        self.assertEqual(kwargs["adds"], ["new"])

    def test_recently_dead_new_models_are_skipped(self):
        with mock.patch.object(sync, "known_dead", return_value=["dead"]):
            sync.auto_sync(["dead", "new"], [], ["dead", "new"])
        kwargs = sync.apply_edits.call_args.kwargs
        self.assertEqual(kwargs["adds"], ["new"])

    def test_skipped_known_dead_is_not_active_for_refs(self):
        with open(utils.CONFIG, "w", encoding="utf-8") as f:
            f.write(
                '{"provider": {"reformboss": {"models": '
                '{"dead": {}, "alive": {}}}}, "model": "reformboss/dead"}'
            )
        selected = mock.Mock(side_effect=[("dead", "dead"), ("alive", "alive")])
        with mock.patch.object(sync, "known_dead", return_value=["dead"]), \
                mock.patch.object(sync, "choose_refs", selected):
            sync.auto_sync(["dead"], [], ["dead", "alive"])
        self.assertEqual(len(selected.call_args_list), 2)
        self.assertEqual(selected.call_args_list[1].args[0], ["alive"])

    def test_stale_model_ref_is_fixed_on_quiet_sync(self):
        with open(utils.CONFIG, "w", encoding="utf-8") as f:
            f.write(
                '{"provider": {"reformboss": {"models": {"gone": {}}}},'
                ' "model": "reformboss/gone"}'
            )
        sync.auto_sync([], [], ["live-model"])
        sync.apply_edits.assert_called_once()
        kwargs = sync.apply_edits.call_args.kwargs
        self.assertEqual(kwargs["adds"], [])
        self.assertEqual(kwargs["refs"], (["live-model"], "live-model", "live-model"))

    def test_hide_failed_comments_only_new_hard_failures(self):
        results = [
            ("new-err", "ERR", None, None, 1.0, 0, "", "no_channel_for_model"),
            ("new-no", "NO", None, None, 1.0, 0, "", "пустой стрим"),
            ("new-skip", "SKIP", None, None, 1.0, 0, "", "rate_limit"),
            ("old-err", "ERR", None, None, 1.0, 0, "", "boom"),
        ]
        hidden, _msg = sync.hide_failed(results, ["new-err", "new-no", "new-skip"])
        self.assertEqual(hidden, 2)
        kwargs = sync.apply_edits.call_args.kwargs
        self.assertEqual(kwargs["comment_out"], ["new-err", "new-no"])
        self.assertEqual(kwargs["note"], "не отвечает с")

    def test_missing_models_pruned_after_days(self):
        with open(self.missing, "w", encoding="utf-8") as f:
            json.dump({"gone": {"count": 1, "since": "2020-01-01"}}, f)
        sync.auto_sync([], ["gone"], ["alive"])
        kwargs = sync.apply_edits.call_args.kwargs
        self.assertEqual(kwargs["comment_out"], ["gone"])

    def test_recent_missing_is_not_pruned(self):
        # Модель пропала только что: трёх дней ещё не прошло.
        sync.auto_sync([], ["gone"], ["alive"])
        sync.apply_edits.assert_not_called()

    def test_missing_models_pruned_after_threshold(self):
        with mock.patch.dict(os.environ, {"REFORMBOSS_PRUNE_AFTER": "2"}):
            sync.auto_sync([], ["gone"], ["alive"])
            self.assertFalse(sync.apply_edits.called)
            sync.auto_sync([], ["gone"], ["alive"])

        kwargs = sync.apply_edits.call_args.kwargs
        self.assertEqual(kwargs["comment_out"], ["gone"])
        with open(self.missing, encoding="utf-8") as f:
            self.assertNotIn("gone", json.load(f))

    def test_stale_ide_cache_skips_config_edits(self):
        meta = {"source": "ide", "age_seconds": 90 * 3600}
        sync.auto_sync(["new"], ["gone"], ["new"], source_meta=meta)
        sync.apply_edits.assert_not_called()

    def test_fresh_ide_cache_still_syncs(self):
        meta = {"source": "ide", "age_seconds": 3600}
        sync.auto_sync(["new"], [], ["new"], source_meta=meta)
        sync.apply_edits.assert_called_once()

    def test_failed_edit_keeps_missing_counters(self):
        # Неудачная правка не должна приближать удаление моделей.
        sync.apply_edits.return_value = (False, "boom")
        with mock.patch.dict(os.environ, {"REFORMBOSS_PRUNE_AFTER": "1"}):
            ok = sync.auto_sync([], ["gone"], ["alive"])
        self.assertFalse(ok)
        self.assertFalse(os.path.exists(self.missing))

    def test_rollback_restores_last_valid_backup(self):
        config_path = os.path.join(self.tmp.name, "opencode.json")
        backup = config_path + ".bak-20260101-000000"
        with open(backup, "w", encoding="utf-8") as f:
            f.write('{"providers": {"reformboss": {}}}')
        with open(config_path, "w", encoding="utf-8") as f:
            f.write("{broken")
        with mock.patch.object(utils, "CONFIG", config_path), \
                mock.patch.object(sync, "backup_config", return_value="bak"):
            ok, name = sync.auto_rollback()
        self.assertTrue(ok)
        self.assertEqual(name, os.path.basename(backup))
        with open(config_path, encoding="utf-8") as f:
            self.assertIn("reformboss", f.read())

    def test_rollback_skips_unreadable_backup(self):
        config_path = os.path.join(self.tmp.name, "opencode.json")
        good = config_path + ".bak-20260101-000000"
        bad = config_path + ".bak-20260102-000000"
        with open(good, "w", encoding="utf-8") as f:
            f.write('{"providers": {"reformboss": {}}}')
        with open(bad, "wb") as f:
            f.write(b"\xff\xfe\x00")
        with open(config_path, "w", encoding="utf-8") as f:
            f.write("{broken")
        with mock.patch.object(utils, "CONFIG", config_path), \
                mock.patch.object(sync, "backup_config", return_value="bak"):
            ok, name = sync.auto_rollback()
        self.assertTrue(ok)
        self.assertEqual(name, os.path.basename(good))

    def test_rollback_without_backups(self):
        with mock.patch.object(utils, "CONFIG", os.path.join(self.tmp.name, "none.json")):
            ok, msg = sync.auto_rollback()
        self.assertFalse(ok)
        self.assertIn("нет", msg)


if __name__ == "__main__":
    unittest.main()
