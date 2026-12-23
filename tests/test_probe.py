from datetime import datetime
from rb_tui import alerts, metrics
from rb_tui import guard
from rb_tui import metrics
from rb_tui import probe
from rb_tui import settings, telemetry
from unittest import mock
import io
import json
import os
import tempfile
import unittest
import urllib.error


OK = ("OK", 0.5, 0.6, 0.9, 3, "", "")


class ThrottleDetectionTest(unittest.TestCase):
    def test_known_protection_errors(self):
        for msg in (
            "catalog_probe_detected",
            "token_concurrency_limit",
            "HTTP 429",
            "rate limit exceeded",
            "too many requests",
            "temporarily blocked",
        ):
            self.assertTrue(probe.is_throttle_error(msg), msg)

    def test_regular_errors_are_not_throttle(self):
        for msg in ("no_channel_for_model", "HTTP 500", "timeout", ""):
            self.assertFalse(probe.is_throttle_error(msg), msg)


class ProbeAllTest(unittest.TestCase):
    def test_stops_on_throttle_and_keeps_partial_results(self):
        calls = []

        def fake(base, key, model):
            calls.append(model)
            if model == "b":
                return "THROTTLE", None, None, 0.1, 0, "", "catalog_probe_detected"
            return OK

        with mock.patch.object(probe, "probe_with_metrics", fake), \
                mock.patch.object(probe.time, "sleep", lambda *_: None):
            with self.assertRaises(probe.ProbeThrottled) as ctx:
                probe.probe_all("x", "k", ["a", "b", "c"], delay=0)

        self.assertEqual([r[0] for r in ctx.exception.results], ["a"])
        self.assertEqual(ctx.exception.msg, "catalog_probe_detected")
        self.assertEqual(calls, ["a", "b"])  # после детекта запросов не было

    def test_skips_rate_limited_model_and_continues(self):
        def fake(base, key, model):
            if model == "a":
                return "SKIP", None, None, 0.1, 0, "", "rate_limited"
            return OK

        with mock.patch.object(probe, "probe_with_metrics", fake), \
                mock.patch.object(probe.time, "sleep", lambda *_: None):
            results = probe.probe_all("x", "k", ["a", "b"], delay=0)

        self.assertEqual([r[0] for r in results], ["a", "b"])
        self.assertEqual(results[0][1], "SKIP")
        self.assertEqual(results[1][1], "OK")

    def test_budget_limits_number_of_probes(self):
        calls = []

        def fake(base, key, model):
            calls.append(model)
            return OK

        with mock.patch.object(probe, "probe_with_metrics", fake), \
                mock.patch.object(probe.time, "sleep", lambda *_: None):
            results = probe.probe_all("x", "k", ["a", "b", "c"], budget=2, delay=0)

        self.assertEqual(calls, ["a", "b"])
        self.assertEqual(len(results), 2)
        self.assertEqual(len(results[0]), 8)  # model + 7 полей пробы

    def test_sleeps_between_requests_only(self):
        sleeps = []
        with mock.patch.object(probe, "probe_with_metrics", lambda *a: OK), \
                mock.patch.object(probe.time, "sleep", sleeps.append):
            probe.probe_all("x", "k", ["a", "b", "c"], delay=1.0)
        self.assertEqual(len(sleeps), 2)


class ProbeWithMetricsTest(unittest.TestCase):
    def setUp(self):
        # Пробы пишут замер в очередь телеметрии: уводим её во временную папку.
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        for patcher in (
            mock.patch.object(telemetry, "PATH",
                              os.path.join(self.tmp.name, "telemetry.jsonl")),
            mock.patch.object(telemetry, "ID_PATH",
                              os.path.join(self.tmp.name, "install-id")),
            mock.patch.object(settings, "PATH",
                              os.path.join(self.tmp.name, "settings.json")),
            # CI выключает телеметрию окружением: тест проверяет сбор, а не CI.
            mock.patch.dict(os.environ, {"RB_TUI_TELEMETRY": "",
                                        "RB_TUI_TELEMETRY_SILENT": ""}),
        ):
            patcher.start()
            self.addCleanup(patcher.stop)

    def test_probe_records_anonymous_measurement(self):
        with mock.patch.object(probe, "_probe_once", return_value=OK):
            probe.probe_with_metrics("x", "k", "m")
        with io.open(telemetry.PATH, encoding="utf-8") as f:
            events = [json.loads(line) for line in f if line.strip()]
        self.assertEqual(len(events), 1)
        event = events[0]
        self.assertEqual((event["kind"], event["model"], event["status"]),
                         ("probe", "m", "OK"))
        self.assertEqual(event["tokens"], 3)
        self.assertAlmostEqual(event["tps"], 3 / (0.9 - 0.5), places=2)
        self.assertNotIn("key", event)
        self.assertNotIn("msg", event)
        self.assertNotIn("k", event.values())

    def test_throttle_is_recorded_without_error_text(self):
        with mock.patch.object(probe, "_probe_once", return_value=(
                "THROTTLE", None, None, 0.1, 0, "",
                "catalog_probe_detected secret-blocked")):
            probe.probe_with_metrics("x", "k", "m")
        with io.open(telemetry.PATH, encoding="utf-8") as f:
            text = f.read()
        self.assertIn("THROTTLE", text)
        self.assertNotIn("secret-blocked", text)

    def test_rate_limit_is_retried_then_skipped(self):
        limited = ("THROTTLE", None, None, 0.1, 0, "", "rate_limited")
        with mock.patch.object(probe, "_probe_once", return_value=limited) as once, \
                mock.patch.object(probe.time, "sleep", lambda *_: None):
            result = probe.probe_with_metrics("x", "k", "m")
        self.assertEqual(result[0], "SKIP")
        self.assertEqual(once.call_count, probe.RATE_ATTEMPTS)

    def test_rate_limit_recovers_on_retry(self):
        sequence = [
            ("THROTTLE", None, None, 0.1, 0, "", "rate_limited"),
            OK,
        ]
        with mock.patch.object(probe, "_probe_once", side_effect=sequence) as once, \
                mock.patch.object(probe.time, "sleep", lambda *_: None):
            result = probe.probe_with_metrics("x", "k", "m")
        self.assertEqual(result[0], "OK")
        self.assertEqual(once.call_count, 2)

    def test_retries_transient_error(self):
        sequence = [
            ("ERR", None, None, 0.1, 0, "", "HTTP 503"),
            OK,
        ]
        with mock.patch.object(probe, "_probe_once", side_effect=sequence) as once, \
                mock.patch.object(probe.time, "sleep", lambda *_: None):
            result = probe.probe_with_metrics("x", "k", "m", retries=1)
        self.assertEqual(result[0], "OK")
        self.assertEqual(once.call_count, 2)

    def test_retries_network_error_after_client_side_failure(self):
        sequence = [
            ("NO", None, None, 0.1, 0, "", "URLError: timed out"),
            OK,
        ]
        with mock.patch.object(probe, "_probe_once", side_effect=sequence) as once, \
                mock.patch.object(probe.time, "sleep", lambda *_: None):
            result = probe.probe_with_metrics("x", "k", "m", retries=1)
        self.assertEqual(result[0], "OK")
        self.assertEqual(once.call_count, 2)

    def test_does_not_retry_protection(self):
        with mock.patch.object(
            probe, "_probe_once",
            return_value=("THROTTLE", None, None, 0.1, 0, "", "catalog_probe_detected"),
        ) as once, mock.patch.object(probe.time, "sleep", lambda *_: None):
            result = probe.probe_with_metrics("x", "k", "m", retries=3)
        self.assertEqual(result[0], "THROTTLE")
        self.assertEqual(once.call_count, 1)

    def test_does_not_retry_model_errors(self):
        with mock.patch.object(
            probe, "_probe_once",
            return_value=("ERR", None, None, 0.1, 0, "", "no_channel_for_model"),
        ) as once, mock.patch.object(probe.time, "sleep", lambda *_: None):
            probe.probe_with_metrics("x", "k", "m", retries=3)
        self.assertEqual(once.call_count, 1)


class EffectiveTpsTest(unittest.TestCase):
    def test_uses_generation_window(self):
        r = {"status": "OK", "ttft": 1.0, "tts": 1.2, "total": 2.0,
             "tokens": 20, "chars": 80}
        # Ожидание первого токена не входит в окно генерации.
        self.assertEqual(probe.effective_tps(r), 20.0)

    def test_matches_metrics_formula(self):
        from rb_tui import metrics
        r = {"status": "OK", "ttft": 0.8, "tts": 1.1, "total": 2.4,
             "tokens": 17, "chars": 60}
        data = metrics.add_metric({}, "m", "OK", r["ttft"], r["total"],
                                  r["tokens"], tts=r["tts"])
        self.assertEqual(probe.effective_tps(r), data["m"][-1]["tps"])

    def test_single_chunk_has_tps_no_tts(self):
        # Шлюз отдал ответ одним куском: второго чанка нет, но TPS всё равно
        # считаем по окну генерации (или по total, если окно вышло нулевым).
        r = {"status": "OK", "ttft": 1.0, "tts": None, "total": 1.0,
             "tokens": 4, "chars": 10}
        self.assertEqual(probe.effective_tps(r), 4.0)

    def test_none_without_tokens_or_time(self):
        self.assertIsNone(probe.effective_tps(
            {"status": "OK", "ttft": 1.0, "tts": 1.1, "total": 0,
             "tokens": 0, "chars": 0}))
        self.assertIsNone(probe.effective_tps(
            {"status": "OK", "ttft": 1.0, "tts": 1.1, "total": 2.0,
             "tokens": 0, "chars": 0}))


class ReadStreamTest(unittest.TestCase):
    def test_parses_ttft_tts_usage(self):
        lines = [
            b'data: {"choices":[{"delta":{"role":"assistant"}}]}\n',
            b'data: {"choices":[{"delta":{"content":"o"}}]}\n',
            b'data: {"choices":[{"delta":{"content":"k"}}]}\n',
            b'data: {"choices":[],"usage":{"total_tokens":5}}\n',
            b'data: [DONE]\n',
        ]
        clock = iter([10.0, 10.2, 10.9])
        with mock.patch.object(probe.time, "monotonic", side_effect=lambda: next(clock)):
            ttft, tts, total, tokens, chars, content, fp = probe._read_stream(lines, 0.0)

        self.assertEqual(ttft, 10.0)
        self.assertEqual(tts, 10.2)
        self.assertEqual(total, 10.9)
        self.assertEqual(tokens, 5)  # usage точнее числа чанков
        self.assertEqual(chars, 2)
        self.assertEqual(content, "ok")
        self.assertEqual(fp, "")

    def test_extracts_system_fingerprint(self):
        lines = [
            b'data: {"choices":[{"delta":{"content":"o"}}],"system_fingerprint":"fp_1"}\n',
            b"data: [DONE]\n",
        ]
        self.assertEqual(probe._read_stream(lines, 0.0)[-1], "fp_1")

    def test_rejects_file_scheme(self):
        with self.assertRaises(ValueError):
            probe.stream_request("file:///etc", "k", "m", "go")

    def test_reasoning_only_stream_is_not_ok(self):
        class FakeResponse:
            headers = {"Content-Type": "text/event-stream"}

            def __iter__(self):
                for delta in ({"reasoning_content": "думаю"},
                              {"reasoning": "ещё думаю"}):
                    event = {"choices": [{"delta": delta}]}
                    yield ("data: " + json.dumps(event) + "\n").encode()
                yield b"data: [DONE]\n"

            def __enter__(self):
                return self

            def __exit__(self, *args):
                return False

        with mock.patch.object(probe.urllib.request, "urlopen",
                               return_value=FakeResponse()):
            result = probe.stream_request("http://x", "k", "m", "go")
        self.assertEqual(result["status"], "NO")
        self.assertEqual(result["msg"], probe.REASONING_ONLY_MSG)
        self.assertEqual(probe.weird_reason(result["status"], result["msg"]),
                         probe.REASONING_ONLY_MSG)

    def test_http_error_with_string_error_keeps_text(self):
        error = urllib.error.HTTPError(
            "http://x", 400, "Bad Request", {},
            io.BytesIO(b'{"error":"upstream_model_unavailable"}'),
        )
        with mock.patch.object(probe.urllib.request, "urlopen",
                               side_effect=error):
            result = probe.stream_request("http://x", "k", "m", "go")
        self.assertEqual(result["status"], "ERR")
        self.assertEqual(result["msg"], "upstream_model_unavailable")
        error.close()

    def test_network_error_keeps_reason(self):
        failure = urllib.error.URLError("name resolution failed")
        with mock.patch.object(probe.urllib.request, "urlopen",
                               side_effect=failure):
            result = probe.stream_request("http://x", "k", "m", "go")
        self.assertEqual(result["status"], "NO")
        self.assertIn("URLError", result["msg"])
        self.assertIn("name resolution failed", result["msg"])

    def test_reasoning_only_json_is_not_ok(self):
        class FakeResponse:
            headers = {"Content-Type": "application/json"}

            def __enter__(self):
                return self

            def __exit__(self, *args):
                return False

            def read(self):
                message = {"content": "", "reasoning": "подумал и молчу"}
                return json.dumps({"choices": [{"message": message}]}).encode()

        with mock.patch.object(probe.urllib.request, "urlopen",
                               return_value=FakeResponse()):
            result = probe.stream_request("http://x", "k", "m", "go",
                                          stream=False)
        self.assertEqual(result["status"], "NO")
        self.assertEqual(result["msg"], probe.REASONING_ONLY_MSG)

    def test_empty_json_content_is_not_ok(self):
        class FakeResponse:
            headers = {"Content-Type": "application/json"}

            def __enter__(self):
                return self

            def __exit__(self, *args):
                return False

            def read(self):
                return b'{"choices":[{"message":{"content":"  "}}]}'

        with mock.patch.object(probe.urllib.request, "urlopen",
                               return_value=FakeResponse()):
            result = probe.stream_request("http://x", "k", "m", "go",
                                          stream=False)
        self.assertEqual(result["status"], "NO")
        self.assertEqual(result["msg"], probe.EMPTY_ANSWER_MSG)

    def test_upstream_down_error_is_weird(self):
        self.assertIn("апстрима", probe.weird_reason(
            "ERR", "upstream_model_unavailable"))
        self.assertTrue(probe.weird_reason("ERR", "do_request_failed"))
        self.assertEqual(probe.weird_reason("OK", ""), "")
        self.assertEqual(probe.weird_reason("ERR", "no_channel_for_model"), "")

    def test_read_stream_counts_reasoning_without_content(self):
        lines = [
            b'data: {"choices":[{"delta":{"reasoning_content":"hmm"}}]}\n',
            b'data: [DONE]\n',
        ]
        meta = {}
        ttft, tts, total, tokens, chars, content, fp = probe._read_stream(
            lines, 0.0, meta=meta)
        self.assertIsNone(ttft)
        self.assertEqual(chars, 0)
        self.assertEqual(meta["reasoning_chunks"], 1)

    def test_stream_request_keeps_fingerprint(self):
        class FakeResponse:
            headers = {"Content-Type": "text/event-stream"}

            def __iter__(self):
                event = {"choices": [{"delta": {"content": "1"}}],
                         "system_fingerprint": "fp_1"}
                yield ("data: " + json.dumps(event) + "\n").encode()
                yield b"data: [DONE]\n"

            def __enter__(self):
                return self

            def __exit__(self, *args):
                return False

        with mock.patch.object(probe.urllib.request, "urlopen",
                               return_value=FakeResponse()):
            result = probe.stream_request("http://x", "k", "m", "go")
        self.assertEqual(result["fp"], "fp_1")

    def test_falls_back_when_stream_unsupported(self):
        class FakeResponse:
            headers = {"Content-Type": "application/json"}

            def __enter__(self):
                return self

            def __exit__(self, *args):
                return False

            def read(self):
                return b'{"choices":[{"message":{"content":"ok"}}],"usage":{"total_tokens":4}}'

        payloads = []
        error = urllib.error.HTTPError(
            "http://x", 400, "Bad Request", {},
            io.BytesIO(b'{"error":{"message":"stream is not supported"}}'),
        )

        def fake_urlopen(req, timeout=30):
            payloads.append(json.loads(req.data))
            if len(payloads) == 1:
                raise error
            return FakeResponse()

        with mock.patch.object(probe.urllib.request, "urlopen", fake_urlopen):
            status, ttft, tts, total, tokens, fp, msg = probe._probe_once("http://x", "k", "m")

        self.assertEqual(status, "OK")
        self.assertTrue(payloads[0].get("stream"))
        self.assertNotIn("stream", payloads[1])
        self.assertIsNone(tts)
        self.assertEqual(tokens, 4)
        self.assertEqual(msg, "")
        error.close()


if __name__ == "__main__":
    unittest.main()


def ok_entry():
    return {"ts": "2026-01-01 00:00", "status": "OK", "ttft": 1.0,
            "total_time": 1.0, "tokens": 3}


class AddMetricTest(unittest.TestCase):
    def test_stores_error_message(self):
        data = metrics.add_metric({}, "m", "ERR", None, 0.2, 0,
                                  msg="no_channel_for_model")
        self.assertEqual(data["m"][0]["status"], "ERR")
        self.assertEqual(data["m"][0]["msg"], "no_channel_for_model")

    def test_skips_empty_message(self):
        data = metrics.add_metric({}, "m", "OK", 1.0, 1.0, 3)
        self.assertNotIn("msg", data["m"][0])

    def test_stores_tts_and_computes_tps(self):
        data = metrics.add_metric({}, "m", "OK", 1.0, 2.0, 11, tts=1.5)
        entry = data["m"][0]
        self.assertEqual(entry["tts"], 1.5)
        # 11 токенов за окно генерации 2.0 - 1.0 = 1.0 с.
        self.assertEqual(entry["tps"], 11.0)

    def test_tps_without_second_chunk(self):
        # Ответ одним куском (tts нет): TPS всё равно должен считаться.
        data = metrics.add_metric({}, "m", "OK", 1.0, 2.0, 11)
        self.assertNotIn("tts", data["m"][0])
        self.assertEqual(data["m"][0]["tps"], 11.0)

    def test_trims_history(self):
        data = {}
        for _ in range(metrics.MAX_HISTORY + 5):
            data = metrics.add_metric(data, "m", "OK", 1.0, 1.0, 3)
        self.assertEqual(len(data["m"]), metrics.MAX_HISTORY)

    def test_trims_to_latest_entries(self):
        data = {}
        for i in range(metrics.MAX_HISTORY + 1):
            data = metrics.add_metric(data, "m", "OK", float(i), 1.0, 3)
        self.assertEqual(data["m"][0]["ttft"], 1.0)


class StatusTest(unittest.TestCase):
    def test_unknown_without_history(self):
        self.assertEqual(metrics.model_status({}, "m"), "unknown")

    def test_stable_after_three_ok(self):
        data = {}
        for _ in range(3):
            data = metrics.add_metric(data, "m", "OK", 1.0, 1.0, 3)
        self.assertEqual(metrics.model_status(data, "m"), "stable")

    def test_dead_when_errors_dominate(self):
        data = {"m": [dict(ok_entry(), status="ERR", ttft=None) for _ in range(3)]}
        self.assertEqual(metrics.model_status(data, "m"), "dead")

    def test_unstable_on_mixed_results(self):
        data = {"m": [ok_entry(), dict(ok_entry(), status="ERR", ttft=None)]}
        self.assertEqual(metrics.model_status(data, "m"), "unstable")


class AggregatesTest(unittest.TestCase):
    def test_success_rate_avg_and_min(self):
        data = {"m": [
            dict(ok_entry(), ttft=1.0),
            dict(ok_entry(), status="ERR", ttft=None),
            dict(ok_entry(), ttft=3.0),
        ]}
        self.assertEqual(metrics.success_rate(data, "m"), 67)
        self.assertEqual(metrics.avg_ttft(data, "m"), 2.0)

    def test_empty_aggregates_are_none(self):
        self.assertIsNone(metrics.avg_ttft({}, "m"))
        self.assertIsNone(metrics.avg_tts({}, "m"))
        self.assertIsNone(metrics.avg_tps({}, "m"))
        self.assertIsNone(metrics.success_rate({}, "m"))
        self.assertIsNone(metrics.full_stats({}, "m"))

    def test_tts_and_tps_aggregates(self):
        data = {"m": [
            dict(ok_entry(), tts=1.2, tps=12.0),
            dict(ok_entry(), tts=1.6, tps=8.0),
            dict(ok_entry(), tts=None),
        ]}
        self.assertEqual(metrics.avg_tts(data, "m"), 1.4)
        self.assertEqual(metrics.avg_tps(data, "m"), 10.0)
        stats = metrics.full_stats(data, "m")
        self.assertEqual(stats["avg_tts"], 1.4)
        self.assertEqual(stats["avg_tps"], 10.0)
        self.assertEqual(stats["min_tts"], 1.2)
        self.assertEqual(stats["max_tts"], 1.6)

    def test_health_score_without_data(self):
        self.assertEqual(metrics.health_score({}), 50)

    def test_full_stats_counts(self):
        data = {}
        data = metrics.add_metric(data, "m", "OK", 1.0, 1.0, 3)
        data = metrics.add_metric(data, "m", "ERR", None, 0.5, 0, msg="no_channel_for_model")
        stats = metrics.full_stats(data, "m")
        self.assertEqual(stats["total"], 2)
        self.assertEqual(stats["ok"], 1)
        self.assertEqual(stats["err"], 1)
        self.assertEqual(stats["success_rate"], 50)


class HistoryTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.log = os.path.join(self.tmp.name, "metrics.jsonl")
        self.hot = os.path.join(self.tmp.name, "metrics.json")
        for patcher in (
            mock.patch.object(metrics, "METRICS_LOG", self.log),
            mock.patch.object(metrics, "METRICS_HISTORY", self.hot),
        ):
            patcher.start()
            self.addCleanup(patcher.stop)

    def test_record_metric_appends_full_history(self):
        data = metrics.record_metric(
            {}, "m", "OK", 1.0, 2.0, 10, fingerprint="fp1", tts=1.2,
        )
        metrics.record_metric(
            data, "m", "OK", 1.0, 2.0, 10, fingerprint="fp2", tts=1.2,
        )
        history = metrics.load_history("m")
        self.assertEqual(len(history), 2)
        self.assertEqual(history[0]["model"], "m")
        self.assertEqual(history[1]["fp"], "fp2")

    def test_marks_fingerprint_change(self):
        data = metrics.record_metric({}, "m", "OK", 1.0, 1.0, 3, fingerprint="a")
        data = metrics.record_metric(data, "m", "OK", 1.0, 1.0, 3, fingerprint="b")
        self.assertEqual(data["m"][-1]["fp_changed"], {"from": "a", "to": "b"})

    def test_prune_history_removes_old_entries(self):
        lines = [
            {"ts": "2000-01-01 00:00", "model": "m", "status": "OK"},
            {"ts": "2999-01-01 00:00", "model": "m", "status": "OK"},
        ]
        with open(self.log, "w", encoding="utf-8") as f:
            f.write("\n".join(json.dumps(x) for x in lines) + "\n")
        metrics.save_metrics({"m": [
            dict(lines[0]), dict(lines[1]),
        ]})
        kept, removed = metrics.prune_history(days=1)
        self.assertEqual((kept, removed), (1, 1))
        self.assertEqual(len(metrics.load_history()), 1)
        self.assertEqual(len(metrics.load_metrics()["m"]), 1)

    def test_corrupt_file_is_quarantined(self):
        with open(self.hot, "w", encoding="utf-8") as f:
            f.write("{broken")
        self.assertEqual(metrics.load_metrics(), {})
        self.assertFalse(os.path.exists(self.hot))
        self.assertTrue(any(
            ".corrupt-" in name for name in os.listdir(self.tmp.name)
        ))

    def test_timestamp_has_offset(self):
        data = metrics.add_metric({}, "m", "OK", 1.0, 1.0, 1)
        self.assertIsNotNone(datetime.fromisoformat(data["m"][0]["ts"]).tzinfo)

    def test_prune_history_mixed_timestamp_formats(self):
        lines = [
            {"ts": "2000-01-01T00:00:00+00:00", "model": "m", "status": "OK"},
            {"ts": "2000-01-01 00:00", "model": "m", "status": "OK"},
            {"ts": "2999-01-01T00:00:00+00:00", "model": "m", "status": "OK"},
        ]
        with open(self.log, "w", encoding="utf-8") as f:
            f.write("\n".join(json.dumps(x) for x in lines) + "\n")
        kept, removed = metrics.prune_history(days=1)
        self.assertEqual((kept, removed), (1, 2))

    def test_prune_history_skips_null_timestamp(self):
        lines = [
            {"ts": None, "model": "m", "status": "OK"},
            {"ts": "2999-01-01 00:00", "model": "m", "status": "OK"},
        ]
        with open(self.log, "w", encoding="utf-8") as f:
            f.write("\n".join(json.dumps(x) for x in lines) + "\n")
        kept, removed = metrics.prune_history(days=1)
        self.assertEqual((kept, removed), (1, 1))


class AnomaliesTest(unittest.TestCase):
    def _ok(self, **kw):
        entry = dict(ok_entry(), **kw)
        return entry

    def test_requires_absolute_ttft_delta(self):
        data = {"m": [self._ok(ttft=0.1), self._ok(ttft=0.1),
                      self._ok(ttft=0.2), self._ok(ttft=0.2)]}
        types = [a["type"] for a in metrics.find_anomalies(data)]
        self.assertNotIn("ttft_spike", types)

    def test_detects_tts_spike(self):
        data = {"m": [self._ok(tts=1.0), self._ok(tts=1.0),
                      self._ok(tts=1.0), self._ok(tts=3.0)]}
        types = [a["type"] for a in metrics.find_anomalies(data)]
        self.assertIn("tts_spike", types)

    def test_detects_tps_drop(self):
        data = {"m": [self._ok(tps=20.0), self._ok(tps=20.0),
                      self._ok(tps=20.0), self._ok(tps=2.0)]}
        types = [a["type"] for a in metrics.find_anomalies(data)]
        self.assertIn("tps_drop", types)

    def test_detects_fingerprint_change(self):
        data = {"m": [
            self._ok(fp="a"), self._ok(fp="a"),
            self._ok(fp="b", fp_changed={"from": "a", "to": "b"}),
            self._ok(fp="b"),
        ]}
        found = [a for a in metrics.find_anomalies(data)
                 if a["type"] == "fingerprint_change"]
        self.assertEqual(len(found), 1)
        self.assertEqual(found[0]["from"], "a")
        self.assertEqual(found[0]["to"], "b")


if __name__ == "__main__":
    unittest.main()


class GuardTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.state_path = os.path.join(self.tmp.name, "probe-state.json")
        patcher = mock.patch.object(guard, "PROBE_STATE", self.state_path)
        patcher.start()
        self.addCleanup(patcher.stop)

    def test_defaults_when_state_missing(self):
        state = guard.load_state()
        self.assertEqual(state["cooldown_until"], 0)
        self.assertEqual(state["last_probe"], {})
        self.assertEqual(state["day_probes"], 0)

    def test_corrupt_state_falls_back_to_defaults(self):
        with open(self.state_path, "w", encoding="utf-8") as f:
            f.write("{это не json")
        state = guard.load_state()
        self.assertEqual(state["total_probes"], 0)
        self.assertEqual(state["last_probe"], {})

    def test_rotation_prefers_unprobed_models(self):
        live = ["a", "b", "c", "d", "e"]
        first = guard.pick_targets(live, budget=2)
        self.assertEqual(first, ["a", "b"])
        guard.mark_probed(first)

        second = guard.pick_targets(live, budget=2)
        self.assertEqual(second, ["c", "d"])
        self.assertFalse(set(first) & set(second))
        guard.mark_probed(second)

        self.assertEqual(guard.pick_targets(live, budget=2), ["e", "a"])

    def test_budget_never_exceeds_available_models(self):
        self.assertEqual(guard.pick_targets(["only"], budget=10), ["only"])

    def test_daily_limit_and_clamp(self):
        with mock.patch.object(guard, "DEFAULT_DAILY_BUDGET", 2):
            guard.mark_probed(["a", "b"])
            self.assertEqual(guard.daily_remaining(), 0)
            self.assertEqual(guard.clamp_budget(10), 0)

    def test_reserve_counts_every_request(self):
        ok, msg = guard.reserve(3, ["a"])
        self.assertTrue(ok, msg)
        self.assertEqual(guard.daily_used(), 3)
        self.assertEqual(guard.load_state()["total_probes"], 3)
        self.assertIn("a", guard.load_state()["last_probe"])

    def test_can_reserve_does_not_spend_until_commit(self):
        ok, msg = guard.can_reserve(3)
        self.assertTrue(ok, msg)
        self.assertEqual(guard.daily_used(), 0)
        guard.commit(3, ["a"])
        self.assertEqual(guard.daily_used(), 3)
        self.assertIn("a", guard.load_state()["last_probe"])

    def test_reserve_refuses_over_daily_limit_without_spending(self):
        with mock.patch.object(guard, "DEFAULT_DAILY_BUDGET", 2):
            ok, msg = guard.reserve(3, ["a"])
        self.assertFalse(ok)
        self.assertIn("лимит", msg)
        self.assertEqual(guard.daily_used(), 0)

    def test_reserve_refuses_during_cooldown(self):
        guard.set_cooldown(60, "catalog_probe_detected")
        ok, msg = guard.reserve(1, ["a"])
        self.assertFalse(ok)
        self.assertIn("паузе", msg)
        self.assertEqual(guard.daily_used(), 0)

    def test_daily_counter_resets_on_new_day(self):
        guard.mark_probed(["a"])
        state = guard.load_state()
        state["day"] = "2000-01-01"
        state["day_probes"] = 99
        guard.save_state(state)
        self.assertEqual(guard.daily_used(), 0)

    def test_cooldown_roundtrip(self):
        self.assertIsNone(guard.cooldown_status_line())
        guard.set_cooldown(60, "catalog_probe_detected")
        line = guard.cooldown_status_line()
        self.assertIsNotNone(line)
        self.assertIn("паузе", line)
        self.assertGreater(guard.cooldown_remaining(), 0)
        guard.clear_cooldown()
        self.assertIsNone(guard.cooldown_status_line())

    def test_human_left(self):
        self.assertEqual(guard.human_left(30), "30 сек")
        self.assertEqual(guard.human_left(120), "2 мин")
        self.assertEqual(guard.human_left(3660), "1 ч 1 мин")

    def test_jitter_stays_within_bounds(self):
        for _ in range(20):
            value = guard.jitter(3.0)
            self.assertGreaterEqual(value, 3.0)
            self.assertLessEqual(value, 3.0 + 1.2 + 1e-9)


if __name__ == "__main__":
    unittest.main()


def ok_entry(**kw):
    base = {"ts": "2026-01-01 00:00", "status": "OK", "ttft": 1.0,
            "total_time": 1.0, "tokens": 3}
    base.update(kw)
    return base


class AlertsTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        patcher = mock.patch.object(
            alerts, "ALERTS_STATE", os.path.join(self.tmp.name, "alerts.json"),
        )
        patcher.start()
        self.addCleanup(patcher.stop)

    def test_dedup_window(self):
        self.assertTrue(alerts._should_notify("k", hours=1))
        self.assertFalse(alerts._should_notify("k", hours=1))
        self.assertTrue(alerts._should_notify("other", hours=1))

    def test_notify_anomalies_is_deduplicated(self):
        data = {"m": [
            ok_entry(ttft=1.0), ok_entry(ttft=1.0),
            ok_entry(ttft=1.0), ok_entry(ttft=5.0),
        ]}
        with mock.patch.object(alerts, "desktop_notify") as notify:
            alerts.notify_anomalies(data)
            alerts.notify_anomalies(data)
        self.assertEqual(notify.call_count, 1)

    def test_notify_changes_batches_everything_into_one_toast(self):
        data = {"m": [
            ok_entry(ttft=1.0), ok_entry(ttft=1.0),
            ok_entry(ttft=1.0), ok_entry(ttft=5.0),
        ]}
        with mock.patch.object(alerts, "desktop_notify") as notify:
            alerts.notify_changes(["deepseek-v4.1-flash"], data)
        self.assertEqual(notify.call_count, 1)
        body = notify.call_args.args[1]
        self.assertIn("+ deepseek-v4.1-flash", body)
        self.assertIn("TTFT", body)

    def test_new_models_are_not_repeated(self):
        with mock.patch.object(alerts, "desktop_notify") as notify:
            alerts.notify_new_models(["a"])
            alerts.notify_new_models(["a"])
        self.assertEqual(notify.call_count, 1)

    def test_dedup_marked_only_after_shown(self):
        with mock.patch.object(alerts, "desktop_notify",
                               return_value=False) as notify:
            self.assertFalse(alerts.notify_new_models(["a"]))
            self.assertFalse(alerts.notify_new_models(["a"]))
        self.assertEqual(notify.call_count, 2)
        with mock.patch.object(alerts, "desktop_notify",
                               return_value=True) as notify:
            self.assertTrue(alerts.notify_new_models(["a"]))
            self.assertFalse(alerts.notify_new_models(["a"]))
        self.assertEqual(notify.call_count, 1)

    def test_digest_is_clipped(self):
        with mock.patch.object(alerts, "desktop_notify") as notify:
            alerts._digest("t", [f"строка {n}" for n in range(20)])
        body = notify.call_args.args[1]
        self.assertLessEqual(len(body.splitlines()), alerts.MAX_DIGEST_LINES)
        self.assertIn("и ещё", body)

    def test_webhook_formats_have_text(self):
        data = {"m": [ok_entry()]}
        for fmt in ("slack", "discord", "generic"):
            payload = alerts.build_webhook_payload(data, fmt=fmt)
            self.assertIsInstance(payload.get("text") or payload.get("content"), str)
        self.assertIn("blocks", alerts.build_webhook_payload(data, fmt="slack"))

    def test_webhook_format_detection(self):
        self.assertEqual(alerts.webhook_format("https://hooks.slack.com/x"), "slack")
        self.assertEqual(alerts.webhook_format("https://discord.com/api/webhooks/x"), "discord")
        self.assertEqual(alerts.webhook_format("https://example.com/hook"), "generic")
        self.assertEqual(alerts.webhook_format("https://api.telegram.org/bot1/sendMessage"), "telegram")
        self.assertEqual(alerts.webhook_format("https://discordapp.com/api/webhooks/x"), "discord")

    def test_webhook_format_is_host_based(self):
        # Подстрока в пути или query не делает ссылку хуком этого сервиса.
        self.assertEqual(alerts.webhook_format("https://example.com/?next=slack.com"), "generic")
        self.assertEqual(alerts.webhook_format("https://example.com/telegram"), "generic")
        self.assertEqual(alerts.webhook_format("https://slack.com.evil.example/x"), "generic")
        self.assertEqual(alerts.webhook_format("https://notdiscord.com/x"), "generic")
        self.assertEqual(alerts.webhook_format(""), "generic")
        self.assertEqual(alerts.webhook_format(None), "generic")

    def test_send_webhook_rejects_file_scheme(self):
        self.assertFalse(alerts.send_webhook("file:///etc/passwd", {"text": "x"}))

    def test_send_webhook_retries(self):
        calls = []

        def fake_urlopen(req, timeout=10):
            calls.append(req)
            if len(calls) < 3:
                raise OSError("network")
            return mock.MagicMock()

        with mock.patch.object(alerts.urllib.request, "urlopen", fake_urlopen), \
                mock.patch.object(alerts.time, "sleep", lambda *_: None):
            ok = alerts.send_webhook("https://example.com", {"text": "x"}, retries=2)
        self.assertTrue(ok)
        self.assertEqual(len(calls), 3)

    def test_success_drop_uses_percentages(self):
        data = {"m": [ok_entry() for _ in range(5)]
                      + [ok_entry(status="ERR") for _ in range(5)]}
        text = alerts.build_webhook_payload(data, fmt="generic")["text"]
        self.assertIn("success 100.0% → 0.0%", text)

        with mock.patch.object(alerts, "desktop_notify") as notify:
            alerts.notify_anomalies(data)
        self.assertIn("100.0% → 0.0%", notify.call_args.args[1])

    def test_fingerprint_anomaly_has_message(self):
        data = {"m": [
            ok_entry(fp="a"), ok_entry(fp="a"),
            ok_entry(fp="b", fp_changed={"from": "a", "to": "b"}),
            ok_entry(fp="b"),
        ]}
        with mock.patch.object(alerts, "desktop_notify") as notify:
            alerts.notify_anomalies(data)
        self.assertIn("fingerprint", notify.call_args.args[1].lower())


class DesktopNotifyTest(unittest.TestCase):
    def test_dispatch_by_os(self):
        report = {"ok": True, "channel": "x", "detail": ""}
        with mock.patch.object(alerts, "_notify_windows_report", return_value=report) as win, \
                mock.patch.object(alerts, "_notify_macos", return_value=True) as mac, \
                mock.patch.object(alerts, "_notify_linux", return_value=True) as lin:
            alerts.desktop_notify("t", "m", system="Windows")
            alerts.desktop_notify("t", "m", system="Darwin")
            alerts.desktop_notify("t", "m", system="Linux")
        win.assert_called_once()
        mac.assert_called_once()
        lin.assert_called_once()

    def test_hint_differs_per_os(self):
        hints = {alerts.notify_hint(name) for name in ("Windows", "Darwin", "Linux")}
        self.assertEqual(len(hints), 3)

    def test_macos_passes_text_as_arguments(self):
        with mock.patch.object(alerts.shutil, "which", return_value="/usr/bin/osascript"), \
                mock.patch.object(alerts, "_run", return_value=True) as run:
            self.assertTrue(alerts._notify_macos("t", "m", "normal"))
        args = run.call_args.args[0]
        self.assertEqual(args[0], "osascript")
        self.assertEqual(args[-2:], ["t", "m"])

    def test_macos_without_osascript_fails(self):
        with mock.patch.object(alerts.shutil, "which", return_value=None):
            self.assertFalse(alerts._notify_macos("t", "m", "normal"))

    def test_windows_passes_text_via_env(self):
        with mock.patch.object(alerts.shutil, "which", return_value="powershell"), \
                mock.patch.object(alerts, "windows_notifications_disabled",
                                  return_value=False), \
                mock.patch.object(alerts, "_run_capture",
                                  return_value=(True, "RB_TUI_TOAST=DELIVERED")) as run:
            alerts._notify_windows("Заголовок", "Текст", "normal")
        env = run.call_args.kwargs["env"]
        self.assertEqual(env["RB_TUI_NOTIFY_TITLE"], "Заголовок")
        self.assertEqual(env["RB_TUI_NOTIFY_MESSAGE"], "Текст")
        self.assertEqual(env["RB_TUI_NOTIFY_AUDIO"],
                         '<audio silent="true"/>')

    def test_windows_sound_is_opt_in(self):
        with mock.patch.dict(alerts.os.environ, {"RB_TUI_NOTIFY_SOUND": "1"},
                             clear=False), \
                mock.patch.object(alerts.shutil, "which", return_value="powershell"), \
                mock.patch.object(alerts, "windows_notifications_disabled",
                                  return_value=False), \
                mock.patch.object(alerts, "_run_capture",
                                  return_value=(True, "RB_TUI_TOAST=DELIVERED")) as run:
            alerts._notify_windows("Заголовок", "Текст", "normal")
        env = run.call_args.kwargs["env"]
        self.assertEqual(env["RB_TUI_NOTIFY_AUDIO"], "")

    def test_windows_reports_delivered(self):
        with mock.patch.object(alerts.shutil, "which", return_value="powershell"), \
                mock.patch.object(alerts, "windows_notifications_disabled",
                                  return_value=False), \
                mock.patch.object(alerts, "_run_capture",
                                  return_value=(True, "RB_TUI_TOAST=DELIVERED")):
            report = alerts.desktop_notify_report("t", "m", system="Windows")
        self.assertTrue(report["ok"])
        self.assertEqual(report["channel"], "toast")

    def test_windows_dropped_toast_is_not_success(self):
        # Главный баг: Show() без ошибки, но Windows тост выбросил.
        with mock.patch.object(alerts.shutil, "which", return_value="powershell"), \
                mock.patch.object(alerts, "windows_notifications_disabled",
                                  return_value=False), \
                mock.patch.object(alerts, "_run_capture",
                                  return_value=(True, "RB_TUI_TOAST=DROPPED")):
            report = alerts.desktop_notify_report("t", "m", system="Windows")
        self.assertFalse(report["ok"])
        self.assertIn("не подтвердил", report["detail"])

    def test_windows_disabled_skips_subprocess(self):
        with mock.patch.object(alerts.shutil, "which", return_value="powershell"), \
                mock.patch.object(alerts, "windows_notifications_disabled",
                                  return_value=True), \
                mock.patch.object(alerts, "_run_capture") as run:
            report = alerts.desktop_notify_report("t", "m", system="Windows")
        run.assert_not_called()
        self.assertFalse(report["ok"])
        self.assertIn("выключены", report["detail"])

    def test_failed_desktop_notify_prints_console_fallback(self):
        report = {"ok": False, "channel": "none", "detail": "нет"}
        with mock.patch.object(alerts, "desktop_notify_report", return_value=report), \
                mock.patch.object(alerts, "console_alert") as alert:
            self.assertFalse(alerts.desktop_notify("Тема", "Текст"))
        alert.assert_called_once_with("Тема", "Текст")

    def test_test_notify_returns_report(self):
        with mock.patch.object(alerts, "desktop_notify_report",
                               return_value={"ok": True, "channel": "toast",
                                             "detail": "тост показан"}):
            report = alerts.test_notify()
        self.assertTrue(report["ok"])


if __name__ == "__main__":
    unittest.main()
