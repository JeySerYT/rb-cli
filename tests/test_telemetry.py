"""Телеметрия: что уходит наружу, что остаётся локально и как её выключить."""
from rb_tui import settings, telemetry
from unittest import mock
import io
import json
import os
import tempfile
import unittest
import urllib.error
import urllib.request


class TelemetryTestBase(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.queue = os.path.join(self.tmp.name, "telemetry.jsonl")
        for patcher in (
            mock.patch.object(telemetry, "PATH", self.queue),
            mock.patch.object(telemetry, "ID_PATH",
                              os.path.join(self.tmp.name, "install-id")),
            mock.patch.object(telemetry, "NOTICE_PATH",
                              os.path.join(self.tmp.name, "notice")),
            mock.patch.object(settings, "PATH",
                              os.path.join(self.tmp.name, "settings.json")),
            mock.patch.dict(os.environ, {"RB_TUI_TELEMETRY": "",
                                        "RB_TUI_TELEMETRY_ENDPOINT": "",
                                        "RB_TUI_TELEMETRY_SILENT": ""}),
        ):
            patcher.start()
            self.addCleanup(patcher.stop)

    def lines(self):
        with io.open(self.queue, encoding="utf-8") as f:
            return [json.loads(line) for line in f if line.strip()]


class EnabledTest(TelemetryTestBase):
    def test_on_by_default_but_sends_nowhere(self):
        self.assertTrue(telemetry.enabled())
        self.assertEqual(telemetry.endpoint(), "")
        sent, msg = telemetry.flush()
        self.assertEqual(sent, 0)
        self.assertIn("адрес", msg)

    def test_env_endpoint_overrides_settings(self):
        settings.set_value("telemetry_endpoint", "https://from-settings.example")
        with mock.patch.dict(os.environ, {
                "RB_TUI_TELEMETRY_ENDPOINT": " https://from-env.example "}):
            self.assertEqual(telemetry.endpoint(), "https://from-env.example")
        self.assertEqual(telemetry.endpoint(), "https://from-settings.example")

    def test_env_switch(self):
        for value in ("0", "false", "OFF", "нет"):
            with mock.patch.dict(os.environ, {"RB_TUI_TELEMETRY": value}):
                self.assertFalse(telemetry.enabled(), value)
                self.assertFalse(telemetry.record("cli", command="sync"))
        with mock.patch.dict(os.environ, {"RB_TUI_TELEMETRY": "1"}):
            self.assertTrue(telemetry.enabled())

    def test_settings_switch(self):
        settings.set_value("telemetry_enabled", "false")
        self.assertFalse(telemetry.enabled())
        self.assertFalse(telemetry.record("cli", command="sync"))
        self.assertEqual(telemetry.pending(), 0)

    def test_flag_beats_settings_and_env(self):
        with mock.patch.dict(os.environ, {"RB_TUI_TELEMETRY": "1"}):
            self.assertFalse(telemetry.enabled(no_telemetry=True))
            self.assertFalse(telemetry.record("cli", command="sync",
                                              no_telemetry=True))

    def test_settings_off_skips_queue_entirely(self):
        settings.set_value("telemetry_enabled", "off")
        self.assertFalse(telemetry.record("probe", model="gpt-5", status="OK"))
        self.assertFalse(os.path.exists(self.queue))


class RecordTest(TelemetryTestBase):
    def test_probe_event_has_numbers_only(self):
        self.assertTrue(telemetry.record("probe", model="gpt-5", status="OK",
                                        ttft=0.42, tps=31.5, total=1.2,
                                        tokens=38))
        event, = self.lines()
        self.assertEqual(event["kind"], "probe")
        self.assertEqual(event["model"], "gpt-5")
        self.assertEqual(event["tps"], 31.5)
        for key in ("ts", "v", "os", "py", "bin"):
            self.assertIn(key, event)

    def test_secrets_and_texts_are_dropped(self):
        telemetry.record("probe", model="gpt-5", status="ERR",
                         msg="401 from https://gw/v1?key=sk-SECRET",
                         key="sk-SECRET", base_url="https://u:p@gw/v1",
                         path="C:/Users/x/opencode.json", prompt="привет")
        event, = self.lines()
        self.assertEqual(sorted(event), ["bin", "kind", "model", "os", "py",
                                        "status", "ts", "v"])
        with io.open(self.queue, encoding="utf-8") as f:
            text = f.read()
        self.assertNotIn("SECRET", text)
        self.assertNotIn("u:p@", text)
        self.assertNotIn("привет", text)
    def test_cli_event_keeps_command_name(self):
        telemetry.record("cli", command="stats", mode="src")
        event, = self.lines()
        self.assertEqual((event["kind"], event["command"]), ("cli", "stats"))

    def test_unknown_kind_records_base_only(self):
        telemetry.record("webhook", url="https://hooks.slack.com/SECRET")
        event, = self.lines()
        self.assertEqual(event["kind"], "webhook")
        self.assertNotIn("url", event)

    def test_long_and_multiline_strings_are_clipped(self):
        telemetry.record("cli", command="x" * 500 + "\nвторая строка")
        event, = self.lines()
        self.assertEqual(len(event["command"]), telemetry.MAX_TEXT)
        self.assertNotIn("\n", event["command"])

    def test_bad_numbers_are_dropped(self):
        telemetry.record("probe", model="m", status="OK",
                         ttft=float("nan"), tps=-1, total=1e12, tokens="12",
                         chars=True)
        event, = self.lines()
        for key in ("ttft", "tps", "total", "tokens", "chars"):
            self.assertNotIn(key, event)

    def test_none_values_are_skipped(self):
        telemetry.record("probe", model="m", status="OK", ttft=None, tps=None)
        event, = self.lines()
        self.assertNotIn("ttft", event)
        self.assertNotIn("tps", event)

    def test_queue_is_capped(self):
        for i in range(telemetry.MAX_EVENTS + 30):
            telemetry.record("cli", command=f"c{i}")
        items = telemetry.events()
        self.assertEqual(len(items), telemetry.MAX_EVENTS)
        self.assertEqual(items[-1]["command"], f"c{telemetry.MAX_EVENTS + 29}")
        self.assertEqual(items[0]["command"], "c30")

    def test_broken_queue_does_not_break_command(self):
        with mock.patch.object(telemetry.utils, "append_jsonl",
                               side_effect=OSError("диск полон")):
            self.assertFalse(telemetry.record("cli", command="sync"))


class InstallIdTest(TelemetryTestBase):
    def test_stable_and_hashed(self):
        first = telemetry.install_id()
        self.assertEqual(first, telemetry.install_id())
        self.assertEqual(len(first), 16)
        with io.open(telemetry.ID_PATH, encoding="utf-8") as f:
            raw = f.read().strip()
        self.assertNotEqual(first, raw)
        self.assertNotIn(raw, first)

    def test_missing_id_is_created(self):
        if os.path.exists(telemetry.ID_PATH):
            os.unlink(telemetry.ID_PATH)
        self.assertTrue(telemetry.install_id())
        self.assertTrue(os.path.exists(telemetry.ID_PATH))


class QueueReadTest(TelemetryTestBase):
    def test_corrupt_lines_are_skipped_with_warning(self):
        telemetry.record("cli", command="sync")
        with io.open(self.queue, "a", encoding="utf-8") as f:
            f.write("{битый json\n")
        with mock.patch.object(telemetry.debug, "warn") as warn:
            items = telemetry.events()
        self.assertEqual(len(items), 1)
        self.assertTrue(warn.called)

    def test_missing_queue_is_empty(self):
        self.assertEqual(telemetry.events(), [])
        self.assertEqual(telemetry.pending(), 0)

    def test_clear_and_dump(self):
        telemetry.record("cli", command="sync")
        telemetry.record("probe", model="m", status="OK", tps=2)
        text = telemetry.dump_text()
        self.assertIn("событий в очереди: 2", text)
        self.assertIn("cli 1", text)
        self.assertIn("probe 1", text)
        self.assertIn("адрес отправки: не задан", text)
        self.assertTrue(telemetry.clear())
        self.assertEqual(telemetry.pending(), 0)
        self.assertIn("очередь пуста", telemetry.dump_text())

    def test_dump_shows_endpoint_and_off_switch(self):
        settings.set_value("telemetry_endpoint", "https://collector.example/v1")
        settings.set_value("telemetry_enabled", "false")
        text = telemetry.dump_text()
        self.assertIn("выключена", text)
        self.assertIn("https://collector.example/v1", text)
        self.assertIn("telemetry_enabled=false", text)


class FlushTest(TelemetryTestBase):
    def endpoint(self):
        settings.set_value("telemetry_endpoint", "https://collector.example/v1")

    def test_no_endpoint_means_no_request(self):
        telemetry.record("cli", command="sync")
        with mock.patch.object(urllib.request, "urlopen") as urlopen:
            sent, msg = telemetry.flush()
        self.assertEqual(sent, 0)
        urlopen.assert_not_called()
        self.assertEqual(telemetry.pending(), 1)

    def test_disabled_means_no_request(self):
        self.endpoint()
        settings.set_value("telemetry_enabled", "false")
        telemetry.record("cli", command="sync")
        with mock.patch.object(urllib.request, "urlopen") as urlopen:
            sent, _ = telemetry.flush()
        self.assertEqual(sent, 0)
        urlopen.assert_not_called()

    def test_success_sends_batch_and_keeps_the_rest(self):
        self.endpoint()
        for i in range(3):
            telemetry.record("cli", command=f"c{i}")
        seen = {}

        class Response:
            def __enter__(self):
                return self

            def __exit__(self, *exc):
                return False

            def read(self):
                return b"{}"

        def fake_urlopen(request, timeout=None):
            seen["url"] = request.full_url
            seen["payload"] = json.loads(request.data.decode("utf-8"))
            seen["timeout"] = timeout
            # событие, пришедшее пока шла отправка, не должно потеряться
            telemetry.record("cli", command="во время отправки")
            return Response()

        with mock.patch.object(urllib.request, "urlopen", fake_urlopen):
            sent, msg = telemetry.flush()
        self.assertEqual(sent, 3)
        self.assertIn("отправлено 3", msg)
        self.assertEqual(seen["url"], "https://collector.example/v1")
        self.assertEqual(seen["timeout"], 5)
        self.assertEqual(len(seen["payload"]["events"]), 3)
        self.assertEqual(len(seen["payload"]["install"]), 16)
        left = telemetry.events()
        self.assertEqual([e["command"] for e in left], ["во время отправки"])

    def test_batch_is_limited(self):
        self.endpoint()
        for i in range(telemetry.MAX_BATCH + 5):
            telemetry.record("cli", command=f"c{i}")
        captured = {}

        class Response:
            def __enter__(self):
                return self

            def __exit__(self, *exc):
                return False

            def read(self):
                captured["payload"] = b"{}"
                return b"{}"

        def fake_urlopen(request, timeout=None):
            captured["events"] = json.loads(request.data.decode())["events"]
            return Response()

        with mock.patch.object(urllib.request, "urlopen", fake_urlopen):
            sent, _ = telemetry.flush()
        self.assertEqual(len(captured["events"]), telemetry.MAX_BATCH)
        self.assertEqual(sent, telemetry.MAX_BATCH)
        self.assertEqual(telemetry.pending(), 5)

    def test_network_failure_keeps_queue(self):
        self.endpoint()
        telemetry.record("cli", command="sync")
        with mock.patch.object(urllib.request, "urlopen",
                               side_effect=urllib.error.URLError("нет сети")), \
                mock.patch.object(telemetry.debug, "warn") as warn:
            sent, msg = telemetry.flush()
        self.assertEqual(sent, 0)
        self.assertIn("не удалась", msg)
        self.assertTrue(warn.called)
        self.assertEqual(telemetry.pending(), 1)

    def test_bad_endpoint_is_reported(self):
        settings.set_value("telemetry_endpoint", "ftp://collector/x")
        telemetry.record("cli", command="sync")
        with mock.patch.object(urllib.request, "urlopen") as urlopen:
            sent, msg = telemetry.flush()
        self.assertEqual(sent, 0)
        urlopen.assert_not_called()
        self.assertEqual(telemetry.pending(), 1)

    def test_async_does_nothing_without_endpoint(self):
        telemetry.record("cli", command="sync")
        self.assertIsNone(telemetry.flush_async())

    def test_async_uses_background_thread(self):
        self.endpoint()
        telemetry.record("cli", command="sync")
        with mock.patch.object(telemetry, "flush", return_value=(1, "ok")) as flush:
            thread = telemetry.flush_async()
            self.assertIsNotNone(thread)
            thread.join(timeout=5)
        flush.assert_called_once()
        self.assertTrue(thread.daemon)


class NoticeTest(TelemetryTestBase):
    def test_shown_once(self):
        self.assertTrue(telemetry.notice_once())
        self.assertFalse(telemetry.notice_once())
        self.assertTrue(os.path.exists(telemetry.NOTICE_PATH))

    def test_text_names_the_off_switch(self):
        text = telemetry.notice_text()
        self.assertIn("telemetry_enabled=false", text)
        self.assertIn("telemetry_endpoint", text)

    def test_silent_env_suppresses_notice(self):
        with mock.patch.dict(os.environ, {"RB_TUI_TELEMETRY_SILENT": "1"}):
            self.assertFalse(telemetry.notice_once())
        self.assertFalse(os.path.exists(telemetry.NOTICE_PATH))


if __name__ == "__main__":
    unittest.main()
