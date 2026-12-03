"""Тесты CLI: офлайн-экспорт каталога и поиск baseURL/ключа."""

import io
import json
import os
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from unittest import mock

from rb_tui import cli, utils


def write_catalog(path):
    payload = {
        "key": {
            "fetchedAt": 1,
            "models": [
                {"id": "claude-sonnet-5", "name": "Claude Sonnet 5", "provider": "anthropic"},
                {"id": "deepseek-v4.1-flash", "name": "DeepSeek V4.1 Flash", "provider": "deepseek"},
            ],
        },
    }
    with open(path, "w", encoding="utf-8") as f:
        json.dump(payload, f, ensure_ascii=False)


class BaseAndKeyTest(unittest.TestCase):
    def test_config_wins_env(self):
        env = {"REFORMBOSS_API_BASE_URL": "https://env/v1",
               "REFORMBOSS_API_KEY": "env-key"}
        with mock.patch.dict(os.environ, env, clear=False):
            base, key = cli._base_and_key(
                {"baseURL": "https://cfg/v1", "apiKey": "cfg-key"})
        self.assertEqual(base, "https://cfg/v1")
        self.assertEqual(key, "cfg-key")

    def test_env_fallback(self):
        env = {"REFORMBOSS_API_BASE_URL": "https://env/v1",
               "REFORMBOSS_API_KEY": "env-key"}
        with mock.patch.dict(os.environ, env, clear=False):
            base, key = cli._base_and_key({})
        self.assertEqual(base, "https://env/v1")
        self.assertEqual(key, "env-key")

    def test_default_base_without_key(self):
        with mock.patch.dict(os.environ, {}, clear=True), \
                mock.patch.object(utils, "load_stored_key", return_value=None):
            base, key = cli._base_and_key({})
        self.assertEqual(base, "https://api.reformboss.com/v1")
        self.assertIsNone(key)

    def test_stored_key_fallback(self):
        with mock.patch.dict(os.environ, {}, clear=True), \
                mock.patch.object(utils, "load_stored_key", return_value="stored"):
            _base, key = cli._base_and_key({})
        self.assertEqual(key, "stored")


class SubcommandTest(unittest.TestCase):
    def test_aliases_expand(self):
        self.assertEqual(cli._expand_subcommands(["sync"]), ["--sync"])
        self.assertEqual(
            cli._expand_subcommands(["schedule", "install"]),
            ["--schedule", "install"])
        self.assertEqual(
            cli._expand_subcommands(["daemon", "--every", "60"]),
            ["--daemon", "--every", "60"])

    def test_unknown_is_untouched(self):
        self.assertEqual(cli._expand_subcommands(["nope"]), ["nope"])


class ValidateArgsTest(unittest.TestCase):
    def parse(self, *argv):
        return cli._build_parser().parse_args(list(argv))

    def test_two_actions_conflict(self):
        args = self.parse("--sync", "--report")
        with self.assertRaises(SystemExit), \
                mock.patch("sys.stderr", io.StringIO()):
            cli._validate_args(cli._build_parser(), args)

    def test_every_requires_daemon_or_schedule(self):
        args = self.parse("--every", "60")
        with self.assertRaises(SystemExit), \
                mock.patch("sys.stderr", io.StringIO()):
            cli._validate_args(cli._build_parser(), args)

    def test_daemon_flags_are_valid(self):
        args = self.parse("--daemon", "--every", "60",
                          "--probe-budget", "1")
        cli._validate_args(cli._build_parser(), args)

    def test_schedule_install_accepts_probe_budget(self):
        args = self.parse("--schedule", "install", "--every", "300",
                          "--probe-budget", "1")
        cli._validate_args(cli._build_parser(), args)

    def test_probe_budget_requires_a_probe_action(self):
        args = self.parse("--probe-budget", "5")
        with self.assertRaises(SystemExit), \
                mock.patch("sys.stderr", io.StringIO()):
            cli._validate_args(cli._build_parser(), args)


class OptionalConfigTest(unittest.TestCase):
    def test_missing_config_is_empty(self):
        with tempfile.TemporaryDirectory() as tmp:
            missing = os.path.join(tmp, "opencode.jsonc")
            with mock.patch.object(utils, "CONFIG", missing):
                settings, models = cli._optional_config()
        self.assertEqual(settings, {})
        self.assertEqual(models, [])


class ExportCommandTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.cache = os.path.join(self.tmp.name, "models-cache.json")
        write_catalog(self.cache)
        self.config = os.path.join(self.tmp.name, "opencode.jsonc")
        self.patches = [
            mock.patch.object(utils, "CONFIG", self.config),
            mock.patch.object(cli.utils, "ensure_setup"),
            mock.patch.object(cli.crash, "install"),
            mock.patch.object(cli.commands, "notify_update_available"),
        ]
        for patch in self.patches:
            patch.start()
            self.addCleanup(patch.stop)
        self.env = mock.patch.dict(os.environ, {"RB_TUI_NO_PAUSE": "1"})
        self.env.start()
        self.addCleanup(self.env.stop)

    def run_cli(self, *argv):
        out = io.StringIO()
        with mock.patch.object(sys, "argv", ["rb-tui", *argv]), \
                redirect_stdout(out):
            cli.main()
        return out.getvalue()

    def test_export_opencode_uses_ide_cache(self):
        text = self.run_cli("--source", "ide", "--ide-cache", self.cache,
                            "--export-agent", "opencode")
        payload = json.loads(text)
        self.assertEqual(
            sorted(payload["providers"]["reformboss"]["models"]),
            ["claude-sonnet-5", "deepseek-v4.1-flash"],
        )

    def test_catalog_json(self):
        text = self.run_cli("--source", "ide", "--ide-cache", self.cache,
                            "--catalog-json")
        payload = json.loads(text)
        self.assertEqual(payload["source"], "ide")
        self.assertEqual(payload["count"], 2)

    def test_export_all_into_directory(self):
        out = os.path.join(self.tmp.name, "agents")
        self.run_cli("--source", "ide", "--ide-cache", self.cache,
                     "--export-agent", "all", "--export-path", out)
        names = sorted(os.listdir(out))
        self.assertIn("reformboss.opencode.json", names)
        self.assertIn("reformboss.codex.toml", names)
        self.assertIn("reformboss.cursor.txt", names)

    def test_missing_cache_exits(self):
        missing = os.path.join(self.tmp.name, "nope.json")
        with self.assertRaises(SystemExit) as ctx:
            self.run_cli("--source", "ide", "--ide-cache", missing,
                         "--catalog-json")
        self.assertEqual(ctx.exception.code, 1)


if __name__ == "__main__":
    unittest.main()
