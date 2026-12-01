"""Тесты одношаговой настройки: ключ, слияние конфигов, агенты."""

import io
import json
import os
import tempfile
import unittest
from unittest import mock

from rb_tui import setup, utils


DETAILS = [
    {"id": "deepseek-v4-pro", "name": "DeepSeek V4 Pro", "provider": "iishko",
     "context_window": None, "max_tokens": None, "input": [], "reasoning": False},
    {"id": "deepseek-v4-flash", "name": "DeepSeek V4 Flash", "provider": "iishko",
     "context_window": None, "max_tokens": None, "input": [], "reasoning": False},
]


def _read(path):
    with open(path, encoding="utf-8") as f:
        return f.read()


def _json(text):
    return json.loads(utils.strip_jsonc(text))


class InsertMemberTest(unittest.TestCase):
    def test_empty_object(self):
        text = "{}"
        out = setup.insert_member(text, 0, 1, '"a": 1')
        self.assertEqual(_json(out), {"a": 1})

    def test_after_last_member(self):
        text = '{\n  "a": 1\n}'
        out = setup.insert_member(text, 0, text.index("}"), '"b": 2')
        self.assertEqual(_json(out), {"a": 1, "b": 2})

    def test_trailing_comma(self):
        text = '{\n  "a": 1,\n}'
        out = setup.insert_member(text, 0, text.index("}"), '"b": 2')
        self.assertEqual(_json(out), {"a": 1, "b": 2})

    def test_comments_survive(self):
        text = '{\n  // верх\n  "a": 1 // хвост\n}'
        out = setup.insert_member(text, 0, text.rindex("}"), '"b": 2')
        self.assertEqual(_json(out), {"a": 1, "b": 2})
        self.assertIn("// верх", out)
        self.assertIn("// хвост", out)


class MergeProviderTest(unittest.TestCase):
    def test_new_config_gets_provider(self):
        out, primary = setup.merge_provider("{}", "https://x/v1", "k", DETAILS)
        data = _json(out)
        self.assertEqual(primary, "deepseek-v4-pro")
        self.assertEqual(
            sorted(data["provider"]["reformboss"]["models"]),
            ["deepseek-v4-flash", "deepseek-v4-pro"],
        )
        self.assertEqual(data["provider"]["reformboss"]["settings"]["apiKey"], "k")

    def test_existing_provider_is_replaced_not_duplicated(self):
        raw = json.dumps({
            "provider": {"reformboss": {"models": {"old": {}}, "settings": {}}},
        })
        out, _primary = setup.merge_provider(raw, "https://x/v1", "k", DETAILS)
        data = _json(out)
        self.assertEqual(out.count('"reformboss"'), 1)
        self.assertEqual(
            sorted(data["provider"]["reformboss"]["models"]),
            ["deepseek-v4-flash", "deepseek-v4-pro"],
        )

    def test_unknown_provider_keys_survive(self):
        raw = json.dumps({
            "provider": {"reformboss": {
                "npm": "@ai-sdk/openai-compatible",
                "name": "ReformBoss",
                "options": {"baseURL": "old", "apiKey": "old-key"},
                "models": {},
            }},
        })
        out, _primary = setup.merge_provider(raw, "https://x/v1", "k", DETAILS)
        prov = _json(out)["provider"]["reformboss"]
        self.assertEqual(prov["npm"], "@ai-sdk/openai-compatible")
        self.assertEqual(prov["name"], "ReformBoss")
        self.assertEqual(prov["options"]["apiKey"], "k")
        self.assertEqual(prov["options"]["baseURL"], "https://x/v1")

    def test_stale_model_ref_is_fixed(self):
        raw = json.dumps({"provider": {}, "model": "reformboss/gone",
                          "small_model": "reformboss/gone"})
        out, primary = setup.merge_provider(raw, "https://x/v1", "k", DETAILS)
        data = _json(out)
        self.assertEqual(data["model"], "reformboss/" + primary)
        self.assertEqual(data["small_model"], "reformboss/" + primary)

    def test_live_model_ref_is_kept(self):
        raw = json.dumps({"provider": {}, "model": "reformboss/deepseek-v4-flash"})
        out, _primary = setup.merge_provider(raw, "https://x/v1", "k", DETAILS)
        self.assertEqual(_json(out)["model"], "reformboss/deepseek-v4-flash")

    def test_broken_json_raises(self):
        with self.assertRaises(ValueError):
            setup.merge_provider("{", "https://x/v1", "k", DETAILS)


class MergeEnvTest(unittest.TestCase):
    def test_creates_env_block(self):
        out = setup._merge_env("{}", {"A": "1", "B": "2"})
        self.assertEqual(_json(out), {"env": {"A": "1", "B": "2"}})

    def test_adds_to_existing_env(self):
        raw = '{\n  "env": {\n    "KEEP": "1"\n  }\n}'
        out = setup._merge_env(raw, {"A": "2"})
        self.assertEqual(_json(out), {"env": {"KEEP": "1", "A": "2"}})


class ResolveTest(unittest.TestCase):
    def test_explicit_wins(self):
        key, source = setup.resolve_key("explicit", {"REFORMBOSS_API_KEY": "env"})
        self.assertEqual(key, "explicit")
        self.assertEqual(source, "--key")

    def test_known_env_names(self):
        for name in setup.KEY_ENVS:
            key, source = setup.resolve_key(None, {name: "v-" + name}, {})
            self.assertEqual(key, "v-" + name)
            self.assertIn(name, source)

    def test_config_key(self):
        key, source = setup.resolve_key(None, {}, {"apiKey": "cfg"})
        self.assertEqual(key, "cfg")
        self.assertIn("конфиг", source)

    def test_stored_key(self):
        with mock.patch.object(utils, "load_stored_key", return_value="stored"):
            key, _source = setup.resolve_key(None, {}, {})
        self.assertEqual(key, "stored")

    def test_missing(self):
        with mock.patch.object(utils, "load_stored_key", return_value=None):
            self.assertEqual(setup.resolve_key(None, {}, {}), (None, None))

    def test_base_default(self):
        self.assertEqual(setup.resolve_base(None, {}, {}),
                         "https://api.reformboss.com/v1")
        self.assertEqual(setup.resolve_base("https://a/v1/", {}, {}), "https://a/v1")


class DetectAgentsTest(unittest.TestCase):
    def test_detects_by_dirs_and_extensions(self):
        with tempfile.TemporaryDirectory() as tmp:
            os.makedirs(os.path.join(tmp, ".claude"))
            os.makedirs(os.path.join(tmp, ".codex"))
            os.makedirs(os.path.join(tmp, ".continue"))
            os.makedirs(os.path.join(tmp, ".vscode", "extensions",
                                     "saoudrizwan.claude-dev-1.0"))
            os.makedirs(os.path.join(tmp, ".vscode", "extensions",
                                     "rooveterinaryinc.roo-cline-1"))
            with mock.patch("rb_tui.setup.shutil.which", return_value=None):
                found = setup.detect_agents({}, tmp)
        self.assertTrue({"claude", "codex", "continue", "cline", "roo"} <= found)
        self.assertNotIn("kilo", found)

    def test_empty_machine(self):
        with tempfile.TemporaryDirectory() as tmp, \
                mock.patch("rb_tui.setup.shutil.which", return_value=None):
            found = setup.detect_agents({}, tmp)
        self.assertEqual(found, set())


class InstallersTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.home = self.tmp.name
        cache = mock.patch.object(utils, "CACHE", os.path.join(self.home, "cache"))
        cache.start()
        self.addCleanup(cache.stop)

    def test_opencode_creates_config(self):
        with mock.patch.object(setup.paths, "discover_config",
                              return_value=os.path.join(self.home, "opencode.json")):
            lines, path = setup.install_opencode(DETAILS, "https://x/v1", "k",
                                                 home=self.home)
        self.assertTrue(os.path.isfile(path))
        self.assertIn("OK", "\n".join(lines))
        data = _json(_read(path))
        self.assertEqual(data["model"], "reformboss/deepseek-v4-pro")

    def test_opencode_updates_existing(self):
        path = os.path.join(self.home, "opencode.json")
        with open(path, "w", encoding="utf-8") as f:
            json.dump({"provider": {"reformboss": {"models": {"old": {}}}}}, f)
        with mock.patch.object(setup.paths, "discover_config", return_value=path):
            setup.install_opencode(DETAILS, "https://x/v1", "k", home=self.home)
        data = _json(_read(path))
        self.assertEqual(sorted(data["provider"]["reformboss"]["models"]),
                         ["deepseek-v4-flash", "deepseek-v4-pro"])
        backups = [n for n in os.listdir(self.home) if n.startswith("opencode.json.bak-")]
        self.assertEqual(len(backups), 1)

    def test_codex_creates_valid_toml(self):
        try:
            import tomllib
        except ImportError:
            self.skipTest("нет tomllib")
        lines, path = setup.install_codex(DETAILS, "https://x/v1", home=self.home)
        self.assertIn("OK", "\n".join(lines))
        data = tomllib.loads(_read(path))
        self.assertEqual(data["model_provider"], "reformboss")
        self.assertIn("reformboss", data["model_providers"])

    def test_codex_appends_to_existing(self):
        try:
            import tomllib
        except ImportError:
            self.skipTest("нет tomllib")
        path = os.path.join(self.home, ".codex", "config.toml")
        os.makedirs(os.path.dirname(path))
        with open(path, "w", encoding="utf-8") as f:
            f.write('model = "gpt-5"\n')
        setup.install_codex(DETAILS, "https://x/v1", home=self.home)
        data = tomllib.loads(_read(path))
        self.assertIn("reformboss", data["model_providers"])
        self.assertEqual(data["model"], "gpt-5")

    def test_claude_merges_env(self):
        path = os.path.join(self.home, ".claude", "settings.json")
        os.makedirs(os.path.dirname(path))
        with open(path, "w", encoding="utf-8") as f:
            json.dump({"env": {"KEEP": "1"}}, f)
        setup.install_claude(DETAILS, "https://x/v1", "k", home=self.home)
        data = _json(_read(path))
        self.assertEqual(data["env"]["KEEP"], "1")
        self.assertEqual(data["env"]["ANTHROPIC_AUTH_TOKEN"], "k")

    def test_snippet_written_to_cache(self):
        _lines, path = setup.install_snippet("cline", DETAILS, "https://x/v1", "k")
        self.assertTrue(os.path.isfile(path))
        self.assertIn("cline", path)


class RunAndDoctorTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.cache = mock.patch.object(utils, "CACHE", self.tmp.name)
        self.cache.start()
        self.addCleanup(self.cache.stop)
        self.config = os.path.join(self.tmp.name, "opencode.json")
        self.fetch = mock.patch.object(
            setup.catalog, "fetch",
            return_value=(["deepseek-v4-pro", "deepseek-v4-flash"],
                          {"deepseek-v4-pro": "iishko"},
                          None, {"source": "api"}, DETAILS),
        )
        self.fetch.start()
        self.addCleanup(self.fetch.stop)

    def test_run_dry_run_writes_nothing(self):
        out = io.StringIO()
        lines, code = setup.run(
            key="k", agents=["opencode"], dry_run=True, out=out,
            env={}, home=self.tmp.name,
        )
        self.assertEqual(code, 0)
        self.assertFalse(os.path.isfile(self.config))
        self.assertFalse(os.path.isfile(utils.stored_key_file()))
        self.assertIn("dry-run", "\n".join(lines))

    def test_run_bad_key_fails(self):
        with mock.patch.object(setup.catalog, "fetch",
                               return_value=(None, None, "HTTP 401", None, None)):
            out = io.StringIO()
            _lines, code = setup.run(key="bad", agents=["opencode"], out=out,
                                     env={}, home=self.tmp.name)
        self.assertEqual(code, 1)

    def test_run_saves_key(self):
        with mock.patch.object(setup.paths, "discover_config",
                               return_value=self.config):
            setup.run(key="k", agents=["opencode"], out=io.StringIO(),
                      env={}, home=self.tmp.name)
        self.assertEqual(utils.load_stored_key(), "k")

    def test_doctor_reports_configured_config(self):
        with open(self.config, "w", encoding="utf-8") as f:
            json.dump({
                "provider": {"reformboss": {
                    "settings": {"baseURL": "https://x/v1", "apiKey": "k"},
                    "models": {"deepseek-v4-pro": {}, "deepseek-v4-flash": {}},
                }},
                "model": "reformboss/deepseek-v4-pro",
            }, f)
        with mock.patch.object(setup.paths, "discover_config", return_value=self.config), \
                mock.patch("rb_tui.setup.shutil.which", return_value=None):
            out = io.StringIO()
            code = setup.doctor(settings={"apiKey": "k", "baseURL": "https://x/v1"},
                                out=out, env={}, home=self.tmp.name)
        self.assertEqual(code, 0, out.getvalue())

    def test_doctor_flags_stale_model(self):
        with open(self.config, "w", encoding="utf-8") as f:
            json.dump({
                "provider": {"reformboss": {
                    "settings": {"baseURL": "https://x/v1", "apiKey": "k"},
                    "models": {"gone": {}, "deepseek-v4-pro": {}},
                }},
                "model": "reformboss/gone",
            }, f)
        with mock.patch.object(setup.paths, "discover_config", return_value=self.config), \
                mock.patch("rb_tui.setup.shutil.which", return_value=None):
            out = io.StringIO()
            code = setup.doctor(settings={"apiKey": "k", "baseURL": "https://x/v1"},
                                out=out, env={}, home=self.tmp.name)
        self.assertEqual(code, 1)
        self.assertIn("gone", out.getvalue())


if __name__ == "__main__":
    unittest.main()