"""Тесты рендера интерактивного экрана и меню."""

import io
import unittest
from contextlib import redirect_stdout

from rb_tui import render


class RenderMenuTest(unittest.TestCase):
    def test_groups_keys_and_hint(self):
        out = io.StringIO()
        with redirect_stdout(out):
            render.render_menu([
                ("Каталог", "1", "добавить"),
                ("Инструменты", "c", "проверка конфига"),
            ])
        text = out.getvalue()
        self.assertIn("1 добавить", text)
        self.assertIn("c проверка конфига", text)
        self.assertIn("q - выход", text)
        # Группы не печатаются заголовками: меню должно быть в несколько строк.
        self.assertNotIn("Инструменты\n", text)


class RenderHomeTest(unittest.TestCase):
    def test_status_line(self):
        metrics = {"m": [{
            "ts": "2026-11-23T01:37:00+03:00", "status": "OK",
            "ttft": 1.0, "total_time": 1.0, "tokens": 3,
        }]}
        out = io.StringIO()
        with redirect_stdout(out):
            render.render_home(
                ["m"], ["m"], [], [], metrics, None, [], [],
                "https://x/v1", "1.2.3",
            )
        text = out.getvalue()
        self.assertIn("health:", text)
        self.assertIn("stable: 1", text)
        self.assertIn("проверок: 1", text)
        self.assertIn("rb-tui v1.2.3", text)


class ClockTest(unittest.TestCase):
    def test_iso_and_legacy(self):
        self.assertEqual(render._clock("2026-11-23T01:37:00+03:00"), "01:37")
        self.assertEqual(render._clock("2026-11-23 01:37"), "01:37")


class AgeTextTest(unittest.TestCase):
    def test_units(self):
        self.assertEqual(render._age_text(None), "")
        self.assertEqual(render._age_text(30), "30 с назад")
        self.assertEqual(render._age_text(120), "2 мин назад")
        self.assertEqual(render._age_text(7200), "2 ч назад")
        self.assertEqual(render._age_text(172800), "2 дн назад")


class ReportSourceTest(unittest.TestCase):
    def test_ide_source_and_key_not_needed(self):
        out = io.StringIO()
        with redirect_stdout(out):
            render.render_report(
                [], ["m"], [], [], False, "https://x/v1", None, [], [],
                source_meta={"source": "ide", "path": "/cache/models-cache.json",
                             "age_seconds": 90},
            )
        text = out.getvalue()
        self.assertIn("источник:", text)
        self.assertIn("ide", text)
        self.assertIn("/cache/models-cache.json", text)
        self.assertIn("1 мин назад", text)
        self.assertIn("не нужен (IDE-кеш)", text)

    def test_api_source_keeps_missing_key(self):
        out = io.StringIO()
        with redirect_stdout(out):
            render.render_report(
                [], ["m"], [], [], False, "https://x/v1", None, [], [],
                source_meta={"source": "api"},
            )
        text = out.getvalue()
        self.assertIn("источник: api", text)
        self.assertIn("НЕ НАЙДЕН", text)
