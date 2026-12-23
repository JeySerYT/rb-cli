from rb_tui import api
from rb_tui import cli, commands
from rb_tui import commands
from rb_tui import debug
from rb_tui import textfit
from rb_tui import update
from rb_tui import utils
from rb_tui.probe import ProbeThrottled
from scripts import release_notes
from unittest import mock
import hashlib
import io
import json
import os
import rb_tui
import tarfile
import tempfile
import time
import unittest
import urllib.error
import zipfile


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


class VersionTest(unittest.TestCase):
    def test_parse_plain_and_v_prefix(self):
        self.assertEqual(update._parse_version("1.2.3"), (1, 2, 3, ()))
        self.assertEqual(update._parse_version("v1.2.3"), (1, 2, 3, ()))

    def test_parse_prerelease(self):
        self.assertEqual(update._parse_version("0.5.0-beta.1"),
                         (0, 5, 0, ("beta", 1)))

    def test_parse_rejects_garbage(self):
        for value in ("", "abc", "1.2", "1.2.3.4"):
            with self.assertRaises(update.UpdateError):
                update._parse_version(value)

    def test_newer_patch_minor_major(self):
        self.assertTrue(update.is_newer("1.2.4", "1.2.3"))
        self.assertTrue(update.is_newer("1.3.0", "1.2.9"))
        self.assertTrue(update.is_newer("2.0.0", "1.9.9"))
        self.assertFalse(update.is_newer("1.2.3", "1.2.3"))

    def test_release_is_newer_than_prerelease(self):
        self.assertTrue(update.is_newer("1.0.0", "1.0.0-rc.1"))
        self.assertFalse(update.is_newer("1.0.0-rc.1", "1.0.0"))

    def test_prerelease_ordering(self):
        self.assertTrue(update.is_newer("1.0.0-beta.2", "1.0.0-beta.1"))
        self.assertTrue(update.is_newer("1.0.0-rc.1", "1.0.0-beta.9"))
        self.assertFalse(update.is_newer("1.0.0-beta.1", "1.0.0-beta.2"))

    def test_numeric_prerelease_sorts_before_text(self):
        # SemVer: 1.0.0-alpha < 1.0.0-alpha.1 < 1.0.0-alpha.beta
        self.assertTrue(update.is_newer("1.0.0-alpha.1", "1.0.0-alpha"))
        self.assertTrue(update.is_newer("1.0.0-alpha.beta", "1.0.0-alpha.1"))


class AssetNameTest(unittest.TestCase):
    def test_linux_x86_64(self):
        self.assertEqual(update.asset_name("Linux", "x86_64"),
                         "rb-tui-linux-x86_64.tar.gz")

    def test_macos_arm64(self):
        self.assertEqual(update.asset_name("Darwin", "arm64"),
                         "rb-tui-darwin-arm64.tar.gz")

    def test_windows_amd64(self):
        self.assertEqual(update.asset_name("Windows", "AMD64"),
                         "rb-tui-windows-x86_64.zip")

    def test_macos_intel(self):
        self.assertEqual(update.asset_name("Darwin", "x86_64"),
                         "rb-tui-darwin-x86_64.tar.gz")

    def test_windows_on_arm_uses_x64_build(self):
        self.assertEqual(update.asset_name("Windows", "ARM64"),
                         "rb-tui-windows-x86_64.zip")

    def test_linux_arm64(self):
        self.assertEqual(update.asset_name("Linux", "aarch64"),
                         "rb-tui-linux-arm64.tar.gz")

    def test_unsupported(self):
        with self.assertRaises(update.UpdateError):
            update.asset_name("Plan9", "x86_64")
        with self.assertRaises(update.UpdateError):
            update.asset_name("Linux", "mips")


class Sha256Test(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.path = os.path.join(self.tmp.name, "file.bin")
        with open(self.path, "wb") as f:
            f.write(b"rb-tui payload")

    def test_accepts_matching_checksum(self):
        digest = hashlib.sha256(b"rb-tui payload").hexdigest()
        update.verify_sha256(self.path, f"{digest}  file.bin\n", "file.bin")

    def test_rejects_mismatch(self):
        with self.assertRaises(update.UpdateError):
            update.verify_sha256(self.path, "0" * 64, "file.bin")

    def test_rejects_malformed_checksum(self):
        for text in ("", "not-a-hash", "abc"):
            with self.assertRaises(update.UpdateError):
                update.verify_sha256(self.path, text, "file.bin")


class UpdateExtractTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)

    def _tar(self, name, payload=b"binary"):
        path = os.path.join(self.tmp.name, "a.tar.gz")
        with tarfile.open(path, "w:gz") as tf:
            info = tarfile.TarInfo(name)
            info.size = len(payload)
            tf.addfile(info, io.BytesIO(payload))
        return path

    def test_extracts_tar(self):
        archive = self._tar("rb-tui", b"binary-data")
        dest = os.path.join(self.tmp.name, "out")
        update.extract_binary(archive, dest, "rb-tui-linux-x86_64.tar.gz")
        with open(dest, "rb") as f:
            self.assertEqual(f.read(), b"binary-data")

    def test_extracts_tar_with_dot_prefix(self):
        archive = self._tar("./rb-tui", b"x")
        dest = os.path.join(self.tmp.name, "out")
        update.extract_binary(archive, dest, "rb-tui-linux-x86_64.tar.gz")
        with open(dest, "rb") as f:
            self.assertEqual(f.read(), b"x")

    def test_rejects_tar_without_binary(self):
        archive = self._tar("install.sh", b"x")
        dest = os.path.join(self.tmp.name, "out")
        with self.assertRaises(update.UpdateError):
            update.extract_binary(archive, dest, "rb-tui-linux-x86_64.tar.gz")

    def test_extracts_zip(self):
        archive = os.path.join(self.tmp.name, "a.zip")
        with zipfile.ZipFile(archive, "w") as zf:
            zf.writestr("rb-tui.exe", b"pe-binary")
        dest = os.path.join(self.tmp.name, "out.exe")
        update.extract_binary(archive, dest, "rb-tui-windows-x86_64.zip")
        with open(dest, "rb") as f:
            self.assertEqual(f.read(), b"pe-binary")


class FetchLatestTest(unittest.TestCase):
    """fetch_latest без сети: подменяем HTTP-ответ."""

    def _response(self, payload):
        class FakeResponse:
            def __enter__(self_inner):
                return self_inner

            def __exit__(self_inner, *exc):
                return False

            def read(self_inner):
                return payload.encode("utf-8") if isinstance(payload, str) else payload

        return FakeResponse()

    def test_requires_checksum_asset(self):
        import json
        body = json.dumps({
            "tag_name": "v1.0.0",
            "assets": [{
                "name": "rb-tui-linux-x86_64.tar.gz",
                "browser_download_url": "https://example.test/a.tar.gz",
            }],
        })
        with mock.patch.object(update, "asset_name",
                               return_value="rb-tui-linux-x86_64.tar.gz"), \
                mock.patch.object(update, "_request",
                                  return_value=self._response(body)):
            with self.assertRaises(update.UpdateError):
                update.fetch_latest()

    def test_falls_back_to_list_when_no_latest(self):
        # Все релизы – pre-release: /latest отдаёт 404, но список не пуст.
        import json
        body = json.dumps([{
            "tag_name": "v1.0.0-beta.1",
            "assets": [
                {"name": "rb-tui-linux-x86_64.tar.gz",
                 "browser_download_url": "https://example.test/a.tar.gz"},
                {"name": "rb-tui-linux-x86_64.tar.gz.sha256",
                 "browser_download_url": "https://example.test/a.sha256"},
            ],
        }])

        error = urllib.error.HTTPError(
            "https://api.github.com/repos/x/y/releases/latest",
            404, "Not Found", {}, io.BytesIO(b""))
        self.addCleanup(error.close)

        def fake_request(url, timeout=None):
            if url.endswith("/latest"):
                raise error
            return self._response(body)

        with mock.patch.object(update, "asset_name",
                               return_value="rb-tui-linux-x86_64.tar.gz"), \
                mock.patch.object(update, "_request", side_effect=fake_request):
            version, archive, checksum = update.fetch_latest()
        self.assertEqual(version, "v1.0.0-beta.1")
        self.assertEqual(archive, "https://example.test/a.tar.gz")
        self.assertEqual(checksum, "https://example.test/a.sha256")

    def test_returns_version_and_urls(self):
        import json
        body = json.dumps({
            "tag_name": "v1.0.0",
            "assets": [
                {"name": "rb-tui-linux-x86_64.tar.gz",
                 "browser_download_url": "https://example.test/a.tar.gz"},
                {"name": "rb-tui-linux-x86_64.tar.gz.sha256",
                 "browser_download_url": "https://example.test/a.sha256"},
            ],
        })
        with mock.patch.object(update, "asset_name",
                               return_value="rb-tui-linux-x86_64.tar.gz"), \
                mock.patch.object(update, "_request",
                                  return_value=self._response(body)):
            version, archive, checksum = update.fetch_latest()
        self.assertEqual(version, "v1.0.0")
        self.assertEqual(archive, "https://example.test/a.tar.gz")
        self.assertEqual(checksum, "https://example.test/a.sha256")


class FrozenTest(unittest.TestCase):
    def test_current_binary_requires_frozen(self):
        with mock.patch.object(update.sys, "frozen", False, create=True):
            with self.assertRaises(update.UpdateError):
                update.current_binary()

    def test_current_binary_returns_realpath_when_frozen(self):
        with mock.patch.object(update.sys, "frozen", True, create=True), \
                mock.patch.object(update.sys, "executable", "/opt/rb-tui"):
            self.assertEqual(update.current_binary(), os.path.realpath("/opt/rb-tui"))


class WindowsReplaceTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)

    def test_stop_agents_kills_agent_run_processes(self):
        target = os.path.join(self.tmp.name, "rb-tui.exe")
        with mock.patch.object(update, "_running_agents",
                               side_effect=[[101, 202], []]) as running, \
                mock.patch.object(update.subprocess, "run") as run, \
                mock.patch.object(update.time, "sleep"):
            self.assertTrue(update._stop_agents(target, progress=lambda _m: None))
        self.assertEqual(run.call_count, 2)
        self.assertEqual(run.call_args_list[0][0][0],
                         ["taskkill", "/f", "/pid", "101"])
        self.assertEqual(run.call_args_list[1][0][0],
                         ["taskkill", "/f", "/pid", "202"])
        self.assertEqual(running.call_count, 2)

    def test_stop_agents_fails_when_agent_survives(self):
        target = os.path.join(self.tmp.name, "rb-tui.exe")
        with mock.patch.object(update, "_running_agents",
                               side_effect=[[101], [101]]), \
                mock.patch.object(update.subprocess, "run"), \
                mock.patch.object(update.time, "sleep"):
            with self.assertRaises(update.UpdateError):
                update._stop_agents(target, progress=lambda _m: None)

    def test_running_agents_filters_agent_run_only(self):
        target = os.path.join(self.tmp.name, "rb-tui.exe")
        script_result = mock.Mock(stdout="101\nabc\n202\n", stderr="")
        with mock.patch.object(update.shutil, "which", return_value="powershell"), \
                mock.patch.object(update.subprocess, "run",
                                  return_value=script_result) as run, \
                mock.patch.object(update.os, "getpid", return_value=202):
            pids = update._running_agents(target)
        self.assertEqual(pids, [101])
        env = run.call_args.kwargs["env"]
        self.assertEqual(env["RB_TUI_UPDATE_TARGET"], target)

    def test_schedule_writes_move_script_and_launches_it(self):
        staged = os.path.join(self.tmp.name, ".rb-tui-new-x")
        target = os.path.join(self.tmp.name, "rb-tui.exe")
        with mock.patch.object(update.tempfile, "gettempdir",
                               return_value=self.tmp.name), \
                mock.patch.object(update.subprocess, "Popen") as popen:
            update._schedule_windows_replace(staged, target)
        script = os.path.join(self.tmp.name,
                              f"rb-tui-update-{os.getpid()}.cmd")
        with open(script, encoding="ascii") as f:
            body = f.read()
        self.assertIn('move /Y "%src%" "%dst%"', body)
        self.assertIn(":retry", body)
        self.assertIn('set "log=%~3"', body)
        self.assertIn('%log%', body)
        self.assertIn("if %tries% geq 10 goto failed", body)
        self.assertTrue(body.isascii())
        popen.assert_called_once()
        log = os.path.join(self.tmp.name, "rb-tui-update.log")
        self.assertEqual(popen.call_args[0][0][-3:], [staged, target, log])

    def test_schedule_survives_non_ascii_temp_dir(self):
        # Раньше путь к логу зашивался в .cmd строкой в ASCII-файле:
        # кириллица в %TEMP% роняла update на кодировке.
        tmp = os.path.join(self.tmp.name, "пользователь")
        os.makedirs(tmp)
        staged = os.path.join(tmp, ".rb-tui-new-x")
        target = os.path.join(tmp, "rb-tui.exe")
        with mock.patch.object(update.tempfile, "gettempdir",
                               return_value=tmp), \
                mock.patch.object(update.subprocess, "Popen") as popen:
            update._schedule_windows_replace(staged, target)
        script = os.path.join(tmp, f"rb-tui-update-{os.getpid()}.cmd")
        with open(script, encoding="ascii") as f:
            body = f.read()
        self.assertIn('%log%', body)
        popen.assert_called_once()
        log = os.path.join(tmp, "rb-tui-update.log")
        self.assertEqual(popen.call_args[0][0][-3:], [staged, target, log])

    def test_install_uses_helper_on_windows(self):
        target = os.path.join(self.tmp.name, "rb-tui.exe")
        with open(target, "wb") as f:
            f.write(b"old")
        temp_binary = os.path.join(self.tmp.name, "download")
        with open(temp_binary, "wb") as f:
            f.write(b"new")

        run_result = mock.Mock(returncode=0, stdout="", stderr="")
        with mock.patch.object(update.sys, "platform", "win32"), \
                mock.patch.object(update.subprocess, "run",
                                  return_value=run_result), \
                mock.patch.object(update, "_stop_agents") as stop, \
                mock.patch.object(update, "_schedule_windows_replace") as helper, \
                mock.patch.object(update.os, "replace") as replace:
            update._install(temp_binary, target)

        stop.assert_called_once_with(target)
        helper.assert_called_once()
        replace.assert_not_called()
        staged = helper.call_args[0][0]
        self.addCleanup(lambda: os.path.exists(staged) and os.unlink(staged))
        self.assertTrue(os.path.exists(staged))
        # На Windows биты прав синтезируются – проверяем только на POSIX.
        if os.name == "posix":
            self.assertEqual(os.stat(staged).st_mode & 0o777, 0o700)
        with open(target, "rb") as f:
            self.assertEqual(f.read(), b"old")


class RequestTest(unittest.TestCase):
    def test_rejects_non_https(self):
        for url in ("http://example.com/x", "file:///etc/passwd"):
            with self.assertRaises(ValueError):
                update._request(url)


class CheckCachedTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.path = os.path.join(self.tmp.name, "update-check.json")
        patcher = mock.patch.object(update, "_cache_path", return_value=self.path)
        patcher.start()
        self.addCleanup(patcher.stop)
        env = mock.patch.dict(os.environ, {}, clear=False)
        env.start()
        self.addCleanup(env.stop)
        os.environ.pop("RB_TUI_NO_UPDATE_CHECK", None)
        os.environ.pop("RB_TUI_UPDATE_TTL", None)

    def _write(self, **payload):
        with open(self.path, "w", encoding="utf-8") as f:
            json.dump(payload, f)

    def _cache(self):
        with open(self.path, encoding="utf-8") as f:
            return json.load(f)

    def test_disabled_by_env(self):
        os.environ["RB_TUI_NO_UPDATE_CHECK"] = "1"
        with mock.patch.object(update, "fetch_latest") as fetch:
            self.assertIsNone(update.check_cached())
        fetch.assert_not_called()

    def test_fresh_cache_returns_newer_without_network(self):
        self._write(checked_at=time.time(), current=update.__version__,
                    latest="9.9.9", newer=True)
        with mock.patch.object(update, "fetch_latest") as fetch:
            self.assertEqual(update.check_cached(), "9.9.9")
        fetch.assert_not_called()

    def test_fresh_cache_without_update_returns_none(self):
        self._write(checked_at=time.time(), current=update.__version__,
                    latest=update.__version__, newer=False)
        with mock.patch.object(update, "fetch_latest") as fetch:
            self.assertIsNone(update.check_cached())
        fetch.assert_not_called()

    def test_stale_cache_refetches_and_saves(self):
        self._write(checked_at=time.time() - 7200,
                    current=update.__version__, latest="0.0.1", newer=False)
        with mock.patch.object(update, "fetch_latest",
                               return_value=("v9.9.9", "a", "b")):
            self.assertEqual(update.check_cached(), "9.9.9")
        saved = self._cache()
        self.assertTrue(saved["newer"])
        self.assertEqual(saved["latest"], "9.9.9")
        self.assertEqual(saved["current"], update.__version__)

    def test_cache_from_other_version_is_ignored(self):
        self._write(checked_at=time.time(), current="0.0.1",
                    latest="9.9.9", newer=True)
        with mock.patch.object(update, "fetch_latest",
                               return_value=(update.__version__, "a", "b")):
            self.assertIsNone(update.check_cached())
        self.assertFalse(self._cache()["newer"])

    def test_ttl_zero_always_refetches(self):
        self._write(checked_at=time.time(), current=update.__version__,
                    latest="9.9.9", newer=True)
        with mock.patch.object(update, "fetch_latest",
                               return_value=("v9.9.9", "a", "b")) as fetch:
            self.assertEqual(update.check_cached(ttl=0), "9.9.9")
        fetch.assert_called_once()

    def test_network_error_returns_none_and_keeps_cache(self):
        self._write(checked_at=time.time() - 7200,
                    current=update.__version__, latest="1.0.0", newer=False)
        with mock.patch.object(update, "fetch_latest",
                               side_effect=update.UpdateError("offline")):
            self.assertIsNone(update.check_cached())
        self.assertEqual(self._cache()["latest"], "1.0.0")

    def test_network_error_is_cached_for_ttl(self):
        with mock.patch.object(update, "fetch_latest",
                               side_effect=update.UpdateError("offline")):
            self.assertIsNone(update.check_cached())

        with mock.patch.object(update, "fetch_latest") as fetch:
            self.assertIsNone(update.check_cached())
        fetch.assert_not_called()
        self.assertTrue(self._cache()["error"])

    def test_network_error_drops_cache_from_other_version(self):
        self._write(checked_at=time.time() - 7200,
                    current="0.0.1", latest="9.9.9", newer=True)
        with mock.patch.object(update, "fetch_latest",
                               side_effect=update.UpdateError("offline")):
            self.assertIsNone(update.check_cached())
        self.assertIsNone(self._cache()["latest"])
        self.assertFalse(self._cache()["newer"])


class NotifyTest(unittest.TestCase):
    def test_frozen_binary_prints_notice(self):
        from rb_tui import commands

        buf = io.StringIO()
        with mock.patch.object(commands.sys, "frozen", True, create=True), \
                mock.patch("rb_tui.update.check_cached", return_value="9.9.9"), \
                mock.patch("sys.stdout", buf):
            commands.notify_update_available()
        out = buf.getvalue()
        self.assertIn("9.9.9", out)
        self.assertIn("rb-tui update", out)

    def test_source_run_is_silent(self):
        from rb_tui import commands

        buf = io.StringIO()
        with mock.patch.object(commands.sys, "frozen", False, create=True), \
                mock.patch("rb_tui.update.check_cached") as check, \
                mock.patch("sys.stdout", buf):
            commands.notify_update_available()
        check.assert_not_called()
        self.assertEqual(buf.getvalue(), "")


if __name__ == "__main__":
    unittest.main()


TEXT = """# Changelog

## 0.5.0-beta.2 (2026-11-22)

Новое.

- Пункт A
- Пункт B

## 0.5.0-beta.1 (2026-11-22)

Старое.

- Пункт C
"""


class ReleaseNotesExtractTest(unittest.TestCase):
    def test_finds_section_by_tag(self):
        section = release_notes.extract(TEXT, "v0.5.0-beta.2")
        self.assertIn("Пункт A", section)
        self.assertNotIn("Пункт C", section)

    def test_accepts_version_without_v(self):
        section = release_notes.extract(TEXT, "0.5.0-beta.1")
        self.assertIn("Пункт C", section)
        self.assertNotIn("Пункт A", section)

    def test_missing_section_is_empty(self):
        self.assertEqual(release_notes.extract(TEXT, "v9.9.9"), "")

    def test_does_not_match_prefix(self):
        self.assertEqual(release_notes.extract(TEXT, "v0.5.0-beta"), "")


if __name__ == "__main__":
    unittest.main()


class CaBundleTest(unittest.TestCase):
    def setUp(self):
        self.env = mock.patch.dict(os.environ, {}, clear=False)
        self.env.start()
        self.addCleanup(self.env.stop)
        os.environ.pop("SSL_CERT_FILE", None)

    def _paths(self, cafile):
        return mock.Mock(cafile=cafile, capath=None, openssl_cafile_env=None,
                         openssl_cafile=None, openssl_capath_env=None,
                         openssl_capath=None)

    def test_keeps_explicit_override(self):
        os.environ["SSL_CERT_FILE"] = "/custom/ca.pem"
        with mock.patch("ssl.get_default_verify_paths") as paths:
            rb_tui._ensure_ca_bundle()
        paths.assert_not_called()
        self.assertEqual(os.environ["SSL_CERT_FILE"], "/custom/ca.pem")

    def test_keeps_working_default(self):
        with mock.patch("ssl.get_default_verify_paths",
                        return_value=self._paths("/etc/ssl/cert.pem")), \
                mock.patch.object(rb_tui.os.path, "isfile", return_value=True):
            rb_tui._ensure_ca_bundle()
        self.assertNotIn("SSL_CERT_FILE", os.environ)

    def test_falls_back_to_existing_system_bundle(self):
        with mock.patch("ssl.get_default_verify_paths",
                        return_value=self._paths("/usr/lib/ssl/cert.pem")), \
                mock.patch.object(
                    rb_tui.os.path, "isfile",
                    side_effect=lambda p: p == "/etc/pki/tls/certs/ca-bundle.crt"):
            rb_tui._ensure_ca_bundle()
        self.assertEqual(os.environ["SSL_CERT_FILE"],
                         "/etc/pki/tls/certs/ca-bundle.crt")

    def test_leaves_env_alone_when_nothing_found(self):
        with mock.patch("ssl.get_default_verify_paths",
                        return_value=self._paths("/missing")), \
                mock.patch.object(rb_tui.os.path, "isfile", return_value=False):
            rb_tui._ensure_ca_bundle()
        self.assertNotIn("SSL_CERT_FILE", os.environ)


if __name__ == "__main__":
    unittest.main()


class HttpJsonTest(unittest.TestCase):
    def test_rejects_file_scheme(self):
        with self.assertRaises(ValueError):
            api.http_json("file:///etc/passwd", "key")

    def test_sends_user_agent_not_python_urllib(self):
        from unittest import mock
        captured = {}

        class FakeResponse:
            def __enter__(self):
                return self

            def __exit__(self, *args):
                return False

            def read(self):
                return b'{"data": []}'

        def fake_urlopen(req, timeout=25):
            captured["headers"] = {k.lower(): v for k, v in req.header_items()}
            return FakeResponse()

        with mock.patch.object(api.urllib.request, "urlopen", fake_urlopen):
            api.http_json("https://x/v1/models", "key")
        self.assertTrue(captured["headers"]["user-agent"].startswith("rb-tui/"))


class KeyFileTest(unittest.TestCase):
    def test_unreadable_key_reference_returns_none(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = os.path.join(tmp, "key")
            with open(path, "wb") as f:
                f.write(b"\xff\xfe\x00")
            with mock.patch.object(api.debug, "warn") as warn:
                self.assertIsNone(api.api_key({"apiKey": f"{{file:{path}}}"}))
            warn.assert_called_once()

    def test_stored_key_ignores_binary_garbage(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = os.path.join(tmp, "key")
            with open(path, "wb") as f:
                f.write(b"\xff\xfe\x00")
            with mock.patch.object(utils, "stored_key_file", return_value=path):
                self.assertIsNone(utils.load_stored_key())


class FetchCatalogTest(unittest.TestCase):
    def test_ignores_malformed_entries(self):
        from unittest import mock
        payload = {"data": [
            {"id": "a", "owned_by": "x"},
            {"name": "no id"},
            None,
            {"id": ""},
            {"id": "b"},
        ]}
        with mock.patch.object(api, "http_json", return_value=payload):
            models, owned, err = api.fetch_catalog("https://x/v1", "k")
        self.assertEqual(models, ["a", "b"])
        self.assertEqual(owned, {"a": "x", "b": "unknown"})
        self.assertIsNone(err)


class ProbeBudgetTest(unittest.TestCase):
    def test_success_commits_budget(self):
        handler = mock.Mock()
        with mock.patch.object(commands, "reserve_probes", return_value=True), \
                mock.patch.object(cli.guard, "commit") as commit:
            cli._run_probe_command(3, ["m"], handler, "a", "b")
        handler.assert_called_once_with("a", "b")
        commit.assert_called_once_with(3, ["m"])

    def test_throttle_does_not_commit(self):
        def handler(*_args):
            raise ProbeThrottled("catalog_probe_detected")

        with mock.patch.object(commands, "reserve_probes", return_value=True), \
                mock.patch.object(commands, "handle_throttle"), \
                mock.patch.object(cli.guard, "commit") as commit:
            cli._run_probe_command(3, ["m"], handler, "a")
        commit.assert_not_called()


class ProbeCycleSkipTest(unittest.TestCase):
    def test_rate_limited_model_not_written_to_metrics(self):
        results = [("m", "SKIP", None, None, 0.1, 0, "", "rate_limited")]
        with mock.patch.object(commands.guard, "cooldown_status_line",
                               return_value=None), \
                mock.patch.object(commands.guard, "daily_remaining",
                                  return_value=10), \
                mock.patch.object(commands.guard, "clamp_budget",
                                  side_effect=lambda b: b), \
                mock.patch.object(commands.guard, "pick_targets",
                                  return_value=["m"]), \
                mock.patch.object(commands.guard, "commit") as commit, \
                mock.patch.object(commands, "probe_all", return_value=results), \
                mock.patch.object(commands, "load_metrics", return_value={}), \
                mock.patch.object(commands, "record_metric") as record, \
                mock.patch.object(commands, "save_metrics"), \
                mock.patch.object(commands.debug, "warn"), \
                mock.patch.object(commands.debug, "event"):
            got, throttled = commands.run_probe_cycle("a", "k", ["m"],
                                                      verbose=False)

        self.assertEqual(got, results)
        self.assertFalse(throttled)
        record.assert_not_called()
        # Бюджет списываем: запросы к API всё равно были.
        commit.assert_called_once_with(1, ["m"])
