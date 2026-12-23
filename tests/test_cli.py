from contextlib import redirect_stdout
from rb_tui import agent
from rb_tui import cli, utils
from rb_tui import schedule
from rb_tui import settings, telemetry
from rb_tui import setup, utils
from rb_tui import uninstall, utils
from unittest import mock
import argparse
import io
import json
import os
import rb_tui
import re
import sys
import tempfile
import unittest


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
    """Команды вместо стены флагов: разбор, алиасы, объём справки."""

    def parse(self, *argv):
        return cli._build_parser().parse_args(cli._expand_subcommands(list(argv)))

    def test_legacy_verbs_still_work(self):
        self.assertTrue(self.parse("sync").sync)
        self.assertTrue(self.parse("report").report)
        self.assertEqual(self.parse("schedule", "install").schedule, "install")
        args = self.parse("daemon", "--every", "60")
        self.assertTrue(args.daemon)
        self.assertEqual(args.every, 60)
        self.assertEqual(self.parse("top", "5").top, 5)
        self.assertTrue(self.parse("config-check").config_check)
        self.assertTrue(self.parse("watch").watch)

    def test_commands_reach_the_same_attributes(self):
        self.assertTrue(self.parse("sync").sync)
        self.assertEqual(self.parse("probe", "gpt-5").probe_model, "gpt-5")
        args = self.parse("stats", "top", "5", "--sort", "tps")
        self.assertEqual((args.top, args.sort), (5, "tps"))
        args = self.parse("agent", "install", "--every", "600")
        self.assertEqual((args.schedule, args.every), ("install", 600))
        args = self.parse("config", "settings", "backups_keep=5")
        self.assertEqual(args.settings, ["backups_keep=5"])
        args = self.parse("bench", "a", "b")
        self.assertEqual(args.compare, ["a", "b"])
        self.assertTrue(self.parse("update", "--check").update_check)
        self.assertTrue(self.parse("serve", "stop").serve)
        self.assertEqual(self.parse("serve", "stop").serve_action, "stop")
        self.assertEqual(self.parse("serve", "status").serve_action, "status")
        self.assertEqual(self.parse("agent", "log").agent_log, 20)
        self.assertEqual(self.parse("agent", "log", "5").agent_log, 5)
        self.assertEqual(self.parse("agent", "log", "--lines", "7").agent_log, 7)
        self.assertEqual(self.parse("debug").debug_log, 40)
        self.assertTrue(self.parse("debug", "--clear").debug_clear)
        self.assertEqual(self.parse("debug", "10").debug_log, 10)
        self.assertTrue(self.parse("version").version)

    def test_flags_work_on_both_sides_of_the_command(self):
        self.assertEqual(self.parse("--base-url", "X", "serve").base_url, "X")
        self.assertEqual(self.parse("serve", "--base-url", "Y").base_url, "Y")
        self.assertEqual(self.parse("stats", "--source", "api").source, "api")

    def test_export_alone_is_not_a_summary(self):
        args = self.parse("stats", "--json", "m.json")
        self.assertEqual(args.json, "m.json")
        self.assertFalse(args.stats)

    def test_parser_shape_survives_python_versions(self):
        """Две ловушки argparse, о которые спотыкался разбор.

        Позиционные аргументы с default=SUPPRESS: до 3.13 «==SUPPRESS==»
        доезжает до type()/choices, и `rb-tui debug` падает. А usage без
        явной строки считается по приватному _format_actions_usage, которого
        в 3.14 уже нет.
        """
        stack = [cli._build_parser()]
        seen = 0
        while stack:
            parser = stack.pop()
            usage = parser.format_usage()
            for action in parser._actions:
                if not action.option_strings:
                    self.assertNotEqual(action.default, argparse.SUPPRESS,
                                        f"{parser.prog}: позиционный {action.dest}")
                if isinstance(action, argparse._SubParsersAction):
                    stack.extend(action.choices.values())
            if parser.usage is None:
                self.fail(f"{parser.prog}: usage не задан явно")
            self.assertNotIn("[", parser.prog, f"prog собран из usage: {usage}")
            for flag, action in parser._option_string_actions.items():
                if action.help is argparse.SUPPRESS:
                    self.assertNotIn(flag, usage, parser.prog)
                    seen += 1
        self.assertGreater(seen, 40)

    def test_help_lists_commands_not_flags(self):
        text = cli._build_parser().format_help()
        for name in ("sync", "serve", "agent", "config", "stats"):
            self.assertIn(name, text)
        # Плоские флаги спрятаны: иначе справка снова на два экрана.
        # (В эпилоге они названы словами - это подсказка, а не опция.)
        self.assertNotIn("--probe-model MODEL", text)
        self.assertNotIn("--serve-port SERVE_PORT", text)
        self.assertNotIn("[--sync]", text)
        self.assertLessEqual(len(text.splitlines()), 55)

    def test_telemetry_commands_and_flag(self):
        self.assertTrue(self.parse("config", "telemetry-dump").telemetry_dump)
        self.assertTrue(self.parse("config", "telemetry-send").telemetry_send)
        self.assertTrue(self.parse("--no-telemetry", "sync").no_telemetry)
        self.assertTrue(self.parse("sync", "--no-telemetry").no_telemetry)
        self.assertFalse(self.parse("sync").no_telemetry)

    def test_unknown_command_fails(self):
        with self.assertRaises(SystemExit), \
                mock.patch("sys.stderr", io.StringIO()):
            cli._build_parser().parse_args(["nope"])

    def test_unknown_is_untouched(self):
        self.assertEqual(cli._expand_subcommands(["nope"]), ["nope"])


class ValidateArgsTest(unittest.TestCase):
    def parse(self, *argv):
        return cli._build_parser().parse_args(list(argv))

    def test_telemetry_action_rejects_other_options(self):
        for argv in (("config", "telemetry-dump", "--backups", "3"),
                     ("config", "telemetry-send", "лишнее"),
                     ("config", "telemetry-dump", "--model", "gpt-5")):
            args = self.parse(*argv)
            with self.assertRaises(SystemExit), \
                    mock.patch("sys.stderr", io.StringIO()):
                cli._validate_args(cli._build_parser(), args)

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

    def test_command_scoped_conflicts(self):
        def check(*argv):
            args = self.parse(*argv)
            with self.assertRaises(SystemExit), \
                    mock.patch("sys.stderr", io.StringIO()):
                cli._validate_args(cli._build_parser(), args)

        check("stats", "top", "abc")
        check("stats", "search")
        check("stats", "history")
        check("stats", "filter")
        check("stats", "--sort", "tps")
        check("agent", "--lines", "5")
        check("agent", "status", "5")
        check("agent", "status", "--every", "60")
        check("config", "--backups", "7")
        check("config", "tag", "only-model")
        check("bench", "a", "b", "--speed")
        check("debug", "10", "--clear")

    def test_prune_both_kinds_is_one_action(self):
        args = self.parse("config", "prune")
        self.assertEqual((args.prune_backups, args.prune_metrics), (30, 90))
        cli._validate_args(cli._build_parser(), args)

    def test_config_prune_split(self):
        args = self.parse("config", "prune", "--backups", "7")
        self.assertEqual((args.prune_backups, args.prune_metrics), (7, None))
        cli._validate_args(cli._build_parser(), args)


class TelemetryCommandTest(unittest.TestCase):
    """config telemetry-dump/send: очередь видна и отправляется по адресу."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        for patcher in (
            mock.patch.object(telemetry, "PATH",
                              os.path.join(self.tmp.name, "telemetry.jsonl")),
            mock.patch.object(telemetry, "ID_PATH",
                              os.path.join(self.tmp.name, "install-id")),
            mock.patch.object(telemetry, "NOTICE_PATH",
                              os.path.join(self.tmp.name, "notice")),
            mock.patch.object(settings, "PATH",
                              os.path.join(self.tmp.name, "settings.json")),
            mock.patch.object(cli.utils, "ensure_setup"),
            mock.patch.object(cli.crash, "install"),
            mock.patch.object(cli.debug, "install"),
            mock.patch.object(cli.commands, "notify_update_available"),
            # CI глушит телеметрию окружением: команды проверять надо при сборе.
            mock.patch.dict(os.environ, {"RB_TUI_TELEMETRY": "",
                                        "RB_TUI_TELEMETRY_SILENT": ""}),
        ):
            patcher.start()
            self.addCleanup(patcher.stop)

    def run_cli(self, *argv):
        out = io.StringIO()
        with mock.patch.object(sys, "argv", ["rb-tui", *argv]), \
                redirect_stdout(out):
            cli.main()
        return out.getvalue()

    def test_dump_shows_queue_and_off_switch(self):
        telemetry.record("cli", command="sync")
        text = self.run_cli("config", "telemetry-dump")
        # сам запуск dump тоже событие: их два, а не одно
        self.assertIn("событий в очереди: 2", text)
        self.assertIn("command=sync", text)
        self.assertIn("telemetry_enabled=false", text)
        self.assertIn("адрес отправки: не задан", text)

    def test_send_without_endpoint_is_not_an_error(self):
        telemetry.record("cli", command="sync")
        text = self.run_cli("config", "telemetry-send")
        self.assertIn("адрес отправки не задан", text)
        self.assertEqual(telemetry.pending(), 2)

    def test_settings_switch_stops_collection(self):
        self.run_cli("config", "settings", "telemetry_enabled=false")
        self.assertFalse(telemetry.enabled())
        before = telemetry.pending()
        self.run_cli("version")
        self.assertEqual(telemetry.pending(), before)

    def test_no_telemetry_flag_skips_this_run(self):
        before = telemetry.pending()
        self.run_cli("--no-telemetry", "version")
        self.assertEqual(telemetry.pending(), before)
        self.run_cli("version")
        self.assertEqual(telemetry.pending(), before + 1)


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
            mock.patch.object(telemetry, "PATH",
                              os.path.join(self.tmp.name, "telemetry.jsonl")),
            mock.patch.object(telemetry, "ID_PATH",
                              os.path.join(self.tmp.name, "install-id")),
            mock.patch.object(telemetry, "NOTICE_PATH",
                              os.path.join(self.tmp.name, "notice")),
            mock.patch.object(settings, "PATH",
                              os.path.join(self.tmp.name, "settings.json")),
        ]
        for patch in self.patches:
            patch.start()
            self.addCleanup(patch.stop)
        self.env = mock.patch.dict(os.environ, {
            "RB_TUI_NO_PAUSE": "1", "RB_TUI_TELEMETRY": "",
            "RB_TUI_TELEMETRY_SILENT": ""})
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

    def test_api_key_requires_export_path(self):
        with self.assertRaises(SystemExit) as ctx:
            self.run_cli("--source", "ide", "--ide-cache", self.cache,
                         "--export-agent", "opencode", "--api-key", "sk-test")
        self.assertEqual(ctx.exception.code, 1)

    def test_api_key_goes_to_file_not_stdout(self):
        out = os.path.join(self.tmp.name, "agent.json")
        text = self.run_cli("--source", "ide", "--ide-cache", self.cache,
                            "--export-agent", "opencode",
                            "--api-key", "sk-test", "--export-path", out)
        self.assertNotIn("sk-test", text)
        self.assertIn(out, text)
        with io.open(out, encoding="utf-8") as f:
            self.assertIn("sk-test", f.read())

    def test_missing_cache_exits(self):
        missing = os.path.join(self.tmp.name, "nope.json")
        with self.assertRaises(SystemExit) as ctx:
            self.run_cli("--source", "ide", "--ide-cache", missing,
                         "--catalog-json")
        self.assertEqual(ctx.exception.code, 1)


if __name__ == "__main__":
    unittest.main()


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
    def test_new_config_gets_v2_provider(self):
        out, primary = setup.merge_provider("{}", "https://x/v1", "k", DETAILS)
        data = _json(out)
        self.assertEqual(primary, "deepseek-v4-flash")
        prov = data["providers"]["reformboss"]
        self.assertEqual(
            sorted(prov["models"]),
            ["deepseek-v4-flash", "deepseek-v4-pro"],
        )
        self.assertEqual(prov["settings"]["apiKey"], "k")
        self.assertEqual(prov["package"], setup.OPENCODE_PACKAGE)
        self.assertEqual(prov["name"], "ReformBoss")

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

    def test_foreign_provider_ref_is_kept(self):
        raw = json.dumps({"provider": {}, "model": "other/some-model"})
        out, _primary = setup.merge_provider(raw, "https://x/v1", "k", DETAILS)
        self.assertEqual(_json(out)["model"], "other/some-model")

    def test_existing_v2_provider_gains_package(self):
        raw = json.dumps({"providers": {"reformboss": {"models": {}}}})
        out, _primary = setup.merge_provider(raw, "https://x/v1", "k", DETAILS)
        prov = _json(out)["providers"]["reformboss"]
        self.assertEqual(prov["package"], setup.OPENCODE_PACKAGE)
        self.assertEqual(prov["name"], "ReformBoss")

    def test_existing_legacy_provider_stays_legacy(self):
        raw = json.dumps({"provider": {"reformboss": {"models": {}}}})
        out, _primary = setup.merge_provider(raw, "https://x/v1", "k", DETAILS)
        prov = _json(out)["provider"]["reformboss"]
        self.assertNotIn("package", prov)
        self.assertNotIn("providers", _json(out))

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
        self.assertEqual(data["model"], "reformboss/deepseek-v4-flash")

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

    def test_run_empty_catalog_fails(self):
        with mock.patch.object(setup.catalog, "fetch",
                               return_value=([], {}, None, {"source": "api"}, [])):
            out = io.StringIO()
            lines, code = setup.run(key="k", agents=["opencode"], out=out,
                                    env={}, home=self.tmp.name)
        self.assertEqual(code, 1)
        self.assertIn("каталог пуст", "\n".join(lines))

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

    def test_doctor_catalog_error_does_not_crash(self):
        with open(self.config, "w", encoding="utf-8") as f:
            json.dump({
                "provider": {"reformboss": {
                    "settings": {"baseURL": "https://x/v1", "apiKey": "k"},
                    "models": {"deepseek-v4-pro": {}},
                }},
                "model": "reformboss/deepseek-v4-pro",
            }, f)
        with mock.patch.object(setup.paths, "discover_config", return_value=self.config), \
                mock.patch("rb_tui.setup.shutil.which", return_value=None), \
                mock.patch.object(setup.catalog, "fetch",
                                  return_value=(None, None, "HTTP 403",
                                                None, None)):
            out = io.StringIO()
            code = setup.doctor(settings={"apiKey": "k", "baseURL": "https://x/v1"},
                                out=out, env={}, home=self.tmp.name)
        self.assertEqual(code, 1)
        self.assertIn("HTTP 403", out.getvalue())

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


class CacheTargetsTest(unittest.TestCase):
    def test_skips_bin_and_temp(self):
        with tempfile.TemporaryDirectory() as tmp:
            for name in ("key.txt", "metrics.json", "bin", ".tmp-x"):
                path = os.path.join(tmp, name)
                if name == "bin":
                    os.makedirs(path)
                else:
                    with open(path, "w", encoding="utf-8") as f:
                        f.write("x")
            targets = uninstall.cache_targets(tmp)
        names = sorted(os.path.basename(p) for p in targets)
        self.assertEqual(names, ["key.txt", "metrics.json"])

    def test_missing_cache(self):
        self.assertEqual(uninstall.cache_targets(os.path.join(os.sep, "nope")), [])


class RestoreConfigTest(unittest.TestCase):
    def test_picks_newest_backup(self):
        with tempfile.TemporaryDirectory() as tmp:
            config = os.path.join(tmp, "opencode.json")
            with open(config, "w", encoding="utf-8") as f:
                f.write("current")
            for stamp, text in (("20260101-000000", "old"),
                                ("20260102-000000", "new")):
                with open(config + ".bak-" + stamp, "w", encoding="utf-8") as f:
                    f.write(text)
            ok, message = uninstall.restore_config(config)
            self.assertTrue(ok)
            self.assertIn("20260102-000000", message)
            with open(config, encoding="utf-8") as f:
                self.assertEqual(f.read(), "new")

    def test_no_backups(self):
        with tempfile.TemporaryDirectory() as tmp:
            ok, message = uninstall.restore_config(os.path.join(tmp, "opencode.json"))
        self.assertFalse(ok)
        self.assertIn("нет", message)

    def test_dry_run_keeps_file(self):
        with tempfile.TemporaryDirectory() as tmp:
            config = os.path.join(tmp, "opencode.json")
            with open(config, "w", encoding="utf-8") as f:
                f.write("current")
            with open(config + ".bak-1", "w", encoding="utf-8") as f:
                f.write("backup")
            ok, _message = uninstall.restore_config(config, dry_run=True)
            self.assertTrue(ok)
            with open(config, encoding="utf-8") as f:
                self.assertEqual(f.read(), "current")


class SelfPathTest(unittest.TestCase):
    def test_source_run_has_no_binary(self):
        with mock.patch.object(uninstall.sys, "frozen", False, create=True):
            self.assertIsNone(uninstall.self_path())

    def test_frozen_binary(self):
        with mock.patch.object(uninstall.sys, "frozen", True, create=True), \
                mock.patch.object(uninstall.sys, "executable",
                                  os.path.join(os.sep, "bin", "rb-tui.exe")):
            self.assertTrue(uninstall.self_path().endswith("rb-tui.exe"))


class RunTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.cache = os.path.join(self.tmp.name, "cache")
        os.makedirs(self.cache)
        for name in ("key.txt", "metrics.json"):
            with open(os.path.join(self.cache, name), "w", encoding="utf-8") as f:
                f.write("x")
        self.config = os.path.join(self.tmp.name, "opencode.json")
        with open(self.config, "w", encoding="utf-8") as f:
            f.write("cfg")
        patches = [
            mock.patch.object(utils, "CACHE", self.cache),
            mock.patch.object(utils, "CONFIG", self.config),
            mock.patch.object(uninstall, "self_path", return_value=None),
        ]
        for patch in patches:
            patch.start()
            self.addCleanup(patch.stop)

    def test_dry_run_deletes_nothing(self):
        out = io.StringIO()
        _lines, code = uninstall.run(dry_run=True, yes=True, out=out)
        self.assertEqual(code, 0)
        self.assertTrue(os.path.isfile(os.path.join(self.cache, "key.txt")))
        self.assertIn("ничего не удалено", out.getvalue())

    def test_removes_cache(self):
        out = io.StringIO()
        _lines, code = uninstall.run(yes=True, out=out)
        self.assertEqual(code, 0)
        self.assertEqual(os.listdir(self.cache), [])
        self.assertTrue(os.path.isfile(self.config))

    def test_keep_cache(self):
        _lines, _code = uninstall.run(yes=True, keep_cache=True, out=io.StringIO())
        self.assertTrue(os.path.isfile(os.path.join(self.cache, "key.txt")))

    def test_restore_config(self):
        with open(self.config + ".bak-1", "w", encoding="utf-8") as f:
            f.write("before-setup")
        _lines, _code = uninstall.run(restore=True, yes=True, out=io.StringIO())
        with open(self.config, encoding="utf-8") as f:
            self.assertEqual(f.read(), "before-setup")

    def test_without_yes_in_pipe_cancels(self):
        out = io.StringIO()
        with mock.patch.object(uninstall.sys.stdin, "isatty", return_value=False):
            _lines, code = uninstall.run(out=out)
        self.assertEqual(code, 0)
        self.assertTrue(os.path.isfile(os.path.join(self.cache, "key.txt")))
        self.assertIn("ничего не удалено", out.getvalue())


if __name__ == "__main__":
    unittest.main()


class AgentCommandTest(unittest.TestCase):
    def test_frozen_build_uses_its_own_binary(self):
        with mock.patch.object(schedule.sys, "frozen", True, create=True), \
                mock.patch.object(schedule.sys, "executable", r"C:\x\rb-tui.exe"):
            cmd = schedule.agent_command(300, 1)
        self.assertEqual(cmd[0], r"C:\x\rb-tui.exe")
        self.assertEqual(cmd[1:], ["agent", "run", "--every", "300",
                                   "--probe-budget", "1"])

    def test_python_fallback_runs_module(self):
        with mock.patch.object(schedule, "installed_binary", return_value=None), \
                mock.patch.object(schedule.shutil, "which", return_value=None), \
                mock.patch.object(schedule.sys, "frozen", False, create=True):
            cmd = schedule.agent_command(600, 2)
        self.assertEqual(cmd[1:3], ["-m", "rb_tui"])
        self.assertEqual(cmd[3:], ["agent", "run", "--every", "600",
                                   "--probe-budget", "2"])

    def test_installed_binary_is_preferred_over_interpreter(self):
        with mock.patch.object(
                schedule, "installed_binary",
                return_value=r"C:\Users\me\AppData\Local\rb-tui\bin\rb-tui.exe"), \
                mock.patch.object(schedule.sys, "frozen", False, create=True):
            cmd = schedule.agent_command(300, 1)
        self.assertEqual(cmd[0], r"C:\Users\me\AppData\Local\rb-tui\bin\rb-tui.exe")
        self.assertEqual(cmd[1:], ["agent", "run", "--every", "300",
                                   "--probe-budget", "1"])

    def test_human_every(self):
        self.assertEqual(schedule.human_every(300), "5 мин")
        self.assertEqual(schedule.human_every(7200), "2 ч")
        self.assertEqual(schedule.human_every(45), "45 с")


class WindowsTaskTest(unittest.TestCase):
    def test_run_value_quotes_paths(self):
        value = schedule.windows_run_value(
            [r"C:\Program Files\rb-tui.exe", "agent", "run"])
        self.assertIn('"C:\\Program Files\\rb-tui.exe"', value)
        self.assertIn("agent run", value)

    def test_launcher_hides_window_and_escapes_quotes(self):
        text = schedule.windows_launcher_text(
            [r"C:\Program Files\rb-tui.exe", "agent", "run"])
        self.assertIn("sh.Run", text)
        self.assertIn(", 0, False", text)
        self.assertIn('""C:\\Program Files\\rb-tui.exe""', text)

    def test_install_writes_run_key(self):
        with mock.patch.object(schedule, "_write"), \
                mock.patch.object(schedule, "_registry_set") as set_value, \
                mock.patch.object(schedule, "_start_now", return_value=True):
            ok, msg = schedule.install(system="win32")
        self.assertTrue(ok)
        set_value.assert_called_once()
        self.assertIn("wscript.exe", set_value.call_args.args[0])
        self.assertIn("5 мин", msg)

    def test_install_reports_registry_failure(self):
        with mock.patch.object(schedule, "_write"), \
                mock.patch.object(schedule, "_registry_set",
                                  side_effect=OSError("denied")):
            ok, msg = schedule.install(system="win32")
        self.assertFalse(ok)
        self.assertIn("denied", msg)

    def test_status_reads_run_key(self):
        with mock.patch.object(schedule, "_registry_get",
                               return_value="wscript.exe agent.vbs"):
            ok, msg = schedule.status(system="win32")
        self.assertTrue(ok)
        self.assertIn("wscript.exe", msg)

    def test_status_shows_stale_agent_log(self):
        with tempfile.TemporaryDirectory() as tmp:
            log = os.path.join(tmp, "agent.log")
            with open(log, "w", encoding="utf-8") as f:
                f.write("старый цикл\n")
            os.utime(log, (1000000000, 1000000000))
            with mock.patch.object(schedule, "AGENT_LOG", log), \
                    mock.patch.object(schedule, "_registry_get",
                                      return_value="wscript.exe agent.vbs"):
                ok, msg = schedule.status(system="win32")
        self.assertTrue(ok)
        self.assertIn("молчит", msg)

    def test_uninstall_removes_run_key(self):
        with mock.patch.object(schedule, "_registry_delete", return_value=True), \
                mock.patch.object(schedule.os, "remove"), \
                mock.patch.object(schedule, "_stop_windows_agent") as stop:
            ok, msg = schedule.uninstall(system="win32")
        self.assertTrue(ok)
        self.assertIn("удалён", msg)
        stop.assert_called_once()

    def test_stop_windows_agent_kills_only_other_pids(self):
        with mock.patch.object(schedule.shutil, "which",
                               return_value="powershell"), \
                mock.patch.object(schedule, "_run",
                                  return_value=(True, "101\n202\nabc\n")) as run, \
                mock.patch.object(schedule.subprocess, "run") as kill, \
                mock.patch.object(schedule.os, "getpid", return_value=202):
            schedule._stop_windows_agent()
        run.assert_called_once()
        kill.assert_called_once()
        self.assertEqual(kill.call_args.args[0],
                         ["taskkill", "/f", "/pid", "101"])


class SystemdTest(unittest.TestCase):
    def test_service_runs_agent(self):
        text = schedule.systemd_service_text(
            ["/usr/bin/rb-tui", "agent", "run", "--every", "300"])
        self.assertIn("Type=simple", text)
        self.assertIn("ExecStart=/usr/bin/rb-tui agent run --every 300", text)
        self.assertIn("Restart=on-failure", text)

    def test_service_quotes_paths_with_spaces(self):
        text = schedule.systemd_service_text(
            ["/opt/my tools/rb-tui", "--daemon"])
        self.assertIn("'/opt/my tools/rb-tui'", text)

    def test_install_enables_service(self):
        with mock.patch.object(schedule, "_write"), \
                mock.patch.object(schedule.shutil, "which",
                                  return_value="/bin/systemctl"), \
                mock.patch.object(schedule, "_run", return_value=(True, "")) as run:
            ok, msg = schedule.install(system="linux")
        self.assertTrue(ok)
        self.assertIn("systemd", msg)
        self.assertTrue(any("enable" in call.args[0]
                            for call in run.call_args_list))


class LaunchdTest(unittest.TestCase):
    def test_plist_runs_at_load_and_keeps_alive(self):
        text = schedule.launchd_plist_text(
            ["/usr/local/bin/rb-tui", "agent", "run", "--every", "300"])
        self.assertIn("<key>RunAtLoad</key><true/>", text)
        self.assertIn("<key>KeepAlive</key><true/>", text)
        self.assertIn("<string>agent</string>", text)

    def test_plist_escapes_arguments(self):
        text = schedule.launchd_plist_text(["/tmp/a&b"])
        self.assertIn("/tmp/a&amp;b", text)
        self.assertNotIn("/tmp/a&b", text)


if __name__ == "__main__":
    unittest.main()


class OneCycleTest(unittest.TestCase):
    def setUp(self):
        self.fetch = mock.Mock(return_value=(
            ["a", "b"], {}, None,
            {"source": "ide", "age_seconds": 10}, [],
        ))
        self.patchers = [
            mock.patch.object(agent, "auto_sync", return_value=True),
            mock.patch.object(agent, "run_probe_cycle",
                              return_value=([], False)),
            mock.patch.object(agent, "log_line"),
        ]
        for patcher in self.patchers:
            patcher.start()
            self.addCleanup(patcher.stop)

    def test_catalog_without_changes(self):
        summary, results = agent.one_cycle(
            "https://x/v1", None, ["a", "b"], fetch=self.fetch)
        self.assertIn("каталог=2", summary)
        # auto_sync вызывается и без изменений: внутри него периодическая
        # очистка бэкапов, иначе агент на спокойном каталоге не убирает ничего.
        agent.auto_sync.assert_called_once()
        call_new, call_gone = agent.auto_sync.call_args[0][:2]
        self.assertEqual(call_new, [])
        self.assertEqual(call_gone, [])
        self.assertIsNone(results)

    def test_new_models_are_synced(self):
        summary, _ = agent.one_cycle(
            "https://x/v1", None, ["a"], fetch=self.fetch)
        agent.auto_sync.assert_called_once()
        self.assertIn("новых=1", summary)

    def test_failed_edit_stops_the_cycle(self):
        agent.auto_sync.return_value = False
        summary, results = agent.one_cycle(
            "https://x/v1", "key", ["a"], fetch=self.fetch)
        self.assertIn("ошибка правки", summary)
        self.assertIsNone(results)
        agent.run_probe_cycle.assert_not_called()

    def test_probe_runs_with_key(self):
        summary, _ = agent.one_cycle(
            "https://x/v1", "key", ["a", "b"], probe=1, fetch=self.fetch)
        self.assertIn("проба", summary)
        agent.run_probe_cycle.assert_called_once()


class LogLineTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.log = os.path.join(self.tmp.name, "agent.log")
        patcher = mock.patch.object(agent, "AGENT_LOG", self.log)
        patcher.start()
        self.addCleanup(patcher.stop)
        patcher = mock.patch.object(agent.debug, "event")
        patcher.start()
        self.addCleanup(patcher.stop)

    def test_ansi_and_secrets_are_stripped(self):
        agent.log_line("\x1b[31m⛔ предел\x1b[0m api_key=sk-secret123456")
        with open(self.log, encoding="utf-8") as f:
            text = f.read()
        self.assertIn("⛔ предел", text)
        self.assertNotIn("\x1b", text)
        self.assertNotIn("sk-secret123456", text)

    def test_one_line_per_call(self):
        agent.log_line("первое")
        agent.log_line("второе")
        with open(self.log, encoding="utf-8") as f:
            lines = f.read().splitlines()
        self.assertEqual(len(lines), 2)


class ProbeSummaryTest(unittest.TestCase):
    def test_empty(self):
        self.assertIsNone(agent._probe_summary([]))

    def test_ok_and_error(self):
        results = [
            ("a", "OK", 0.5, 0.7, 1.2, 10, "", ""),
            ("b", "ERR", None, None, 0.1, 0, "", "no_channel_for_model"),
        ]
        text = agent._probe_summary(results)
        self.assertIn("проба 1/2", text)
        self.assertIn("a=OK", text)
        self.assertIn("b=ERR", text)
        self.assertIn("no_channel_for_model", text)

    def test_probe_summary_says_no_reasoning(self):
        from rb_tui import probe
        results = [("m", "NO", None, None, 1.2, 0, "",
                    probe.REASONING_ONLY_MSG)]
        text = agent._probe_summary(results)
        self.assertIn("m=NO", text)
        self.assertIn("только reasoning", text)

    def test_weird_notes_marks_status_contradiction(self):
        from rb_tui import status_page
        report = status_page.StatusReport(
            ok=True,
            models={"m": status_page.ModelStatus(
                model="m", state="up", uptime=99.0)},
        )
        results = [("m", "ERR", 0.1, None, 0.1, 0, "",
                    "upstream_model_unavailable")]
        notes = agent.weird_notes(results, report)
        self.assertEqual(len(notes), 1)
        self.assertIn("upstream_model_unavailable", notes[0])
        self.assertIn("статус пишет, что жива", notes[0])

    def test_weird_notes_skips_ordinary_errors(self):
        results = [("m", "ERR", 0.1, None, 0.1, 0, "",
                    "no_channel_for_model")]
        self.assertEqual(agent.weird_notes(results, None), [])


if __name__ == "__main__":
    unittest.main()


class PrettyVersionTest(unittest.TestCase):
    def test_pep440_to_readable(self):
        self.assertEqual(rb_tui._pretty_version("0.2.0b2"), "0.2.0-beta.2")
        self.assertEqual(rb_tui._pretty_version("1.4.2rc1"), "1.4.2-rc.1")
        self.assertEqual(rb_tui._pretty_version("3.13.0a3"), "3.13.0-alpha.3")

    def test_already_readable_is_unchanged(self):
        self.assertEqual(rb_tui._pretty_version("0.2.0-beta.2"), "0.2.0-beta.2")

    def test_release_is_unchanged(self):
        self.assertEqual(rb_tui._pretty_version("1.2.3"), "1.2.3")

    def test_empty_is_safe(self):
        self.assertEqual(rb_tui._pretty_version(None), None)


class VersionFileTest(unittest.TestCase):
    def test_version_is_not_unknown(self):
        self.assertNotEqual(rb_tui.__version__, "0.0.0-unknown")

    def test_version_looks_like_semver(self):
        self.assertRegex(rb_tui.__version__, r"^\d+\.\d+\.\d+")

    def test_version_file_is_single_line(self):
        root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
        with open(os.path.join(root, "VERSION"), encoding="utf-8") as f:
            value = f.read().strip()
        self.assertTrue(value)
        self.assertNotIn("\n", value)
        self.assertTrue(re.match(r"^\d+\.\d+\.\d+", value))


if __name__ == "__main__":
    unittest.main()
