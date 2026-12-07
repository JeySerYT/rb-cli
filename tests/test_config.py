from rb_tui import config, utils
from rb_tui import crash
from rb_tui import paths
from rb_tui import settings
from rb_tui import utils
from unittest import mock
from datetime import datetime
import io
import json
import os
import stat
import sys
import tempfile
import unittest


BASE = """{
  // чужой провайдер стоит первым – его трогать нельзя
  "providers": {
    "other": {
      "models": {
        "wrong-model": { "name": "Wrong" }
      }
    },
    "reformboss": {
      "settings": {
        "baseURL": "https://api.reformboss.com/v1",
        "apiKey": "{file:%s}"
      },
      "models": {
        "alpha": { "name": "Alpha" }, // комментарий
        "beta": { "name": "Beta" },
      }
    }
  }
}
"""


class PrettyNameTest(unittest.TestCase):
    def test_provider_prefix_and_acronyms(self):
        self.assertEqual(utils.pretty_name("atr-glm5.3"), "GLM 5.3")
        self.assertEqual(utils.pretty_name("atr-kimi-k3"), "Kimi K3")
        self.assertEqual(utils.pretty_name("atr-gpt-5.6-terra"), "GPT 5.6 Terra")

    def test_versions_keep_dots(self):
        self.assertEqual(utils.pretty_name("swe-2.1"), "Swe 2.1")
        self.assertEqual(utils.pretty_name("deepseek-v4-1-flash"),
                         "DeepSeek V4.1 Flash")
        self.assertEqual(utils.pretty_name("qwen3.8-flash"), "Qwen 3.8 Flash")
        self.assertEqual(utils.pretty_name("claude-haiku-5-5"),
                         "Claude Haiku 5.5")
        # Размер модели не склеивается с версией: 9b - одно слово.
        self.assertEqual(utils.pretty_name("glm-4-9b"), "GLM 4 9B")

    def test_brands_sizes_and_paths(self):
        self.assertEqual(utils.pretty_name("DeepSeek-V4-Flash"),
                         "DeepSeek V4 Flash")
        self.assertEqual(utils.pretty_name("zqwen-vl-8b"), "ZQwen VL 8B")
        self.assertEqual(utils.pretty_name("liquid/lfm-3-1.7b:free"),
                         "Liquid LFM 3 1.7B Free")
        self.assertEqual(utils.pretty_name("thinkingmachines/Inkling-2-Mini"),
                         "Thinking Machines Inkling 2 Mini")

    def test_empty_and_plain(self):
        self.assertEqual(utils.pretty_name("auto"), "Auto")
        self.assertEqual(utils.pretty_name(""), "")
        self.assertEqual(utils.pretty_name(None), "")


class ConfigTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.path = os.path.join(self.tmp.name, "opencode.json")
        self.key = os.path.join(self.tmp.name, "key.txt")
        with open(self.key, "w", encoding="utf-8") as f:
            f.write("secret\n")
        os.chmod(self.key, 0o600)
        # Путь на Windows содержит обратные слэши – в JSON их надо экранировать.
        with open(self.path, "w", encoding="utf-8") as f:
            f.write(BASE % self.key.replace("\\", "\\\\"))
        for patcher in (
            mock.patch.object(utils, "CONFIG", self.path),
            mock.patch.object(config, "STATE", os.path.join(self.tmp.name, "state.json")),
            mock.patch.object(settings, "PATH", os.path.join(self.tmp.name, "settings.json")),
        ):
            patcher.start()
            self.addCleanup(patcher.stop)

    def read(self):
        with open(self.path, encoding="utf-8") as f:
            return f.read()

    def parsed(self):
        return json.loads(utils.strip_jsonc(self.read()))

    def test_models_span_points_to_reformboss(self):
        span = config.find_models_span(self.read())
        self.assertIsNotNone(span)
        start, end = span
        block = self.read()[start:end]
        self.assertIn('"alpha"', block)
        self.assertNotIn("wrong-model", block)

    def test_apply_edits_adds_only_to_reformboss(self):
        ok, msg = config.apply_edits(["gamma"], [], [], "22.11.2026")
        self.assertTrue(ok, msg)
        data = self.parsed()
        self.assertIn("gamma", data["providers"]["reformboss"]["models"])
        self.assertEqual(
            data["providers"]["reformboss"]["models"]["gamma"]["name"], "Gamma",
        )
        self.assertEqual(
            list(data["providers"]["other"]["models"]), ["wrong-model"],
        )

    def test_normalize_names_rewrites_reformboss_only(self):
        raw = self.read().replace(
            '"alpha": { "name": "Alpha" }',
            '"atr-glm5.3": { "name": "Atr Glm 5 3" }',
        )
        with open(self.path, "w", encoding="utf-8") as f:
            f.write(raw)
        ok, msg = config.normalize_names()
        self.assertTrue(ok, msg)
        data = self.parsed()
        self.assertEqual(
            data["providers"]["reformboss"]["models"]["atr-glm5.3"]["name"],
            "GLM 5.3",
        )
        self.assertEqual(
            data["providers"]["other"]["models"]["wrong-model"]["name"], "Wrong",
        )
        self.assertIn("обновлено имён: 1", msg)

    def test_normalize_names_is_noop_when_already_pretty(self):
        ok, msg = config.normalize_names()
        self.assertTrue(ok, msg)
        self.assertEqual(msg, "имена уже в порядке")

    def test_apply_edits_with_multiline_entry(self):
        raw = (BASE % self.key.replace("\\", "\\\\")).replace(
            '"beta": { "name": "Beta" },',
            '"beta": {\n          "name": "Beta"\n        },',
        )
        with open(self.path, "w", encoding="utf-8") as f:
            f.write(raw)
        ok, msg = config.apply_edits([], ["beta"], [], "22.11.2026")
        self.assertTrue(ok, msg)
        self.assertTrue(utils.parse_ok(self.read()))
        _, _, models = config.load_config()
        self.assertNotIn("beta", models)

    def test_span_ignores_key_inside_comment(self):
        raw = (BASE % self.key.replace("\\", "\\\\")).replace(
            '  "providers": {',
            '  // пример: "models": { тут не надо править\n  "providers": {',
        )
        with open(self.path, "w", encoding="utf-8") as f:
            f.write(raw)
        start, end = config.find_models_span(self.read())
        block = self.read()[start:end]
        self.assertIn('"alpha"', block)
        self.assertNotIn("тут не надо править", block)

    def test_apply_edits_comments_out_and_keeps_json_valid(self):
        ok, msg = config.apply_edits([], ["beta"], [], "22.11.2026")
        self.assertTrue(ok, msg)
        raw = self.read()
        self.assertIn("// \"beta\"", raw)
        self.assertTrue(utils.parse_ok(raw))
        _, _, models = config.load_config()
        self.assertNotIn("beta", models)

    def test_apply_edits_deletes_without_breaking_comma(self):
        ok, msg = config.apply_edits([], [], ["beta"], "22.11.2026")
        self.assertTrue(ok, msg)
        self.assertTrue(utils.parse_ok(self.read()))
        _, _, models = config.load_config()
        self.assertNotIn("beta", models)

    def test_noop_edit_reports_nothing_to_do(self):
        ok, msg = config.apply_edits([], [], [], "22.11.2026")
        self.assertFalse(ok)
        self.assertIn("нечего", msg)

    def test_apply_edits_rewrites_stale_model_refs(self):
        raw = (BASE % self.key.replace("\\", "\\\\")).replace(
            "{\n  // чужой",
            '{\n  "model": "reformboss/gone",\n'
            '  "small_model": "deepseek-v4-pro",\n  // чужой',
        )
        with open(self.path, "w", encoding="utf-8") as f:
            f.write(raw)
        ok, msg = config.apply_edits(
            [], [], [], "22.11.2026", refs=(["beta"], "beta"),
        )
        self.assertTrue(ok, msg)
        data = self.parsed()
        self.assertEqual(data["model"], "reformboss/beta")
        self.assertEqual(data["small_model"], "beta")

    def test_config_check_flags_dead_model_ref(self):
        raw = (BASE % self.key.replace("\\", "\\\\")).replace(
            "{\n  // чужой",
            '{\n  "model": "reformboss/gone",\n  // чужой',
        )
        with open(self.path, "w", encoding="utf-8") as f:
            f.write(raw)
        issues = config.config_check()
        self.assertTrue(any("model" in i and "gone" in i for i in issues))

    def test_config_check_flags_missing_key_file(self):
        os.unlink(self.key)
        issues = config.config_check()
        self.assertTrue(any("не найден" in i for i in issues))

    @unittest.skipUnless(os.name == "posix", "биты прав есть только на POSIX")
    def test_config_check_flags_insecure_key_permissions(self):
        os.chmod(self.key, 0o644)
        issues = config.config_check()
        self.assertTrue(any("chmod 600" in i for i in issues))

    def test_config_check_flags_bad_base_url_and_empty_name(self):
        broken = (BASE % self.key.replace("\\", "\\\\")).replace(
            "https://api.reformboss.com/v1", "reformboss",
        ).replace('"name": "Alpha"', '"name": ""')
        with open(self.path, "w", encoding="utf-8") as f:
            f.write(broken)
        issues = config.config_check()
        self.assertTrue(any("baseURL" in i for i in issues))
        self.assertTrue(any("пустым name" in i for i in issues))

    @unittest.skipUnless(os.name == "posix", "биты прав есть только на POSIX")
    def test_apply_edits_restores_readable_permissions(self):
        config.apply_edits(["gamma"], [], [], "22.11.2026")
        mode = stat.S_IMODE(os.stat(self.path).st_mode)
        # atomic_write не должен оставлять файл без прав владельца
        self.assertTrue(mode & stat.S_IRUSR)


if __name__ == "__main__":
    unittest.main()


def write(path, text="{}"):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as f:
        f.write(text)


class ConfigDirsTest(unittest.TestCase):
    def test_windows_uses_appdata(self):
        home = os.path.join(os.sep, "Users", "me")
        env = {
            "APPDATA": os.path.join(home, "AppData", "Roaming"),
            "ProgramData": os.path.join(os.sep, "ProgramData"),
        }
        dirs = paths.config_dirs("win32", env=env, home=home)
        self.assertEqual(dirs[0], os.path.join(env["APPDATA"], "opencode"))
        self.assertIn(os.path.join(home, ".config", "opencode"), dirs)
        self.assertEqual(dirs[-1], os.path.join(env["ProgramData"], "opencode"))

    def test_macos_uses_application_support(self):
        home = os.path.join(os.sep, "Users", "me")
        dirs = paths.config_dirs("darwin", env={}, home=home)
        self.assertEqual(
            dirs[0], os.path.join(home, "Library", "Application Support", "opencode"),
        )
        self.assertIn(os.path.join(home, ".config", "opencode"), dirs)

    def test_linux_uses_xdg(self):
        home = os.path.join(os.sep, "home", "me")
        env = {"XDG_CONFIG_HOME": os.path.join(home, ".config-custom")}
        dirs = paths.config_dirs("linux", env=env, home=home)
        self.assertEqual(dirs[0], os.path.join(env["XDG_CONFIG_HOME"], "opencode"))
        # На Windows разделитель в путях другой – сравниваем нормализованные.
        self.assertIn(
            os.path.normpath(os.path.join(os.sep, "etc", "opencode")),
            [os.path.normpath(d) for d in dirs],
        )

    def test_opencode_config_dir_wins(self):
        home = os.path.join(os.sep, "home", "me")
        env = {"OPENCODE_CONFIG_DIR": "~/custom-opencode"}
        dirs = paths.config_dirs("linux", env=env, home=home)
        self.assertEqual(dirs[0], os.path.join(home, "custom-opencode"))

    def test_no_duplicates(self):
        home = os.path.join(os.sep, "home", "me")
        dirs = paths.config_dirs("linux", env={}, home=home)
        self.assertEqual(len(dirs), len(set(dirs)))


class PathDiscoverTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.home = self.tmp.name
        self.dir = os.path.join(self.home, ".config", "opencode")

    def test_nothing_found_returns_default(self):
        found = paths.discover_config("linux", env={}, home=self.home)
        self.assertEqual(found, os.path.join(self.dir, "opencode.json"))

    def test_jsonc_preferred_over_json(self):
        plain = os.path.join(self.dir, "opencode.json")
        jsonc = os.path.join(self.dir, "opencode.jsonc")
        write(plain)
        write(jsonc)
        self.assertEqual(
            paths.discover_config("linux", env={}, home=self.home), jsonc,
        )

    def test_prefers_file_with_provider(self):
        jsonc = os.path.join(self.dir, "opencode.jsonc")
        plain = os.path.join(self.dir, "opencode.json")
        write(jsonc, '{"theme": "dark"}')
        write(plain, '{"providers": {"reformboss": {"models": {}}}}')
        self.assertEqual(
            paths.discover_config("linux", env={}, home=self.home), plain,
        )

    def test_explicit_rb_tui_config_wins(self):
        explicit = os.path.join(self.home, "custom.json")
        write(explicit)
        write(os.path.join(self.dir, "opencode.json"))
        found = paths.discover_config(
            "linux", env={"RB_TUI_CONFIG": explicit}, home=self.home,
        )
        self.assertEqual(found, explicit)

    def test_searched_paths_list_jsonc_and_json(self):
        listed = paths.searched_paths("linux", env={}, home=self.home)
        self.assertIn(os.path.join(self.dir, "opencode.jsonc"), listed)
        self.assertIn(os.path.join(self.dir, "opencode.json"), listed)


class CacheDirTest(unittest.TestCase):
    def test_windows_uses_localappdata(self):
        home = os.path.join(os.sep, "Users", "me")
        env = {"LOCALAPPDATA": os.path.join(home, "AppData", "Local")}
        self.assertEqual(
            paths.cache_dir("win32", env=env, home=home),
            os.path.join(env["LOCALAPPDATA"], "rb-tui"),
        )

    def test_linux_keeps_legacy_path(self):
        home = os.path.join(os.sep, "home", "me")
        self.assertEqual(
            paths.cache_dir("linux", env={}, home=home),
            os.path.join(home, ".config", "reformboss-tui"),
        )

    def test_macos_also_keeps_legacy_path(self):
        home = os.path.join(os.sep, "Users", "me")
        self.assertEqual(
            paths.cache_dir("darwin", env={}, home=home),
            os.path.join(home, ".config", "reformboss-tui"),
        )


class SetConfigPathTest(unittest.TestCase):
    def test_updates_single_source_of_truth(self):
        from rb_tui import utils

        with tempfile.TemporaryDirectory() as tmp:
            target = os.path.join(tmp, "custom.json")
            with mock.patch.object(utils, "CONFIG", "old"):
                paths.set_config_path(target)
                self.assertEqual(utils.CONFIG, os.path.abspath(target))
                self.assertEqual(utils.get_config(), os.path.abspath(target))


if __name__ == "__main__":
    unittest.main()


class SetupTest(unittest.TestCase):
    def test_setup_runs_once(self):
        with mock.patch.object(utils, "_SETUP_DONE", False), \
                mock.patch.object(utils.console, "setup", return_value=True) as setup, \
                mock.patch.object(utils.os, "makedirs") as makedirs:
            utils.ensure_setup()
            utils.ensure_setup()
        setup.assert_called_once()
        makedirs.assert_called_once()


class UrlCheckTest(unittest.TestCase):
    def test_allows_http_and_https(self):
        self.assertEqual(utils.check_url("https://example.com/v1"),
                         "https://example.com/v1")
        self.assertEqual(utils.check_url("http://localhost:8000/v1"),
                         "http://localhost:8000/v1")

    def test_rejects_other_schemes(self):
        for url in ("file:///etc/passwd", "data:text/plain,x", "ftp://host/x", ""):
            with self.assertRaises(ValueError):
                utils.check_url(url)

    def test_update_allows_only_https(self):
        with self.assertRaises(ValueError):
            utils.check_url("http://example.com/x", allowed=("https",))


class SelectionTest(unittest.TestCase):
    def test_list_of_numbers(self):
        self.assertEqual(utils.parse_selection("1,3", 4), [0, 2])

    def test_range(self):
        self.assertEqual(utils.parse_selection("2-4", 5), [1, 2, 3])

    def test_reverse_range_is_tolerated(self):
        self.assertEqual(utils.parse_selection("4-2", 5), [1, 2, 3])

    def test_all(self):
        self.assertEqual(utils.parse_selection("all", 3), [0, 1, 2])
        self.assertEqual(utils.parse_selection("все", 2), [0, 1])

    def test_empty_and_garbage(self):
        self.assertEqual(utils.parse_selection("", 3), [])
        self.assertEqual(utils.parse_selection("abc", 3), [])
        self.assertEqual(utils.parse_selection("0,9", 3), [])

    def test_no_duplicates(self):
        self.assertEqual(utils.parse_selection("1,1,1-2", 3), [0, 1])


class FzfFallbackTest(unittest.TestCase):
    def test_non_interactive_without_fzf_returns_empty(self):
        fake_stdin = mock.Mock(isatty=lambda: False)
        with mock.patch.object(utils.shutil, "which", return_value=None), \
                mock.patch.object(utils.sys, "stdin", fake_stdin), \
                mock.patch.object(utils, "print"):
            self.assertEqual(utils.fzf_multi(["a", "b"], "h", "p> "), [])

    def test_numbered_pick_reads_numbers(self):
        fake_stdin = mock.Mock(isatty=lambda: True)
        with mock.patch.object(utils.shutil, "which", return_value=None), \
                mock.patch.object(utils.sys, "stdin", fake_stdin), \
                mock.patch("builtins.input", return_value="2"), \
                mock.patch.object(utils, "print"):
            self.assertEqual(
                utils.fzf_multi(["alpha", "beta"], "h", "p> "), ["beta"],
            )


class SettingsTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.path = os.path.join(self.tmp.name, "settings.json")
        patcher = mock.patch.object(settings, "PATH", self.path)
        patcher.start()
        self.addCleanup(patcher.stop)

    def test_defaults_without_file(self):
        self.assertEqual(settings.load(), settings.DEFAULTS)

    def test_corrupt_file_falls_back_to_defaults(self):
        with open(self.path, "w", encoding="utf-8") as f:
            f.write("{битый")
        self.assertEqual(settings.load(), settings.DEFAULTS)

    def test_set_bool_and_int(self):
        ok, _msg = settings.set_value("backups_enabled", "off")
        self.assertTrue(ok)
        self.assertFalse(settings.value("backups_enabled"))
        ok, _msg = settings.set_value("backups_keep", "7")
        self.assertTrue(ok)
        self.assertEqual(settings.value("backups_keep"), 7)

    def test_keep_floor_three(self):
        # совсем без бэкапов откат не сделать, поэтому 1 превращается в 3
        settings.set_value("backups_keep", "1")
        self.assertEqual(settings.value("backups_keep"), 3)

    def test_unknown_key_and_bad_value(self):
        ok, _msg = settings.set_value("нет_такого", "1")
        self.assertFalse(ok)
        ok, _msg = settings.set_value("backups_enabled", "может быть")
        self.assertFalse(ok)

    def test_wrong_types_ignored(self):
        with open(self.path, "w", encoding="utf-8") as f:
            json.dump({"backups_keep": "много", "telemetry_endpoint": 5}, f)
        self.assertEqual(settings.load()["backups_keep"],
                         settings.DEFAULTS["backups_keep"])


class BackupToggleTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.config = os.path.join(self.tmp.name, "opencode.json")
        with open(self.config, "w", encoding="utf-8") as f:
            f.write('{"providers": {}}')
        for patcher in (
            mock.patch.object(utils, "CONFIG", self.config),
            mock.patch.object(settings, "PATH",
                              os.path.join(self.tmp.name, "settings.json")),
        ):
            patcher.start()
            self.addCleanup(patcher.stop)

    def backups(self):
        prefix = utils.backup_prefix()
        return sorted(f for f in os.listdir(self.tmp.name) if f.startswith(prefix))

    def test_prune_without_config_dir_is_not_fatal(self):
        # Чистая система: папки с конфиг нет, а агент уже зовёт cleanup.
        ghost = os.path.join(self.tmp.name, "absent", "opencode.json")
        with mock.patch.object(utils, "CONFIG", ghost):
            self.assertEqual(utils.prune_backups(days=1, keep=1), 0)

    def test_disabled_makes_no_copy(self):
        settings.set_value("backups_enabled", "off")
        self.assertIsNone(utils.backup_config())
        self.assertEqual(self.backups(), [])

    def test_enabled_prunes_to_keep(self):
        settings.set_value("backups_keep", "3")
        settings.set_value("backups_days", "3650")

        class OldNow:
            """Настоящее время в имени файла ломало бы порядок сортировки:
            тест создаёт бэкапы «на 2026 год», а часы у машины другие."""

            @staticmethod
            def now():
                return datetime(2020, 1, 1)

        with mock.patch.object(utils, "datetime", OldNow):
            for i in range(6):
                stamp = f"202612{i + 1:02d}-000000-000000"
                with open(self.config + ".bak-" + stamp, "w", encoding="utf-8") as f:
                    f.write("{}")
                utils.backup_config()
        survivors = self.backups()
        self.assertEqual(len(survivors), 3)
        # оставляем самые свежие по имени (в нём время), а не древние
        self.assertIn("opencode.json.bak-20261206-000000-000000", survivors)
        self.assertIn("opencode.json.bak-20261205-000000-000000", survivors)
        self.assertNotIn("opencode.json.bak-20261201-000000-000000", survivors)

    def test_prune_keep_deletes_even_fresh_files(self):
        for i in range(5):
            with open(self.config + ".bak-2026120%d-000000-000000" % (i + 1),
                      "w", encoding="utf-8") as f:
                f.write("{}")
        removed = utils.prune_backups(days=365, keep=2)
        self.assertEqual(removed, 3)
        self.assertEqual(len(self.backups()), 2)


class BackupNameTest(unittest.TestCase):
    def test_prefix_follows_config_name(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = os.path.join(tmp, "opencode.jsonc")
            with mock.patch.object(utils, "CONFIG", path):
                self.assertEqual(utils.backup_prefix(), "opencode.jsonc.bak-")

    def test_prune_sees_jsonc_backups(self):
        with tempfile.TemporaryDirectory() as tmp:
            config = os.path.join(tmp, "opencode.jsonc")
            old = os.path.join(tmp, "opencode.jsonc.bak-20200101-000000")
            fresh = os.path.join(tmp, "opencode.jsonc.bak-20990101-000000")
            for path in (old, fresh):
                with open(path, "w", encoding="utf-8") as f:
                    f.write("{}")
            os.utime(old, (0, 0))
            with mock.patch.object(utils, "CONFIG", config), \
                    mock.patch.object(utils, "print"):
                removed = utils.prune_backups(days=30)
            self.assertEqual(removed, 1)
            self.assertTrue(os.path.exists(fresh))


class AtomicWriteTest(unittest.TestCase):
    def test_retries_busy_target(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = os.path.join(tmp, "file.json")
            with open(path, "w", encoding="utf-8") as f:
                f.write("old")
            real_replace = os.replace
            calls = []

            def flaky(src, dst):
                calls.append(dst)
                if len(calls) < 3:
                    raise PermissionError("busy")
                return real_replace(src, dst)

            with mock.patch.object(utils.os, "replace", flaky), \
                    mock.patch.object(utils.time, "sleep", lambda *_: None):
                utils.atomic_write(path, "new")
            with open(path, encoding="utf-8") as f:
                self.assertEqual(f.read(), "new")

    def test_busy_target_eventually_raises_readable_error(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = os.path.join(tmp, "file.json")
            with open(path, "w", encoding="utf-8") as f:
                f.write("old")
            with mock.patch.object(
                    utils.os, "replace", side_effect=PermissionError("busy")), \
                    mock.patch.object(utils.time, "sleep", lambda *_: None):
                with self.assertRaises(OSError) as ctx:
                    utils.atomic_write(path, "new")
            self.assertIn("занят", str(ctx.exception))


if __name__ == "__main__":
    unittest.main()


class SanitizeTest(unittest.TestCase):
    def test_hides_api_key(self):
        text = '{"apiKey": "sk-live-secret123"}'
        self.assertNotIn("secret123", crash.sanitize(text))

    def test_hides_bearer_token(self):
        text = "Authorization: Bearer abcdef123456789"
        self.assertNotIn("abcdef123456789", crash.sanitize(text))

    def test_hides_sk_token_anywhere(self):
        self.assertNotIn("sk-abcdef123456", crash.sanitize("ключ sk-abcdef123456"))

    def test_hides_webhook_url(self):
        text = "https://discord.com/api/webhooks/123/SECRET"
        self.assertNotIn("SECRET", crash.sanitize(text))

    def test_hides_slack_webhook_url(self):
        text = "https://hooks.slack.com/services/T00000000/B00000000/SECRET"
        self.assertNotIn("SECRET", crash.sanitize(text))

    def test_diag_masks_webhook_argument(self):
        token = "abcdef1234567890"
        url = "https://example.com/h/" + token
        with mock.patch.object(sys, "argv", ["rb-tui", "--webhook", url]):
            self.assertNotIn(token, crash.diag_block())
        with mock.patch.object(sys, "argv", ["rb-tui", "--webhook=" + url]):
            self.assertNotIn(token, crash.diag_block())

    def test_diag_masks_key_and_base_url(self):
        with mock.patch.object(sys, "argv", ["rb-tui", "--key", "MY_SECRET_KEY"]):
            self.assertNotIn("MY_SECRET_KEY", crash.diag_block())
        with mock.patch.object(sys, "argv", ["rb-tui", "--key=sk-abc123"]):
            self.assertNotIn("sk-abc123", crash.diag_block())
        with mock.patch.object(sys, "argv", ["rb-tui", "--base-url", "https://u:p@x"]):
            self.assertNotIn("https://u:p@x", crash.diag_block())

    def test_masked_argv_both_spellings(self):
        self.assertEqual(
            crash.masked_argv(["rb-tui", "--key", "sk-1", "--api-key=k2"]),
            ["rb-tui", "--key", "<скрыто>", "--api-key=<скрыто>"])
        self.assertEqual(
            crash.masked_argv(["rb-tui", "stats", "--webhook", "https://h/x"]),
            ["rb-tui", "stats", "--webhook", "<скрыто>"])
        # флаг без значения: ничего не выдумываем
        self.assertEqual(crash.masked_argv(["rb-tui", "--key"]),
                         ["rb-tui", "--key"])
        # обычные аргументы не трогаем
        self.assertEqual(crash.masked_argv(["rb-tui", "probe", "gpt-5"]),
                         ["rb-tui", "probe", "gpt-5"])

    def test_base_url_keeps_host_but_drops_secret(self):
        out = crash.masked_argv(
            ["rb-tui", "--base-url", "https://u:p@gw.example.com:8443/v1?k=s"])
        self.assertEqual(out, ["rb-tui", "--base-url",
                              "https://gw.example.com:8443/v1"])
        self.assertNotIn("u:p", " ".join(out))
        self.assertNotIn("k=s", " ".join(out))

    def test_safe_url_rejects_junk(self):
        self.assertEqual(crash.safe_url("не адрес"), "<адрес не разобран>")
        self.assertEqual(crash.safe_url("https:///nohost"), "<адрес не разобран>")
        self.assertEqual(crash.safe_url("http://localhost:9090/api"),
                         "http://localhost:9090/api")

    def test_debug_environment_masks(self):
        from rb_tui import debug

        with mock.patch.object(sys, "argv",
                               ["rb-tui", "--key", "TOPSECRET", "--base-url",
                                "https://u:p@gw.example.com/v1"]):
            text = debug._environment()
        self.assertNotIn("TOPSECRET", text)
        self.assertNotIn("u:p@", text)
        self.assertIn("gw.example.com", text)

    def test_redact_strips_url_credentials(self):
        from rb_tui import debug

        self.assertNotIn("u:p@", debug.clean("see https://u:p@gw.example.com/v1"))

    def test_replaces_home_directory(self):
        home = os.path.expanduser("~")
        if home == "/":
            self.skipTest("домашний каталог – корень")
        self.assertTrue(crash.sanitize(home + "/project").startswith("~"))

    def test_strips_ansi(self):
        self.assertEqual(crash.sanitize("\x1b[31mred\x1b[0m"), "red")


class ReportTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        patcher = mock.patch.object(crash, "CACHE", self.tmp.name)
        patcher.start()
        self.addCleanup(patcher.stop)

    def test_write_report_keeps_three(self):
        names = []
        for index in range(5):
            with mock.patch.object(
                    crash, "report_path",
                    lambda i=index: os.path.join(self.tmp.name, f"crash-{i}.log")):
                names.append(crash.write_report(f"body {index}"))
        left = sorted(n for n in os.listdir(self.tmp.name) if n.startswith("crash-"))
        self.assertEqual(len(left), crash.KEEP_REPORTS)
        self.assertIn("crash-4.log", left)

    def test_last_report_is_newest(self):
        for name in ("crash-1.log", "crash-9.log", "crash-5.log"):
            with open(os.path.join(self.tmp.name, name), "w", encoding="utf-8") as f:
                f.write("x")
        self.assertTrue(crash.last_report().endswith("crash-9.log"))

    def test_last_report_when_empty(self):
        self.assertIsNone(crash.last_report())

    def test_format_body_has_template_sections(self):
        body = crash.format_body(ValueError, ValueError("boom"))
        for heading in ("### Что случилось", "### Как повторить",
                        "### Ожидалось", "### Диагностика"):
            self.assertIn(heading, body)
        self.assertIn("ValueError: boom", body)

    def test_title_mentions_os_and_error(self):
        title = crash.issue_title(ValueError, ValueError("boom"))
        self.assertIn("ValueError", title)
        self.assertIn("boom", title)

    def test_build_url_prefills_template(self):
        url = crash.build_url("Заголовок", "тело")
        self.assertTrue(url.startswith("https://github.com/"))
        self.assertIn("/issues/new?", url)
        self.assertIn("template=bug_report.md", url)
        self.assertIn("title=", url)
        self.assertIn("body=", url)

    def test_build_url_fits_github_limit(self):
        url = crash.build_url("t", "я" * 20000)
        self.assertLessEqual(len(url), crash.MAX_URL)

    def test_diag_has_version_and_os(self):
        text = crash.diagnostics_text()
        self.assertIn("версия:", text)
        self.assertIn("ОС:", text)


class HandleTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        patcher = mock.patch.object(crash, "CACHE", self.tmp.name)
        patcher.start()
        self.addCleanup(patcher.stop)

    def test_non_tty_prints_link_without_prompt(self):
        err = io.StringIO()
        with mock.patch.object(crash, "_can_prompt", return_value=False), \
                mock.patch.object(sys, "stderr", err):
            url = crash.handle(ValueError, ValueError("boom"))
        self.assertIn("отчёт:", err.getvalue())
        self.assertIn(url, err.getvalue())

    def test_prompt_opens_browser(self):
        err = io.StringIO()
        with mock.patch.object(crash, "_can_prompt", return_value=True), \
                mock.patch.object(crash, "open_issue", return_value=True) as opened, \
                mock.patch("builtins.input", return_value=""), \
                mock.patch.object(sys, "stdout", io.StringIO()), \
                mock.patch.object(sys, "stderr", err):
            crash.handle(ValueError, ValueError("boom"))
        opened.assert_called_once()

    def test_send_report_uses_saved_file(self):
        path = os.path.join(self.tmp.name, "crash-1.log")
        with open(path, "w", encoding="utf-8") as f:
            f.write("### Что случилось\n\n`ValueError: boom`\n")
        with mock.patch.object(crash, "open_issue", return_value=True) as opened:
            url = crash.send_report(path)
        opened.assert_called_once_with(url)
        self.assertIn("ValueError", url.replace("%20", " ").replace("%3A", ":"))

    def test_send_report_without_files_raises(self):
        with self.assertRaises(FileNotFoundError):
            crash.send_report()


class HookTest(unittest.TestCase):
    def tearDown(self):
        crash._installed = False

    def test_system_exit_and_keyboard_interrupt_are_ignored(self):
        crash._installed = False
        original = sys.excepthook
        self.addCleanup(setattr, sys, "excepthook", original)
        crash.install()
        hook = sys.excepthook
        with mock.patch.object(crash, "handle") as handle, \
                mock.patch.object(sys, "stderr", io.StringIO()):
            for exc_type in (SystemExit, KeyboardInterrupt):
                exc = exc_type()
                hook(exc_type, exc, None)
        handle.assert_not_called()


if __name__ == "__main__":
    unittest.main()
