"""Приёмник телеметрии: проверка пакета, слияние с Gist и счётчики."""
from unittest import mock
import importlib.util
import io
import json
import os
import unittest


ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SPEC = importlib.util.spec_from_file_location(
    "telemetry_receiver", os.path.join(ROOT, "tools", "telemetry_receiver.py"))
receiver = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(receiver)


PAYLOAD = {
    "install": "0123456789abcdef",
    "events": [
        {"kind": "cli", "command": "sync", "v": "0.7.0", "os": "Linux",
         "py": "3.12.1", "bin": True, "ts": "2026-12-05T00:00:00"},
        {"kind": "probe", "model": "gpt-5", "status": "OK", "ttft": 0.4,
         "tps": 30.5, "total": 1.2, "tokens": 36},
    ],
}


class NormalizeTest(unittest.TestCase):
    def test_accepts_clean_package(self):
        install, events, dropped = receiver.normalize_payload(PAYLOAD)
        self.assertEqual(install, "0123456789abcdef")
        self.assertEqual(len(events), 2)
        self.assertEqual(dropped, 0)
        self.assertEqual(events[0]["install"], install)

    def test_accepts_json_string(self):
        install, events, _ = receiver.normalize_payload(json.dumps(PAYLOAD))
        self.assertEqual(len(events), 2)
        self.assertTrue(install)

    def test_rejects_junk_install(self):
        for install in ("", "не hex", "zzzz", "abc; rm -rf /", "a" * 65):
            with self.assertRaises(ValueError):
                receiver.normalize_payload({"install": install, "events": []})

    def test_rejects_non_list_events(self):
        with self.assertRaises(ValueError):
            receiver.normalize_payload({"install": "abcd1234", "events": {}})
        with self.assertRaises(ValueError):
            receiver.normalize_payload({"install": "abcd1234", "events": "x"})

    def test_drops_unknown_fields_and_secrets(self):
        payload = {"install": "abcd1234", "events": [{
            "kind": "probe", "model": "m", "status": "ERR",
            "msg": "401 https://gw/v1?key=sk-SECRET", "key": "sk-SECRET",
            "base_url": "https://u:p@gw/v1", "command": "x" * 300,
            "ttft": float("nan"), "tps": -1, "tokens": "36", "bin": "yes",
        }]}
        _, events, dropped = receiver.normalize_payload(payload)
        self.assertEqual(dropped, 0)
        event = events[0]
        self.assertEqual(sorted(event),
                         ["command", "install", "kind", "model", "status"])
        self.assertEqual(len(event["command"]), receiver.MAX_TEXT)
        self.assertNotIn("SECRET", json.dumps(event))
        self.assertNotIn("u:p@", json.dumps(event))

    def test_event_without_kind_is_dropped(self):
        _, events, dropped = receiver.normalize_payload(
            {"install": "abcd1234", "events": [{"model": "m"}, "строка", 5]})
        self.assertEqual(events, [])
        self.assertEqual(dropped, 3)

    def test_batch_is_capped(self):
        events = [{"kind": "cli", "command": "sync"}] * (receiver.MAX_EVENTS + 7)
        _, kept, dropped = receiver.normalize_payload(
            {"install": "abcd1234", "events": events})
        self.assertEqual(len(kept), receiver.MAX_EVENTS)
        self.assertEqual(dropped, 7)


class MergeTest(unittest.TestCase):
    def test_appends_and_trims(self):
        old = "\n".join(json.dumps({"kind": "cli", "command": f"old{i}"})
                        for i in range(5))
        text = receiver.merge_lines(old, [{"kind": "cli", "command": "new"}],
                                    max_lines=3)
        lines = text.splitlines()
        self.assertEqual(len(lines), 3)
        self.assertEqual(json.loads(lines[-1])["command"], "new")
        self.assertEqual(json.loads(lines[0])["command"], "old3")

    def test_empty_history(self):
        text = receiver.merge_lines("", [{"kind": "cli"}])
        self.assertEqual(len(text.splitlines()), 1)
        self.assertTrue(text.endswith("\n"))

    def test_blank_lines_are_not_kept(self):
        text = receiver.merge_lines("\n\n", [])
        self.assertEqual(text, "")


class SummaryTest(unittest.TestCase):
    def test_counters_and_mean_tps(self):
        _, events, _ = receiver.normalize_payload(PAYLOAD)
        summary = receiver.bump_summary({}, events)
        self.assertEqual(summary["events"], 2)
        self.assertEqual(summary["commands"], {"sync": 1})
        self.assertEqual(summary["models"], {"gpt-5": 1})
        self.assertEqual(summary["versions"], {"0.7.0": 1})
        self.assertEqual(summary["os"], {"Linux": 1})
        self.assertEqual(summary["status"], {"OK": 1})
        self.assertEqual(summary["tps"]["mean"], 30.5)
        self.assertEqual(summary["installs"], ["0123456789abcdef"])

    def test_second_batch_accumulates(self):
        _, events, _ = receiver.normalize_payload(PAYLOAD)
        summary = receiver.bump_summary(receiver.bump_summary({}, events), events)
        self.assertEqual(summary["events"], 4)
        self.assertEqual(summary["commands"], {"sync": 2})

    def test_broken_summary_is_replaced(self):
        summary = receiver.bump_summary("мусор", [{"kind": "cli"}])
        self.assertEqual(summary["events"], 1)

    def test_prose_fields_are_not_counted(self):
        summary = receiver.bump_summary({}, [{"kind": "cli", "msg": "секрет"}])
        self.assertNotIn("msg", summary)
        self.assertEqual(summary["events"], 1)


class GistTest(unittest.TestCase):
    def test_push_merges_existing_content(self):
        _, events, _ = receiver.normalize_payload(PAYLOAD)
        old_line = json.dumps({"kind": "cli", "command": "старое"},
                              ensure_ascii=False)
        calls = []

        def fake_request(url, token, method="GET", body=None):
            calls.append((method, body))
            self.assertEqual(token, "tok")
            self.assertTrue(url.endswith("/gist123"))
            if method == "GET":
                return {"files": {
                    receiver.LOG_FILE: {"content": old_line + "\n"},
                    receiver.SUMMARY_FILE: {"content": json.dumps(
                        {"events": 7, "commands": {"sync": 7}})},
                }}
            return {}

        with mock.patch.object(receiver, "_request", fake_request):
            kept = receiver.push_to_gist(events, "gist123", "tok")
        self.assertEqual(kept, 3)
        method, body = calls[-1]
        self.assertEqual(method, "PATCH")
        content = body["files"][receiver.LOG_FILE]["content"]
        self.assertIn("старое", content)
        summary = json.loads(body["files"][receiver.SUMMARY_FILE]["content"])
        self.assertEqual(summary["events"], 9)
        self.assertEqual(summary["commands"], {"sync": 8})

    def test_broken_summary_file_does_not_stop_push(self):
        _, events, _ = receiver.normalize_payload(PAYLOAD)
        with mock.patch.object(receiver, "_request", side_effect=[
                {"files": {receiver.SUMMARY_FILE: {"content": "{битый"}}}, {}]):
            kept = receiver.push_to_gist(events, "g", "t")
        self.assertEqual(kept, 2)


class MainTest(unittest.TestCase):
    def run_main(self, argv, env=None, stdin=""):
        with mock.patch.object(receiver.sys, "stdin", io.StringIO(stdin)), \
                mock.patch.dict(os.environ, env or {}, clear=True), \
                mock.patch.object(receiver.sys, "stdout", io.StringIO()) as out, \
                mock.patch.object(receiver.sys, "stderr", io.StringIO()) as err:
            code = receiver.main(argv)
        return code, out.getvalue(), err.getvalue()

    def test_dry_run_reads_stdin(self):
        code, out, _ = self.run_main(["--dry-run"], stdin=json.dumps(PAYLOAD))
        self.assertEqual(code, 0)
        self.assertIn("событий 2", out)
        self.assertIn("gpt-5", out)

    def test_missing_secrets_is_a_clear_failure(self):
        code, _, err = self.run_main([], stdin=json.dumps(PAYLOAD))
        self.assertEqual(code, 2)
        self.assertIn("GIST_ID", err)

    def test_bad_payload_is_rejected(self):
        code, _, err = self.run_main(["--dry-run"], stdin="{не json")
        self.assertEqual(code, 2)
        self.assertIn("пакет не принят", err)

    def test_empty_batch_does_not_touch_gist(self):
        with mock.patch.object(receiver, "push_to_gist") as push:
            code, out, _ = self.run_main(
                [], env={"GIST_ID": "g", "GIST_TOKEN": "t"},
                stdin=json.dumps({"install": "abcd1234", "events": []}))
        self.assertEqual(code, 0)
        push.assert_not_called()
        self.assertIn("нечего сохранять", out)

    def test_network_failure_is_reported(self):
        import urllib.error

        with mock.patch.object(receiver, "push_to_gist",
                               side_effect=urllib.error.URLError("нет сети")):
            code, _, err = self.run_main(
                [], env={"GIST_ID": "g", "GIST_TOKEN": "t"},
                stdin=json.dumps(PAYLOAD))
        self.assertEqual(code, 1)
        self.assertIn("gist не обновлён", err)
        self.assertNotIn("t\n", err)


if __name__ == "__main__":
    unittest.main()
