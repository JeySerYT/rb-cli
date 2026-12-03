"""Тесты раскладки текста: ANSI, широкие символы, обрезка и паддинг."""

import unittest

from rb_tui import textfit


class TextFitTest(unittest.TestCase):
    def test_plain_width(self):
        self.assertEqual(textfit.visible_width("abc"), 3)

    def test_ansi_is_invisible(self):
        self.assertEqual(textfit.visible_width("\x1b[31mabc\x1b[0m"), 3)

    def test_wide_chars_take_two_columns(self):
        self.assertEqual(textfit.visible_width("模型"), 4)

    def test_truncate_plain(self):
        self.assertEqual(textfit.truncate("abcdef", 4), "abc…")

    def test_truncate_keeps_short_text(self):
        self.assertEqual(textfit.truncate("abc", 10), "abc")

    def test_truncate_skips_ansi(self):
        text = textfit.truncate("\x1b[31mabcdef\x1b[0m", 4)
        self.assertIn("…", text)
        self.assertEqual(textfit.visible_width(text), 4)

    def test_pad(self):
        self.assertEqual(textfit.visible_width(textfit.pad("ab", 5)), 5)
        self.assertEqual(textfit.pad("abcdef", 3), "abcdef")

    def test_python_fallback_matches_public_api(self):
        # Даже если Rust-модуль собран, резервная реализация должна работать.
        self.assertEqual(textfit._python_width("\x1b[1mab\x1b[0m"), 2)
        self.assertEqual(textfit._python_truncate("abcdef", 4), "abc…")
        self.assertEqual(textfit._python_pad("a", 3), "a  ")


if __name__ == "__main__":
    unittest.main()
