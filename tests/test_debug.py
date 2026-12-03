"""Тесты папки отладки: JSONL, traceback, вычищение секретов."""

import json
import os
import tempfile
import unittest
from unittest import mock

from rb_tui import debug


class DebugLogTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = self.tmp.name
        self.patches = [
            mock.patch.object(debug, "DEBUG_DIR", os.path.join(self.root, "debug")),
            mock.patch.object(debug, "ERROR_LOG",
                              os.path.join(self.root, "debug", "errors.jsonl")),
            mock.patch.object(debug, "EVENT_LOG",
                              os.path.join(self.root, "debug", "events.jsonl")),
            mock.patch.object(debug, "TRACE_DIR",
                              os.path.join(self.root, "debug", "tracebacks")),
            mock.patch.dict(os.environ, {"RB_TUI_DEBUG": "1"}),
        ]
        for patcher in self.patches:
            patcher.start()
            self.addCleanup(patcher.stop)

    def read(self, path):
        with open(path, encoding="utf-8") as f:
            return [json.loads(line) for line in f]

    def test_event_is_written(self):
        debug.event("agent", "цикл", models=2)
        items = self.read(debug.EVENT_LOG)
        self.assertEqual(items[0]["area"], "agent")
        self.assertEqual(items[0]["message"], "цикл")
        self.assertEqual(items[0]["models"], "2")

    def test_error_writes_traceback_file(self):
        try:
            raise ValueError("boom")
        except ValueError as exc:
            payload = debug.error("probe", "упало", exc=exc)
        self.assertIn("trace_file", payload)
        self.assertTrue(os.path.isfile(payload["trace_file"]))
        with open(payload["trace_file"], encoding="utf-8") as f:
            self.assertIn("ValueError: boom", f.read())

    def test_secrets_are_redacted(self):
        debug.error("http", "api_key=sk-secret123456 bearer abcdefghijklmnop")
        text = json.dumps(self.read(debug.ERROR_LOG)[0], ensure_ascii=False)
        self.assertNotIn("sk-secret123456", text)
        self.assertNotIn("abcdefghijklmnop", text)

    def test_tail_returns_lines(self):
        debug.event("agent", "первое")
        debug.error("probe", "второе")
        lines = debug.tail(5)
        self.assertTrue(any("первое" in line for line in lines))
        self.assertTrue(any("второе" in line for line in lines))

    def test_clean_strips_ansi(self):
        self.assertEqual(debug.clean("\x1b[31mошибка\x1b[0m"), "ошибка")

    def test_clear_removes_files(self):
        debug.event("agent", "цикл")
        self.assertTrue(os.path.isfile(debug.EVENT_LOG))
        removed = debug.clear()
        self.assertGreaterEqual(removed, 1)
        self.assertFalse(os.path.isfile(debug.EVENT_LOG))


class DebugEnabledTest(unittest.TestCase):
    def test_disabled_in_unittest(self):
        with mock.patch.dict(os.environ, {}, clear=False):
            os.environ.pop("RB_TUI_DEBUG", None)
            os.environ.pop("RB_TUI_NO_DEBUG", None)
            self.assertFalse(debug._enabled())

    def test_forced_on(self):
        with mock.patch.dict(os.environ, {"RB_TUI_DEBUG": "1"}):
            self.assertTrue(debug._enabled())

    def test_forced_off(self):
        with mock.patch.dict(os.environ, {"RB_TUI_NO_DEBUG": "1"}):
            self.assertFalse(debug._enabled())


if __name__ == "__main__":
    unittest.main()
