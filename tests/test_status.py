import json
import os
import tempfile
import unittest
from datetime import datetime, timedelta, timezone
from unittest import mock

from rb_tui import config, status_page, sync, utils


def _read(path):
    with open(path, encoding="utf-8") as handle:
        return handle.read()


def _report(models, gateway="up", ok=True, error="", uptime=None):
    return status_page.StatusReport(
        ok=ok, error=error, gateway=gateway, uptime=uptime,
        models={
            mid: status_page.ModelStatus(
                model=mid,
                uptime=info.get("uptime"),
                state=info.get("state", "unknown"),
            )
            for mid, info in models.items()
        },
    )


class ParseJsonTest(unittest.TestCase):
    def test_flat_json_with_provider_prefix(self):
        text = json.dumps({
            "status": "ok",
            "uptime": 99.95,
            "models": {
                "reformboss/deepseek-v4-1-flash": {
                    "uptime": 99.8, "status": "operational",
                },
                "qwen-max": {"availability": "44%", "state": "down"},
            },
        })
        report = status_page.parse(
            text, ["deepseek-v4-1-flash", "qwen-max"],
        )
        self.assertTrue(report.ok)
        self.assertEqual(report.uptime, 99.95)
        self.assertEqual(report.models["deepseek-v4-1-flash"].uptime, 99.8)
        self.assertEqual(report.models["deepseek-v4-1-flash"].state, "up")
        self.assertEqual(report.models["qwen-max"].uptime, 44.0)
        self.assertEqual(report.models["qwen-max"].state, "down")

    def test_nested_data_and_ratio_uptime(self):
        text = json.dumps({
            "data": {
                "models": [
                    {"name": "qwen-max", "uptime_percentage": 0.97,
                     "status": "degraded"},
                ],
            },
        })
        report = status_page.parse(text, ["qwen-max"])
        item = report.models["qwen-max"]
        self.assertEqual(item.uptime, 97.0)
        self.assertEqual(item.state, "degraded")
        self.assertEqual(report.gateway, "degraded")

    def test_statuspage_components(self):
        text = json.dumps({
            "status": {"indicator": "minor"},
            "components": [
                {"name": "qwen-max", "status": "operational"},
                {"name": "kimi-k3", "status": "major_outage"},
            ],
        })
        report = status_page.parse(text, ["qwen-max", "kimi-k3"])
        self.assertEqual(report.gateway, "degraded")
        self.assertEqual(report.models["qwen-max"].state, "up")
        self.assertEqual(report.models["kimi-k3"].state, "down")
        self.assertIn("kimi-k3", status_page.down_models(report))

    def test_embedded_json_and_script_is_not_text(self):
        text = (
            '<html><script type="application/json">'
            '{"models":{"qwen-max":{"uptime":99,"status":"up"}}}'
            "</script><p>All systems operational</p></html>"
        )
        report = status_page.parse(text, ["qwen-max"])
        self.assertTrue(report.ok)
        self.assertEqual(report.models["qwen-max"].uptime, 99.0)
        self.assertEqual(report.gateway, "up")

    def test_model_status_does_not_override_gateway(self):
        text = json.dumps({
            "status": "operational",
            "models": {
                "qwen-max": {"uptime": 50, "status": "down"},
            },
        })
        report = status_page.parse(text, ["qwen-max"])
        self.assertEqual(report.gateway, "up")
        self.assertEqual(report.models["qwen-max"].state, "down")

    def test_low_uptime_and_missing_latency_stay_honest(self):
        report = status_page.parse_status_json({
            "overall": "up",
            "uptime": {"d24": 1, "h1": 1},
            "median_latency_ms": 1234,
            "models": [{
                "id": "qwen-max", "state": "up",
                "uptime_24h": 1, "uptime_1h": "1%",
            }],
        })
        self.assertEqual(report.uptime, 1.0)
        item = report.models["qwen-max"]
        self.assertEqual(item.uptime_24h, 1.0)
        self.assertEqual(item.uptime_1h, 1.0)
        self.assertIsNone(item.latency_ms)


class ParseTextTest(unittest.TestCase):
    def test_script_end_tag_with_attributes_is_stripped(self):
        # Браузер принимает `</script foo="bar">` как закрывающий тег. Такой
        # скрипт не должен попадать в видимый текст и подсовывать проценты.
        text = (
            "<script>var dead = 'qwen-max 0%';</script foo=\"bar\">"
            "<p>qwen-max 99% operational</p>"
        )
        report = status_page.parse(text, ["qwen-max"])
        self.assertEqual(report.models["qwen-max"].uptime, 99.0)
        self.assertEqual(report.models["qwen-max"].state, "up")

    def test_table_rows_take_their_own_percent(self):
        text = """
        <table>
          <tr><td>DeepSeek V4.1 Flash</td><td>99.9%</td><td>operational</td></tr>
          <tr><td>qwen-max</td><td>44%</td><td>down</td></tr>
        </table>
        """
        report = status_page.parse(
            text, ["deepseek-v4-1-flash", "qwen-max"],
        )
        self.assertEqual(report.models["deepseek-v4-1-flash"].uptime, 99.9)
        self.assertEqual(report.models["deepseek-v4-1-flash"].state, "up")
        self.assertEqual(report.models["qwen-max"].uptime, 44.0)
        self.assertEqual(report.models["qwen-max"].state, "down")
        self.assertEqual(report.gateway, "degraded")

    def test_russian_words(self):
        text = """
        <div>Все системы работают</div>
        <div>qwen-max доступна, 98,5%</div>
        """
        report = status_page.parse(text, ["qwen-max"])
        self.assertEqual(report.models["qwen-max"].uptime, 98.5)
        self.assertEqual(report.models["qwen-max"].state, "up")
        self.assertEqual(report.gateway, "up")

    def test_all_systems_phrase_without_models(self):
        report = status_page.parse("All systems operational", [])
        self.assertEqual(report.gateway, "up")
        self.assertEqual(report.models, {})

    def test_unknown_names_are_not_text_models(self):
        report = status_page.parse("<div>no models here</div>", [])
        self.assertEqual(report.models, {})
        self.assertEqual(report.gateway, "unknown")


class ParseMiscTest(unittest.TestCase):
    def test_empty_page_is_error(self):
        report = status_page.parse("")
        self.assertFalse(report.ok)
        self.assertIn("пуста", report.error)

    def test_invalid_uptime_is_ignored(self):
        report = status_page.parse(
            '{"models":{"qwen-max":{"uptime":250,"status":"up"}}}',
            ["qwen-max"],
        )
        self.assertTrue(report.ok)
        self.assertIsNone(report.models["qwen-max"].uptime)

    def test_roundtrip_dict(self):
        report = _report({"qwen-max": {"uptime": 91.25, "state": "up"}},
                         uptime=91.25)
        report.fetched_at = "2026-12-10T19:10:00+00:00"
        restored = status_page.StatusReport.from_dict(report.to_dict())
        self.assertEqual(restored.fetched_at, report.fetched_at)
        self.assertEqual(restored.uptime, 91.25)
        self.assertEqual(restored.models["qwen-max"].uptime, 91.25)
        self.assertEqual(restored.models["qwen-max"].state, "up")


class DueTest(unittest.TestCase):
    def setUp(self):
        self.now = datetime(2026, 12, 10, 19, 5, tzinfo=timezone.utc)

    def test_next_tick_is_aligned_to_ten_minutes(self):
        self.assertEqual(
            status_page.next_tick(now=self.now),
            datetime(2026, 12, 10, 19, 10, tzinfo=timezone.utc),
        )
        self.assertEqual(
            status_page.next_tick(now=self.now + timedelta(minutes=5)),
            datetime(2026, 12, 10, 19, 20, tzinfo=timezone.utc),
        )

    def test_next_tick_rolls_over_midnight(self):
        late = datetime(2026, 12, 10, 23, 59, tzinfo=timezone.utc)
        self.assertEqual(
            status_page.next_tick(now=late),
            datetime(2026, 12, 11, 0, 0, tzinfo=timezone.utc),
        )

    def test_same_bucket_is_not_due(self):
        report = status_page.StatusReport(
            fetched_at="2026-12-10T19:00:00+00:00", ok=True,
        )
        self.assertFalse(status_page.due(report, now=self.now))

    def test_new_bucket_is_due(self):
        report = status_page.StatusReport(
            fetched_at="2026-12-10T18:59:59+00:00", ok=True,
        )
        self.assertTrue(status_page.due(report, now=self.now))

    def test_missing_or_future_timestamp_is_due(self):
        self.assertTrue(status_page.due(None, now=self.now))
        future = status_page.StatusReport(
            fetched_at="2026-12-10T19:20:00+00:00", ok=True,
        )
        self.assertTrue(status_page.due(future, now=self.now))

    def test_failed_report_waits_for_next_bucket(self):
        report = status_page.StatusReport(
            fetched_at="2026-12-10T19:04:00+00:00", ok=False,
        )
        self.assertFalse(status_page.due(report, now=self.now))


class PlanTest(unittest.TestCase):
    def setUp(self):
        self.now = datetime(2026, 12, 10, 19, 10, tzinfo=timezone.utc)
        self.live = ["deepseek-v4-1-flash", "qwen-max"]

    def test_down_model_hides_after_grace(self):
        report = _report({
            "deepseek-v4-1-flash": {"uptime": 99.9, "state": "up"},
            "qwen-max": {"uptime": 10, "state": "down"},
        })
        state = {"qwen-max": {
            "since": (self.now - timedelta(hours=7)).isoformat(),
            "hidden": False,
        }}
        plan = status_page.plan(
            report, self.live, self.live, state=state, now=self.now,
            hide_after_hours=6,
        )
        self.assertEqual(plan["hide"], ["qwen-max"])
        self.assertTrue(plan["state"]["qwen-max"]["hidden"])

    def test_short_outage_does_not_hide(self):
        report = _report({
            "qwen-max": {"uptime": 10, "state": "down"},
        }, gateway="degraded")
        plan = status_page.plan(
            report, self.live, self.live, now=self.now, hide_after_hours=6,
        )
        self.assertEqual(plan["hide"], [])
        self.assertIn("qwen-max", plan["state"])
        self.assertFalse(plan["state"]["qwen-max"]["hidden"])

    def test_primary_model_is_never_hidden(self):
        report = _report({
            "deepseek-v4-1-flash": {"uptime": 5, "state": "down"},
            "qwen-max": {"uptime": 5, "state": "down"},
        })
        state = {
            mid: {"since": (self.now - timedelta(hours=9)).isoformat(),
                  "hidden": False}
            for mid in self.live
        }
        plan = status_page.plan(
            report, self.live, self.live, state=state, now=self.now,
            hide_after_hours=6,
        )
        self.assertEqual(plan["hide"], ["qwen-max"])

    def test_last_active_model_is_never_hidden(self):
        report = _report({"qwen-max": {"uptime": 5, "state": "down"}})
        plan = status_page.plan(
            report, ["qwen-max"], ["qwen-max"], now=self.now,
            hide_after_hours=0,
        )
        self.assertEqual(plan["hide"], [])

    def test_down_new_model_is_skipped(self):
        report = _report({
            "qwen-max": {"uptime": 5, "state": "down"},
            "deepseek-v4-1-flash": {"uptime": 99, "state": "up"},
        })
        plan = status_page.plan(
            report, ["deepseek-v4-1-flash", "qwen-max"],
            ["deepseek-v4-1-flash"], now=self.now, hide_after_hours=0,
        )
        self.assertEqual(plan["skip"], ["qwen-max"])
        self.assertEqual(plan["hide"], [])

    def test_hidden_model_comes_back_when_up(self):
        state = {"qwen-max": {
            "since": (self.now - timedelta(days=2)).isoformat(),
            "hidden": True,
        }}
        report = _report({"qwen-max": {"uptime": 99.9, "state": "up"}})
        plan = status_page.plan(
            report, self.live, ["deepseek-v4-1-flash"], state=state,
            now=self.now,
        )
        self.assertEqual(plan["restore"], ["qwen-max"])
        self.assertNotIn("qwen-max", plan["state"])

    def test_hidden_model_stays_when_degraded(self):
        state = {"qwen-max": {"since": self.now.isoformat(), "hidden": True}}
        report = _report({"qwen-max": {"uptime": 70, "state": "degraded"}})
        plan = status_page.plan(
            report, self.live, ["deepseek-v4-1-flash"], state=state,
            now=self.now,
        )
        self.assertEqual(plan["restore"], [])
        self.assertTrue(plan["state"]["qwen-max"]["hidden"])

    def test_failed_page_never_changes_config(self):
        state = {"qwen-max": {"since": "2026-12-01T00:00:00+00:00",
                              "hidden": True}}
        for report in (
            _report({}, ok=False, error="сеть"),
            _report({}, gateway="down"),
            None,
        ):
            plan = status_page.plan(
                report, self.live, self.live, state=state, now=self.now,
                hide_after_hours=0,
            )
            self.assertEqual(plan["hide"], [])
            self.assertEqual(plan["restore"], [])
            self.assertEqual(plan["skip"], [])
            self.assertEqual(plan["state"], state)

    def test_model_missing_from_page_is_forgotten(self):
        state = {"qwen-max": {"since": self.now.isoformat(), "hidden": False}}
        report = _report({
            "deepseek-v4-1-flash": {"uptime": 99, "state": "up"},
        })
        plan = status_page.plan(
            report, self.live, self.live, state=state, now=self.now,
        )
        self.assertNotIn("qwen-max", plan["state"])


class EnabledTest(unittest.TestCase):
    def test_flag_and_url(self):
        with mock.patch.dict(os.environ, {}, clear=True):
            self.assertTrue(status_page.enabled())
            self.assertEqual(status_page.url(), status_page.STATUS_URL)
        with mock.patch.dict(os.environ, {"RB_TUI_STATUS": "0"}):
            self.assertFalse(status_page.enabled())
        with mock.patch.dict(os.environ, {"RB_TUI_STATUS": "off"}):
            self.assertFalse(status_page.enabled())
        with mock.patch.dict(os.environ, {"RB_TUI_STATUS_URL": " "}):
            self.assertFalse(status_page.enabled())
        with mock.patch.dict(os.environ, {
            "RB_TUI_STATUS_URL": "https://example.test/status",
        }):
            self.assertEqual(status_page.url(), "https://example.test/status")


class RefreshTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.path = os.path.join(self.tmp.name, "status.json")
        self.hidden = os.path.join(self.tmp.name, "status-hidden.json")
        patchers = [
            mock.patch.object(status_page, "PATH", self.path),
            mock.patch.object(status_page, "HIDDEN_PATH", self.hidden),
            mock.patch.object(status_page, "_network_allowed", return_value=True),
        ]
        for patcher in patchers:
            patcher.start()
            self.addCleanup(patcher.stop)

    def test_refresh_saves_report(self):
        report = status_page.parse(
            '{"models":{"qwen-max":{"uptime":98,"status":"up"}}}',
            known_models=["qwen-max"],
        )
        now = datetime(2026, 12, 10, 19, 10, tzinfo=timezone.utc)
        with mock.patch.object(status_page, "fetch_report",
                               return_value=(report, None)):
            report = status_page.refresh_if_due(
                force=True, now=now, known_models=["qwen-max"],
            )
        self.assertIsNotNone(report)
        self.assertTrue(report.ok)
        self.assertEqual(report.fetched_at, now.isoformat(timespec="seconds"))
        cached = status_page.load()
        self.assertEqual(cached.models["qwen-max"].uptime, 98.0)

    def test_failure_keeps_last_known_models(self):
        report = status_page.parse(
            '{"models":{"qwen-max":{"uptime":98,"status":"up"}}}',
            known_models=["qwen-max"],
        )
        now = datetime(2026, 12, 10, 19, 10, tzinfo=timezone.utc)
        with mock.patch.object(status_page, "fetch_report",
                               return_value=(report, None)):
            status_page.refresh_if_due(force=True, now=now,
                                       known_models=["qwen-max"])
        with mock.patch.object(
            status_page, "fetch_report", return_value=(None, "сеть: timeout"),
        ):
            report = status_page.refresh_if_due(
                force=True, now=now + timedelta(minutes=10),
                known_models=["qwen-max"],
            )
        self.assertFalse(report.ok)
        self.assertIn("timeout", report.error)
        self.assertEqual(report.models["qwen-max"].uptime, 98.0)

    def test_fetch_report_passes_known_models_to_html(self):
        html = ("<table><tr><td>Qwen Max</td><td>97%</td>"
                "<td>operational</td></tr></table>")
        with mock.patch.object(status_page, "fetch_status_json",
                               return_value=(None, None, "HTTP 503")), \
                mock.patch.object(status_page, "fetch",
                                  return_value=(html, None)):
            report, error = status_page.fetch_report(known_models=["qwen-max"])
        self.assertIsNone(error)
        self.assertEqual(report.source, "html")
        item = report.models["qwen-max"]
        self.assertEqual(item.uptime, 97.0)
        self.assertEqual(item.state, "up")

    def test_network_is_skipped_under_tests(self):
        with mock.patch.object(status_page, "_network_allowed",
                               return_value=False):
            self.assertIsNone(status_page.refresh_if_due(force=True))

    def test_saved_hidden_state_roundtrip(self):
        state = {"qwen-max": {"since": "2026-12-10T19:10:00+00:00",
                              "hidden": True}}
        self.assertTrue(status_page.save_hidden(state))
        self.assertEqual(status_page.load_hidden(), state)


BASE_CONFIG = """{
  // чужой провайдер не трогаем
  "providers": {
    "other": {
      "models": {
        "wrong-model": { "name": "Wrong" }
      }
    },
    "reformboss": {
      "models": {
        "deepseek-v4-1-flash": { "name": "DeepSeek V4.1 Flash" },
        "qwen-max": { "name": "Qwen Max" }
      }
    }
  },
  "model": "reformboss/qwen-max"
}
"""


class EditRestoreTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.path = os.path.join(self.tmp.name, "opencode.json")
        with open(self.path, "w", encoding="utf-8") as handle:
            handle.write(BASE_CONFIG)
        patchers = [
            mock.patch.object(utils, "CONFIG", self.path),
            mock.patch.object(config, "read_raw", lambda: _read(self.path)),
            mock.patch.object(config, "backup_config", return_value="bak"),
        ]
        for patcher in patchers:
            patcher.start()
            self.addCleanup(patcher.stop)

    def read(self):
        with open(self.path, encoding="utf-8") as handle:
            return handle.read()

    def test_hide_note_per_model_and_restore(self):
        ok, _ = config.apply_edits(
            [], ["qwen-max"], [], "10.12.2026",
            notes={"qwen-max": ("недоступна по статусу с", "10.12.2026")},
        )
        self.assertTrue(ok)
        text = self.read()
        self.assertIn("// недоступна по статусу с 10.12.2026", text)
        self.assertIn("// чужой провайдер не трогаем", text)
        self.assertTrue(utils.parse_ok(text))

        ok, _ = config.apply_edits(
            ["qwen-max"], [], [], "10.12.2026", restore=["qwen-max"],
        )
        self.assertTrue(ok)
        text = self.read()
        self.assertNotIn("недоступна по статусу", text)
        self.assertNotIn("// \"qwen-max\"", text)
        self.assertTrue(utils.parse_ok(text))
        _, _, models = config.load_config()
        self.assertIn("qwen-max", models)
        self.assertIn("deepseek-v4-1-flash", models)

    def test_restore_multiline_entry(self):
        raw = self.read().replace(
            '"qwen-max": { "name": "Qwen Max" }',
            '"qwen-max": {\n          "name": "Qwen Max"\n        }',
        )
        with open(self.path, "w", encoding="utf-8") as handle:
            handle.write(raw)
        ok, _ = config.apply_edits([], ["qwen-max"], [], "10.12.2026")
        self.assertTrue(ok)
        ok, _ = config.apply_edits(
            ["qwen-max"], [], [], "10.12.2026", restore=["qwen-max"],
        )
        self.assertTrue(ok)
        self.assertTrue(utils.parse_ok(self.read()))
        _, _, models = config.load_config()
        self.assertIn("qwen-max", models)

    def test_restore_without_comment_is_noop(self):
        ok, msg = config.apply_edits(
            [], [], [], "10.12.2026", restore=["qwen-max"],
        )
        self.assertFalse(ok)
        self.assertEqual(msg, "нечего менять")


class SyncStatusTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.config_path = os.path.join(self.tmp.name, "opencode.json")
        with open(self.config_path, "w", encoding="utf-8") as handle:
            handle.write(BASE_CONFIG)
        patchers = [
            mock.patch.object(sync, "STATE", os.path.join(self.tmp.name, "state.json")),
            mock.patch.object(sync, "MISSING", os.path.join(self.tmp.name, "missing.json")),
            mock.patch.object(sync, "LOG", os.path.join(self.tmp.name, "sync.log")),
            mock.patch.object(sync, "apply_edits", return_value=(True, "bak")),
            mock.patch.object(sync, "log_auto"),
            mock.patch.object(sync, "auto_cleanup"),
            mock.patch.object(sync, "known_dead", return_value=[]),
            mock.patch.object(sync, "read_raw",
                              lambda: _read(self.config_path)),
            mock.patch.object(status_page, "PATH",
                              os.path.join(self.tmp.name, "status.json")),
            mock.patch.object(status_page, "HIDDEN_PATH",
                              os.path.join(self.tmp.name, "status-hidden.json")),
        ]
        for patcher in patchers:
            patcher.start()
            self.addCleanup(patcher.stop)
        self.live = ["deepseek-v4-1-flash", "qwen-max"]
        self.cfg = ["deepseek-v4-1-flash", "qwen-max"]

    def _patch_report(self, report):
        patcher = mock.patch.object(
            sync.status_page, "refresh_if_due", return_value=report,
        )
        patcher.start()
        self.addCleanup(patcher.stop)

    def test_down_model_is_commented_with_status_note(self):
        self._patch_report(_report({
            "deepseek-v4-1-flash": {"uptime": 99, "state": "up"},
            "qwen-max": {"uptime": 5, "state": "down"},
        }))
        with mock.patch.dict(os.environ,
                             {"REFORMBOSS_STATUS_HIDE_AFTER_HOURS": "0"}):
            self.assertTrue(sync.auto_sync([], [], self.live))
        kwargs = sync.apply_edits.call_args.kwargs
        self.assertIn("qwen-max", kwargs["comment_out"])
        self.assertEqual(
            kwargs["notes"]["qwen-max"][0], "недоступна по статусу с",
        )
        self.assertNotIn("qwen-max", kwargs["refs"][0])
        self.assertEqual(
            sync.apply_edits.call_args.kwargs["restore"], [],
        )

    def test_unreachable_page_changes_nothing(self):
        self._patch_report(None)
        with mock.patch.dict(os.environ,
                             {"REFORMBOSS_STATUS_HIDE_AFTER_HOURS": "0"}):
            self.assertTrue(sync.auto_sync([], [], self.live))
        sync.apply_edits.assert_not_called()

    def test_gateway_down_changes_nothing(self):
        self._patch_report(_report({
            "qwen-max": {"uptime": 1, "state": "down"},
        }, gateway="down"))
        with mock.patch.dict(os.environ,
                             {"REFORMBOSS_STATUS_HIDE_AFTER_HOURS": "0"}):
            self.assertTrue(sync.auto_sync([], [], self.live))
        sync.apply_edits.assert_not_called()

    def test_down_new_model_is_not_added(self):
        live = ["deepseek-v4-1-flash", "new-up", "new-down"]
        self._patch_report(_report({
            "deepseek-v4-1-flash": {"uptime": 99, "state": "up"},
            "new-up": {"uptime": 99, "state": "up"},
            "new-down": {"uptime": 1, "state": "down"},
        }))
        self.assertTrue(sync.auto_sync(["new-up", "new-down"], [], live))
        kwargs = sync.apply_edits.call_args.kwargs
        self.assertEqual(kwargs["adds"], ["new-up"])
        self.assertNotIn("new-down", kwargs["adds"])

    def test_hidden_model_is_restored_when_up(self):
        status_page.save_hidden({
            "qwen-max": {"since": "2026-12-01T00:00:00+00:00",
                         "hidden": True},
        })
        self._patch_report(_report({
            "deepseek-v4-1-flash": {"uptime": 99, "state": "up"},
            "qwen-max": {"uptime": 99, "state": "up"},
        }))
        self.assertTrue(sync.auto_sync(["qwen-max"], [], self.live))
        kwargs = sync.apply_edits.call_args.kwargs
        self.assertIn("qwen-max", kwargs["adds"])
        self.assertEqual(kwargs["restore"], ["qwen-max"])
        self.assertEqual(status_page.load_hidden(), {})

    def test_state_is_not_saved_when_edit_fails(self):
        status_page.save_hidden({
            "qwen-max": {"since": "2026-12-01T00:00:00+00:00",
                         "hidden": True},
        })
        self._patch_report(_report({
            "deepseek-v4-1-flash": {"uptime": 99, "state": "up"},
            "qwen-max": {"uptime": 99, "state": "up"},
        }))
        sync.apply_edits.return_value = (False, "сломано")
        with mock.patch.object(status_page, "save_hidden") as save:
            self.assertFalse(sync.auto_sync(["qwen-max"], [], self.live))
        save.assert_not_called()

    def test_best_model_is_selected_automatically(self):
        self._patch_report(_report({
            "deepseek-v4-1-flash": {"uptime": 96.6, "state": "up"},
            "qwen-max": {"uptime": 80.0, "state": "up"},
        }))
        self.assertTrue(sync.auto_sync([], [], self.live))
        kwargs = sync.apply_edits.call_args.kwargs
        self.assertEqual(kwargs["refs"][1], "deepseek-v4-1-flash")
        self.assertTrue(kwargs["force_refs"])

    def test_auto_selection_can_be_disabled(self):
        self._patch_report(_report({
            "deepseek-v4-1-flash": {"uptime": 96.6, "state": "up"},
            "qwen-max": {"uptime": 80.0, "state": "up"},
        }))
        with mock.patch.dict(os.environ, {"REFORMBOSS_AUTO_MODEL": "0"}):
            self.assertTrue(sync.auto_sync([], [], self.live))
        sync.apply_edits.assert_not_called()


if __name__ == "__main__":
    unittest.main()
