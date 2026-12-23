import json
import os
import unittest
from unittest import mock

from rb_tui import picker, status_page


def _report(models, gateway="up"):
    return status_page.StatusReport(
        ok=True, gateway=gateway, uptime=90.0,
        models={
            mid: status_page.ModelStatus(
                model=mid,
                state=info.get("state", "up"),
                uptime=info.get("uptime"),
                uptime_1h=info.get("uptime_1h"),
                uptime_24h=info.get("uptime_24h"),
                latency_ms=info.get("latency_ms"),
                tps=info.get("tps"),
                probe_forbidden=info.get("forbidden", False),
            )
            for mid, info in models.items()
        },
    )


class StatusJsonTest(unittest.TestCase):
    def test_status_payload_is_parsed(self):
        payload = {
            "updated": 1797081343,
            "overall": "outage",
            "median_latency_ms": 7251,
            "uptime": {"h1": 16.7, "d24": 16.2},
            "models": [
                {"id": "deepseek-v4.1-flash", "state": "up",
                 "uptime_1h": 100.0, "uptime_24h": 92.3, "latency_ms": 3304},
                {"id": "qwen-max", "state": "down", "uptime_1h": 0.0,
                 "uptime_24h": 0.0, "latency_ms": None},
                {"id": "gpt-6.2-astra", "state": "unknown",
                 "probe_forbidden": True, "uptime_24h": 0.0},
            ],
        }
        report = status_page.parse_status_json(payload)
        self.assertTrue(report.ok)
        self.assertEqual(report.gateway, "down")
        self.assertEqual(report.uptime, 16.2)
        self.assertEqual(report.updated, 1797081343)
        deepseek = report.models["deepseek-v4.1-flash"]
        self.assertEqual(deepseek.state, "up")
        self.assertEqual(deepseek.uptime, 92.3)
        self.assertEqual(deepseek.tps, None)
        # Запрет пробы - не сбой модели: не скрываем и не считаем мёртвой.
        forbidden = report.models["gpt-6.2-astra"]
        self.assertTrue(forbidden.probe_forbidden)
        self.assertEqual(forbidden.state, "unknown")
        self.assertIsNone(forbidden.uptime)
        self.assertFalse(status_page.is_down(forbidden))

    def test_usage_payload_merges_speed(self):
        report = _report({
            "deepseek-v4.1-flash-1017": {"uptime": 96.6, "tps": None},
        })
        usage = {
            "totals": {"tps_1h": 9.0, "success_1h": 66.3},
            "models": {
                "deepseek-v4.1-flash-1017": {
                    "tps_1h": 26.3, "requests_7d": 410486,
                },
                "ignored": {"tps_1h": 5.0},
            },
        }
        status_page.merge_usage(report, status_page.parse_usage_json(usage),
                                totals=usage["totals"])
        item = report.models["deepseek-v4.1-flash-1017"]
        self.assertEqual(item.tps, 26.3)
        self.assertEqual(item.requests_7d, 410486)
        self.assertEqual(report.tps, 9.0)
        self.assertEqual(report.success_1h, 66.3)
        self.assertNotIn("ignored", report.models)

    def test_api_urls_are_root_based(self):
        with mock.patch.dict(os.environ, {
            "RB_TUI_STATUS_URL": "https://example.test/status?x=1",
        }):
            self.assertEqual(
                status_page._api_url(status_page.STATUS_JSON_PATH),
                "https://example.test/api/status.json",
            )
            self.assertEqual(
                status_page._api_url(status_page.USAGE_JSON_PATH),
                "https://example.test/api/usage.json",
            )


class PickerTest(unittest.TestCase):
    def test_deepseek_snapshot_wins_when_up(self):
        models = ["deepseek-v4.1-flash", "deepseek-v4.1-flash-1017",
                  "claude-opus-5-5", "kimi-k3"]
        report = _report({
            "deepseek-v4.1-flash": {"uptime": 92.3, "tps": 20.2,
                                    "latency_ms": 3304},
            "deepseek-v4.1-flash-1017": {"uptime": 96.6, "tps": 26.3,
                                         "latency_ms": 2303},
            "claude-opus-5-5": {"uptime": 82.9, "tps": 19.4,
                                "latency_ms": 8946},
            "kimi-k3": {"uptime": 80.8, "tps": 22.6, "latency_ms": 3339},
        })
        primary, small = picker.choose(models, report)
        self.assertEqual(primary, "deepseek-v4.1-flash-1017")
        self.assertEqual(small, "deepseek-v4.1-flash-1017")

    def test_down_and_forbidden_are_never_chosen(self):
        models = ["deepseek-v4-pro", "deepseek-v4.1-flash",
                  "claude-opus-5-5"]
        report = _report({
            "deepseek-v4-pro": {"state": "down", "uptime": 0.7},
            "deepseek-v4.1-flash": {"state": "unknown", "uptime": 0,
                                    "forbidden": True},
            "claude-opus-5-5": {"uptime": 82.9, "tps": 19.4,
                                "latency_ms": 8946},
        })
        primary, _small = picker.choose(models, report)
        self.assertEqual(primary, "claude-opus-5-5")

    def test_fallback_when_deepseek_down(self):
        models = ["deepseek-v4.1-flash", "claude-opus-5-5", "gpt-6.2-astra"]
        report = _report({
            "deepseek-v4.1-flash": {"state": "down", "uptime": 0},
            "claude-opus-5-5": {"uptime": 82.9, "tps": 19.4},
            "gpt-6.2-astra": {"uptime": 95.0, "tps": 12.0, "latency_ms": 9000},
        })
        primary, _small = picker.choose(models, report)
        self.assertEqual(primary, "claude-opus-5-5")

    def test_speed_breaks_tie_inside_family(self):
        models = ["deepseek-v4-flash", "deepseek-v4.1-flash"]
        report = _report({
            "deepseek-v4-flash": {"uptime": 90.0, "tps": 8.0},
            "deepseek-v4.1-flash": {"uptime": 90.0, "tps": 30.0},
        })
        primary, _small = picker.choose(models, report)
        self.assertEqual(primary, "deepseek-v4.1-flash")

    def test_all_down_returns_none(self):
        models = ["deepseek-v4.1-flash", "qwen-max"]
        report = _report({
            "deepseek-v4.1-flash": {"state": "down", "uptime": 0},
            "qwen-max": {"state": "down", "uptime": 0},
        })
        self.assertEqual(picker.choose(models, report), (None, None))

    def test_env_pin_overrides_selection(self):
        models = ["deepseek-v4.1-flash-1017", "kimi-k3"]
        report = _report({
            "deepseek-v4.1-flash-1017": {"uptime": 96.6, "tps": 26.3},
            "kimi-k3": {"uptime": 80.8, "tps": 22.6},
        })
        with mock.patch.dict(os.environ, {
            "REFORMBOSS_MODEL": "reformboss/kimi-k3",
        }):
            primary, _small = picker.choose(models, report)
        self.assertEqual(primary, "kimi-k3")

    def test_env_pin_ignores_dead_or_forbidden_model(self):
        models = ["deepseek-v4.1-flash-1017", "kimi-k3", "qwen-max"]
        report = _report({
            "deepseek-v4.1-flash-1017": {"state": "down", "uptime": 0},
            "kimi-k3": {"state": "unknown", "uptime": 0, "forbidden": True},
            "qwen-max": {"uptime": 80.0, "tps": 10.0},
        })
        with mock.patch.dict(os.environ, {
            "REFORMBOSS_MODEL": "deepseek-v4.1-flash-1017",
            "REFORMBOSS_SMALL_MODEL": "kimi-k3",
        }):
            primary, small = picker.choose(models, report)
        self.assertEqual(primary, "qwen-max")
        self.assertEqual(small, "qwen-max")

    def test_explain_marks_down_models(self):
        report = _report({
            "deepseek-v4.1-flash": {"state": "down", "uptime": 0},
            "kimi-k3": {"uptime": 80.8, "tps": 22.6},
        })
        lines = picker.explain(
            ["deepseek-v4.1-flash", "kimi-k3"], report, limit=5,
            include_down=True,
        )
        self.assertTrue(lines)
        self.assertIn("kimi-k3", lines[0])
        self.assertIn("deepseek-v4.1-flash", lines[1])


class PickerIntakeTest(unittest.TestCase):
    def test_models_can_be_dicts(self):
        models = [{"id": "kimi-k3"}, {"id": "deepseek-v4.1-flash"}]
        report = _report({
            "deepseek-v4.1-flash": {"uptime": 99.0, "tps": 20.0},
            "kimi-k3": {"uptime": 99.0, "tps": 20.0},
        })
        self.assertEqual(picker.choose(models, report)[0],
                         "deepseek-v4.1-flash")

    def test_json_roundtrip_keeps_new_fields(self):
        item = status_page.ModelStatus(
            model="deepseek-v4.1-flash", state="up", uptime=92.3,
            uptime_1h=100.0, uptime_24h=92.3, latency_ms=3304, tps=20.2,
            requests_7d=149831,
        )
        restored = status_page.ModelStatus.from_dict(
            "deepseek-v4.1-flash", json.loads(json.dumps(item.to_dict())),
        )
        self.assertEqual(restored.uptime, 92.3)
        self.assertEqual(restored.uptime_1h, 100.0)
        self.assertEqual(restored.latency_ms, 3304)
        self.assertEqual(restored.tps, 20.2)
        self.assertEqual(restored.requests_7d, 149831)


if __name__ == "__main__":
    unittest.main()
