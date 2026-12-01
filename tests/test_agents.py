"""Тесты выгрузки каталога в конфиги других агентов."""

import json
import os
import tempfile
import unittest

from rb_tui import agents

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
