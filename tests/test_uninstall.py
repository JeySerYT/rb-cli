"""Тесты удаления rb-tui: кеш, бэкапы конфига, бинарник."""

import io
import os
import tempfile
import unittest
from unittest import mock

from rb_tui import uninstall, utils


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