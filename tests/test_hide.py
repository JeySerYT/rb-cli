"""Слабые модели: кого прятать, как спрашивать согласие и что уходит в конфиг."""
from rb_tui import cli, commands, config, interactive, metrics, settings, utils
from unittest import mock
import contextlib
import io
import json
import os
import sys
import tempfile
import unittest


CONFIG = """{
  "providers": {
    "other": {
      "models": {
        "wrong-model": { "name": "Wrong" }
      }
    },
    "reformboss": {
      "settings": { "baseURL": "https://api.reformboss.com/v1" },
      "models": {
        "alpha": { "name": "Alpha" }, // живой
        "beta": { "name": "Beta" },
        "gamma": { "name": "Gamma" },
        "delta": { "name": "Delta" },
      }
    }
  }
}
"""

CFG_MODELS = ["alpha", "beta", "gamma", "delta"]


def hist(*statuses):
    return [{"status": s, "ttft": 0.4, "total": 1.0, "tokens": 3}
            for s in statuses]


def sample_metrics():
    """alpha stable, beta dead, gamma unstable, delta без замеров."""
    return {
        "alpha": hist(*["OK"] * 10),
        "beta": hist(*["ERR"] * 10),
        "gamma": hist("OK", "ERR", "OK", "ERR", "OK", "ERR", "ERR", "OK"),
        "delta": [],
        "не-в-конфиге": hist(*["ERR"] * 10),
    }


class WeakModelsTest(unittest.TestCase):
    def test_dead_only_by_default(self):
        self.assertEqual(metrics.weak_models(sample_metrics(), CFG_MODELS),
                         [("beta", "dead")])

    def test_unstable_included_on_request(self):
        self.assertEqual(
            metrics.weak_models(sample_metrics(), CFG_MODELS,
                                include_unstable=True),
            [("beta", "dead"), ("gamma", "unstable")])

    def test_stable_and_unknown_are_never_touched(self):
        found = dict(metrics.weak_models(sample_metrics(), CFG_MODELS,
                                        include_unstable=True))
        self.assertNotIn("alpha", found)
        self.assertNotIn("delta", found)

    def test_only_config_models_are_candidates(self):
        found = dict(metrics.weak_models(sample_metrics(), CFG_MODELS,
                                        include_unstable=True))
        self.assertNotIn("не-в-конфиге", found)

    def test_without_list_uses_whole_history(self):
        found = dict(metrics.weak_models(sample_metrics(),
                                        include_unstable=True))
        self.assertIn("не-в-конфиге", found)

    def test_dead_come_first_then_alphabet(self):
        data = {"z": hist(*["ERR"] * 5), "a": hist(*["ERR"] * 5),
                "m": hist("OK", "ERR", "OK", "ERR"),
                "b": hist("OK", "ERR", "OK", "ERR")}
        self.assertEqual(
            [mid for mid, _ in metrics.weak_models(data, include_unstable=True)],
            ["a", "z", "b", "m"])

    def test_empty_history_and_empty_config(self):
        self.assertEqual(metrics.weak_models({}, CFG_MODELS), [])
        self.assertEqual(metrics.weak_models(sample_metrics(), []), [])


class HideTestBase(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.path = os.path.join(self.tmp.name, "opencode.json")
        with io.open(self.path, "w", encoding="utf-8") as f:
            f.write(CONFIG)
        for patcher in (
            mock.patch.object(utils, "CONFIG", self.path),
            mock.patch.object(config, "STATE",
                              os.path.join(self.tmp.name, "state.json")),
            mock.patch.object(settings, "PATH",
                              os.path.join(self.tmp.name, "settings.json")),
        ):
            patcher.start()
            self.addCleanup(patcher.stop)

    def read(self):
        with io.open(self.path, encoding="utf-8") as f:
            return f.read()

    def models(self):
        data = json.loads(utils.strip_jsonc(self.read()))
        return data["providers"]["reformboss"]["models"]

    def backups(self):
        prefix = utils.backup_prefix()
        return [f for f in os.listdir(self.tmp.name) if f.startswith(prefix)]

    def hide(self, models=None, **kwargs):
        out = io.StringIO()
        kwargs.setdefault("metrics", sample_metrics())
        with contextlib.redirect_stdout(out):
            result = commands.hide_weak_models(
                CFG_MODELS if models is None else models, **kwargs)
        return result, out.getvalue()


class HideWeakModelsTest(HideTestBase):
    def test_comments_out_weak_models_with_one_backup(self):
        (ok, hidden), out = self.hide(yes=True)
        self.assertTrue(ok, out)
        self.assertEqual(hidden, 2)
        self.assertEqual(list(self.models()), ["alpha", "delta"])
        self.assertEqual(len(self.backups()), 1)
        raw = self.read()
        self.assertIn('// "beta"', raw)
        self.assertIn('// "gamma"', raw)
        self.assertIn("спрятана по замерам с", raw)
        self.assertIn('"wrong-model"', raw)
        self.assertIn("// живой", raw)

    def test_dead_only_keeps_unstable(self):
        (ok, hidden), out = self.hide(yes=True, include_unstable=False)
        self.assertTrue(ok, out)
        self.assertEqual(hidden, 1)
        self.assertEqual(list(self.models()), ["alpha", "gamma", "delta"])
        self.assertIn('// "beta"', self.read())

    def test_dry_run_changes_nothing(self):
        before = self.read()
        (ok, hidden), out = self.hide(dry_run=True)
        self.assertTrue(ok, out)
        self.assertEqual(hidden, 0)
        self.assertEqual(self.read(), before)
        self.assertEqual(self.backups(), [])
        self.assertIn("beta", out)
        self.assertIn("--dry-run", out)

    def test_menu_answer_no_keeps_config(self):
        before = self.read()
        asked = []

        def ask(prompt):
            asked.append(prompt)
            return "n"

        (ok, hidden), out = self.hide(ask=ask)
        self.assertTrue(ok, out)
        self.assertEqual(hidden, 0)
        self.assertEqual(self.read(), before)
        self.assertEqual(len(asked), 1)
        self.assertIn("[y/N]", asked[0])
        self.assertIn("отменено", out)

    def test_menu_answer_yes_applies(self):
        (ok, hidden), _ = self.hide(ask=lambda _prompt: "д")
        self.assertTrue(ok)
        self.assertEqual(hidden, 2)
        self.assertEqual(list(self.models()), ["alpha", "delta"])

    def test_no_answer_in_menu_is_a_cancel(self):
        (ok, hidden), _ = self.hide(ask=lambda _prompt: None)
        self.assertTrue(ok)
        self.assertEqual(hidden, 0)
        self.assertEqual(list(self.models()), CFG_MODELS)

    def test_non_interactive_without_yes_is_a_failure(self):
        with mock.patch.object(sys, "stdin", io.StringIO()):
            (ok, hidden), out = self.hide()
        self.assertFalse(ok)
        self.assertEqual(hidden, 0)
        self.assertIn("--yes", out)
        self.assertEqual(list(self.models()), CFG_MODELS)
        self.assertEqual(self.backups(), [])

    def test_nothing_weak_is_a_success(self):
        weak_free = {"alpha": hist(*["OK"] * 5), "delta": []}
        (ok, hidden), out = self.hide(metrics=weak_free, yes=True)
        self.assertTrue(ok)
        self.assertEqual(hidden, 0)
        self.assertIn("прятать нечего", out)
        self.assertEqual(self.backups(), [])

    def test_second_run_has_nothing_to_hide(self):
        self.hide(yes=True)
        # меню и CLI перечитывают конфиг после правки: список снова актуальный
        _, _, current = config.load_config()
        (ok, hidden), out = self.hide(models=current, yes=True)
        self.assertTrue(ok)
        self.assertEqual(hidden, 0)
        self.assertIn("прятать нечего", out)
        # второй прогон не должен плодить бэкапы
        self.assertEqual(len(self.backups()), 1)

    def test_broken_edit_keeps_file(self):
        before = self.read()
        with mock.patch.object(config, "parse_ok", return_value=False):
            (ok, hidden), out = self.hide(yes=True)
        self.assertFalse(ok)
        self.assertEqual(hidden, 0)
        self.assertEqual(self.read(), before)
        self.assertIn("откат", out)


class HideCommandTest(HideTestBase):
    def setUp(self):
        super().setUp()
        for patcher in (
            mock.patch.object(cli.utils, "ensure_setup"),
            mock.patch.object(cli.crash, "install"),
            mock.patch.object(cli.debug, "install"),
            mock.patch.object(cli.commands, "notify_update_available"),
            mock.patch.object(commands, "load_metrics", sample_metrics),
            mock.patch.dict(os.environ, {"RB_TUI_TELEMETRY": "0"}),
        ):
            patcher.start()
            self.addCleanup(patcher.stop)

    def run_cli(self, *argv):
        out = io.StringIO()
        with mock.patch.object(sys, "argv", ["rb-tui", *argv]), \
                contextlib.redirect_stdout(out):
            cli.main()
        return out.getvalue()

    def test_yes_hides_without_questions(self):
        out = self.run_cli("config", "prune-unstable", "-y")
        self.assertIn("закомментировано 2", out)
        self.assertEqual(list(self.models()), ["alpha", "delta"])

    def test_dead_only_flag(self):
        out = self.run_cli("config", "prune-unstable", "--dead-only", "--yes")
        self.assertIn("закомментировано 1", out)
        self.assertEqual(list(self.models()), ["alpha", "gamma", "delta"])

    def test_dry_run_flag(self):
        out = self.run_cli("config", "prune-unstable", "--dry-run")
        self.assertIn("--dry-run", out)
        self.assertEqual(list(self.models()), CFG_MODELS)
        self.assertEqual(self.backups(), [])

    def test_no_models_in_config_is_an_error(self):
        with io.open(self.path, "w", encoding="utf-8") as f:
            f.write('{"providers": {"reformboss": {"models": {}}}}')
        with self.assertRaises(SystemExit) as caught, \
                contextlib.redirect_stdout(io.StringIO()):
            self.run_cli("config", "prune-unstable", "-y")
        self.assertEqual(caught.exception.code, 1)

    def test_refusal_exits_with_error(self):
        with mock.patch.object(sys, "stdin", io.StringIO()):
            with self.assertRaises(SystemExit) as caught:
                self.run_cli("config", "prune-unstable")
        self.assertEqual(caught.exception.code, 1)
        self.assertEqual(list(self.models()), CFG_MODELS)


class HideParserTest(unittest.TestCase):
    def parse(self, *argv):
        return cli._build_parser().parse_args(list(argv))

    def test_action_and_flags(self):
        args = self.parse("config", "prune-unstable", "--dead-only", "-y")
        self.assertTrue(args.prune_unstable)
        self.assertTrue(args.dead_only)
        self.assertTrue(args.yes)
        self.assertFalse(self.parse("config", "prune").prune_unstable)
        self.assertFalse(self.parse("config").dead_only)

    def test_flags_need_the_action(self):
        for argv in (("config", "check", "--dead-only"),
                     ("config", "prune", "--dead-only"),
                     ("config", "settings", "-y"),
                     ("config", "check", "--dry-run"),
                     ("config", "prune-unstable", "лишнее")):
            args = self.parse(*argv)
            with self.assertRaises(SystemExit), \
                    mock.patch("sys.stderr", io.StringIO()):
                cli._validate_args(cli._build_parser(), args)

    def test_usage_stays_short(self):
        text = cli._build_parser().format_help()
        self.assertLessEqual(len(text.splitlines()), 55)
        config_help = cli._build_parser()._subparsers._group_actions[0] \
            .choices["config"].format_help()
        self.assertIn("prune-unstable", config_help)
        self.assertIn("--dead-only", config_help)


class HideMenuTest(unittest.TestCase):
    def run_menu(self, answers, hidden=2):
        """Меню крутится на пустых кадрах: проверяем разбор кнопки h."""
        asked = []

        def ask(prompt):
            asked.append(prompt)
            return answers.pop(0) if answers else None

        calls = []

        def hide(cfg_models, metrics=None, ask=None):
            answer = ask("  закомментировать? [y/N]: ")
            calls.append((list(cfg_models), answer))
            return (True, hidden) if answer == "y" else (True, 0)

        out = io.StringIO()
        with contextlib.redirect_stdout(out), \
                mock.patch.object(interactive, "_ask", ask), \
                mock.patch.object(interactive, "hide_weak_models", hide), \
                mock.patch.object(interactive, "load_metrics", sample_metrics), \
                mock.patch.object(interactive, "load_config",
                                  lambda: ("", {}, ["alpha", "delta"])), \
                mock.patch.object(interactive, "render_compact",
                                  lambda *a, **k: ""), \
                mock.patch.object(interactive, "render_menu", lambda *a: ""), \
                mock.patch.object(interactive.console, "clear_screen"), \
                mock.patch.object(interactive.console, "write_frame"), \
                mock.patch.object(interactive.utils, "INTERACTIVE", False):
            interactive.run(base="https://gw/v1", key="k", live=CFG_MODELS,
                            new=[], gone=[], prev_date=None, appeared=[],
                            disappeared=[], cfg_models=list(CFG_MODELS),
                            probe_budget=1)
        return calls, asked, out.getvalue()

    def test_h_asks_and_applies(self):
        calls, asked, _ = self.run_menu(["h", "y", "q"])
        self.assertEqual(calls, [(CFG_MODELS, "y")])
        self.assertIn("закомментировать", asked[1])

    def test_h_cancel_does_not_reload_config(self):
        calls, _, _ = self.run_menu(["h", "n", "q"], hidden=0)
        self.assertEqual(calls, [(CFG_MODELS, "n")])

    def test_menu_lists_the_key(self):
        items = dict((key, label) for _group, key, label
                     in interactive._menu_items([], []))
        self.assertEqual(items["h"], "спрятать слабые")

    def test_log_choice_starts_with_fresh_lines(self):
        lines_seen = []

        def append_log(lines):
            lines_seen.append(list(lines))
            return True, "bak"

        answers = ["4", "q"]
        out = io.StringIO()
        with contextlib.redirect_stdout(out), \
                mock.patch.object(interactive, "_ask",
                                  lambda prompt: answers.pop(0) if answers else None), \
                mock.patch.object(interactive, "append_log", append_log), \
                mock.patch.object(interactive, "load_metrics", sample_metrics), \
                mock.patch.object(interactive, "load_config",
                                  lambda: ("", {}, ["alpha"])), \
                mock.patch.object(interactive, "render_compact",
                                  lambda *a, **k: ""), \
                mock.patch.object(interactive, "render_menu", lambda *a: ""), \
                mock.patch.object(interactive.console, "clear_screen"), \
                mock.patch.object(interactive.console, "write_frame"), \
                mock.patch.object(interactive.utils, "INTERACTIVE", False):
            interactive.run(base="https://gw/v1", key="k", live=CFG_MODELS,
                            new=["gamma"], gone=[], prev_date=None,
                            appeared=[], disappeared=[],
                            cfg_models=list(CFG_MODELS), probe_budget=1)
        self.assertEqual(len(lines_seen), 1)
        self.assertIn("появились в каталоге: gamma", lines_seen[0][0])


if __name__ == "__main__":
    unittest.main()