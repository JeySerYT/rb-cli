"""Тесты фонового агента без сети и без правки настоящего конфига."""

import os
import tempfile
import unittest
from unittest import mock

from rb_tui import agent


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
        agent.auto_sync.assert_not_called()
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


if __name__ == "__main__":
    unittest.main()
