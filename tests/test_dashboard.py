from contextlib import redirect_stdout
from http.server import HTTPServer
from rb_tui import console
from rb_tui import dashboard, metrics
from rb_tui import export
from rb_tui import render
from rb_tui.dashboard_view import build_model_detail
from rb_tui.dashboard_view import build_view
from unittest import mock
import io
import json
import os
import tempfile
import threading
import unittest
import urllib.error
import urllib.request


def sample():
    data = {}
    for _ in range(3):
        data = metrics.add_metric(data, "alpha/model", "OK", 1.0, 2.0, 11, tts=1.5)
    return data


class ServeStateTest(unittest.TestCase):
    """`serve stop` и `serve status` опираются на serve.json в папке кеша."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.state = os.path.join(self.tmp.name, "serve.json")
        patcher = mock.patch.object(dashboard, "SERVE_STATE", self.state)
        patcher.start()
        self.addCleanup(patcher.stop)

    def listen(self):
        """Настоящий сокет на свободном порту: проверка `_port_open`."""
        # ThreadingHTTPServer: проверочный коннект не должен блокировать цикл.
        server = dashboard.ThreadingHTTPServer(
            ("127.0.0.1", 0), dashboard.DashboardHandler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        # addCleanup исполняется LIFO: сначала shutdown, потом close, потом join.
        self.addCleanup(thread.join)
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        return server, server.server_address[1]

    def test_status_without_state_is_not_running(self):
        info = dashboard.serve_status()
        self.assertFalse(info["running"])
        self.assertEqual(info["url"], "http://127.0.0.1:9090")
        self.assertIsNone(info["pid"])

    def test_state_roundtrip(self):
        _server, port = self.listen()
        dashboard._state_write("127.0.0.1", port)
        info = dashboard.serve_status()
        self.assertTrue(info["running"])
        self.assertEqual(info["port"], port)
        self.assertEqual(info["pid"], os.getpid())
        self.assertGreaterEqual(info["uptime"], 0)

    def test_stop_falls_back_to_the_port_when_pid_is_gone(self):
        server, port = self.listen()
        dashboard._state_write("127.0.0.1", port)
        with open(self.state, encoding="utf-8") as f:
            payload = json.load(f)
        payload["pid"] = 99999999
        with open(self.state, "w", encoding="utf-8") as f:
            json.dump(payload, f)
        ok, message = dashboard.stop_serve()
        self.assertFalse(ok, message)
        self.assertIn("99999999", message)

    def test_stop_without_state_reports_and_keeps_quiet(self):
        ok, message = dashboard.stop_serve()
        self.assertFalse(ok)
        self.assertIn("не запущен", message)

    def free_port(self):
        """Порт, который точно никто не слушает (гонка пренебрежимо мала)."""
        with HTTPServer(("127.0.0.1", 0), dashboard.DashboardHandler) as probe:
            return probe.server_address[1]

    def test_stale_state_is_dropped(self):
        _server, port = self.listen()
        dashboard._state_write("127.0.0.1", self.free_port())
        ok, message = dashboard.stop_serve()
        self.assertFalse(ok)
        self.assertIn("никто не слушает", message)
        self.assertFalse(os.path.exists(self.state))

    def test_broken_state_file_is_not_fatal(self):
        with open(self.state, "w", encoding="utf-8") as f:
            f.write("{ не json")
        self.assertFalse(dashboard.serve_status()["running"])
        ok, _message = dashboard.stop_serve()
        self.assertFalse(ok)

    def test_kill_rejects_junk_pids(self):
        for pid in (None, "", "abc"):
            self.assertFalse(dashboard._kill(pid))

    def test_serve_writes_state_then_removes_it(self):
        seen = {}

        class FakeServer:
            def __init__(self, addr, handler):
                self.addr = addr

            def serve_forever(self):
                # Пока дашборд работает, `serve stop` обязан найти его.
                with open(self.state_path, encoding="utf-8") as f:
                    seen.update(json.load(f))
                seen["exists"] = os.path.exists(self.state_path)
                raise KeyboardInterrupt

            def server_close(self):
                pass

        port = self.free_port()
        FakeServer.state_path = self.state
        with redirect_stdout(io.StringIO()), \
                mock.patch.object(dashboard, "ThreadingHTTPServer", FakeServer):
            dashboard.serve(host="127.0.0.1", port=port)
        self.assertTrue(seen["exists"])
        self.assertEqual(seen["port"], port)
        self.assertEqual(seen["pid"], os.getpid())
        self.assertFalse(os.path.exists(self.state))


class DashboardHttpTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.server = HTTPServer(("127.0.0.1", 0), dashboard.DashboardHandler)
        cls.port = cls.server.server_address[1]
        cls.thread = threading.Thread(target=cls.server.serve_forever, daemon=True)
        cls.thread.start()

    @classmethod
    def tearDownClass(cls):
        cls.server.shutdown()
        cls.server.server_close()
        cls.thread.join(timeout=5)

    def setUp(self):
        data = sample()
        for patcher in (
            mock.patch.object(dashboard, "load_metrics", return_value=data),
            mock.patch.object(dashboard, "load_catalog_owned", return_value={"alpha/model": "deepseek"}),
            mock.patch.object(dashboard, "load_tags", return_value={"alpha/model": "coding"}),
            mock.patch.object(dashboard, "load_history", return_value=[]),
        ):
            patcher.start()
            self.addCleanup(patcher.stop)

    def get(self, path):
        with urllib.request.urlopen(f"http://127.0.0.1:{self.port}{path}", timeout=5) as r:
            return r.status, r.headers, r.read().decode()

    def test_health_reports_version_and_uptime(self):
        status, _, body = self.get("/health")
        self.assertEqual(status, 200)
        data = json.loads(body)
        self.assertEqual(data["status"], "ok")
        self.assertIn("version", data)
        self.assertIn("uptime_seconds", data)

    def test_rejects_non_loopback_host(self):
        self.server.allowed_hosts = {"127.0.0.1", "localhost", "::1"}
        self.addCleanup(setattr, self.server, "allowed_hosts", None)
        import socket
        s = socket.create_connection(("127.0.0.1", self.port), timeout=5)
        s.sendall(b"GET /health HTTP/1.1\r\nHost: evil.example\r\nConnection: close\r\n\r\n")
        data = b""
        while True:
            chunk = s.recv(4096)
            if not chunk:
                break
            data += chunk
        s.close()
        self.assertEqual(data.split(b"\r\n")[0], b"HTTP/1.0 400 Bad Request")

    def test_accepts_ipv6_host_header(self):
        self.server.allowed_hosts = {"127.0.0.1", "localhost", "::1"}
        self.addCleanup(setattr, self.server, "allowed_hosts", None)
        import socket
        s = socket.create_connection(("127.0.0.1", self.port), timeout=5)
        host = f"Host: [::1]:{self.port}\r\nConnection: close\r\n\r\n"
        s.sendall(f"GET /health HTTP/1.1\r\n{host}".encode())
        data = b""
        while True:
            chunk = s.recv(4096)
            if not chunk:
                break
            data += chunk
        s.close()
        self.assertEqual(data.split(b"\r\n")[0], b"HTTP/1.0 200 OK")

    def test_api_view_has_owner_tag_and_error_fields(self):
        status, _, body = self.get("/api/view")
        self.assertEqual(status, 200)
        model = json.loads(body)["models"][0]
        self.assertEqual(model["owner"], "deepseek")
        self.assertEqual(model["tag"], "coding")
        self.assertIn("last_error", model)

    def test_api_model_returns_detail(self):
        status, _, body = self.get("/api/model/alpha%2Fmodel")
        self.assertEqual(status, 200)
        data = json.loads(body)
        self.assertEqual(data["model"], "alpha/model")
        self.assertIn("history", data)

    def test_unknown_path_is_404(self):
        with self.assertRaises(urllib.error.HTTPError) as ctx:
            self.get("/nope")
        self.assertEqual(ctx.exception.code, 404)
        ctx.exception.close()

    def test_index_has_drawer(self):
        status, _, body = self.get("/")
        self.assertEqual(status, 200)
        self.assertIn('id="drawer"', body)


if __name__ == "__main__":
    unittest.main()


def sample_metrics():
    data = {}
    for _ in range(3):
        data = metrics.add_metric(
            data, "alpha/model", "OK", 1.0, 2.0, 11, tts=1.5)
    for _ in range(3):
        data = metrics.add_metric(
            data, "beta/model", "ERR", None, 0.2, 0, msg="no_channel_for_model")
    return data


class BuildViewTest(unittest.TestCase):
    def test_counts_and_averages(self):
        view = build_view(sample_metrics())

        self.assertEqual(view["counts"]["stable"], 1)
        self.assertEqual(view["counts"]["dead"], 1)
        self.assertEqual(view["checks"], 6)
        self.assertAlmostEqual(view["averages"]["ttft"], 1.0)
        self.assertAlmostEqual(view["averages"]["tts"], 1.5)
        self.assertAlmostEqual(view["averages"]["tps"], 11.0)
        self.assertAlmostEqual(view["averages"]["success"], 50.0)
        self.assertIsInstance(view["health"], int)

    def test_stable_models_come_first(self):
        view = build_view(sample_metrics())
        self.assertEqual(view["models"][0]["id"], "alpha/model")
        self.assertEqual(view["models"][0]["status"], "stable")
        self.assertEqual(view["models"][1]["id"], "beta/model")

    def test_empty_metrics(self):
        view = build_view({})
        self.assertEqual(view["models"], [])
        self.assertEqual(view["checks"], 0)
        self.assertEqual(view["counts"], {"stable": 0, "unstable": 0, "dead": 0, "unknown": 0})
        self.assertIsNone(view["averages"]["tts"])
        self.assertEqual(view["health"], 50)

    def test_owner_tag_and_last_error(self):
        data = sample_metrics()
        view = build_view(
            data,
            owned={"alpha/model": "deepseek"},
            tags={"beta/model": "coding"},
        )
        by_id = {m["id"]: m for m in view["models"]}
        self.assertEqual(by_id["alpha/model"]["owner"], "deepseek")
        self.assertEqual(by_id["beta/model"]["tag"], "coding")
        self.assertEqual(by_id["beta/model"]["last_error"], "no_channel_for_model")

    def test_model_detail_uses_history(self):
        from rb_tui.dashboard_view import build_model_detail
        data = sample_metrics()
        detail = build_model_detail(data, "alpha/model")
        self.assertEqual(detail["model"], "alpha/model")
        self.assertEqual(len(detail["history"]), 3)
        self.assertEqual(detail["stats"]["status"], "stable")
        self.assertIsNone(build_model_detail(data, "missing"))


class RenderHtmlTest(unittest.TestCase):
    def test_embeds_initial_data(self):
        html = dashboard.render_html(build_view(sample_metrics()))
        self.assertNotIn("__INITIAL__", html)
        self.assertIn("alpha/model", html)
        self.assertIn('id="kpi-tts"', html)
        self.assertIn('id="drawer"', html)
        self.assertIn('href="/export.csv"', html)

    def test_escapes_script_breakout(self):
        data = metrics.add_metric(
            {}, "bad</script><b>x", "OK", 1.0, 2.0, 11, tts=1.5)
        html = dashboard.render_html(build_view(data))
        self.assertNotIn("bad</script>", html)
        self.assertIn("bad\\u003c/script", html)


if __name__ == "__main__":
    unittest.main()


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


class ReconfigureTest(unittest.TestCase):
    def test_stream_without_reconfigure_is_skipped(self):
        self.assertFalse(console._reconfigure(io.StringIO()))

    def test_stream_gets_utf8_and_replacement(self):
        stream = mock.Mock()
        self.assertTrue(console._reconfigure(stream))
        stream.reconfigure.assert_called_once_with(
            encoding="utf-8", errors="replace",
        )

    def test_failure_is_not_fatal(self):
        stream = mock.Mock()
        stream.reconfigure.side_effect = ValueError("closed")
        self.assertFalse(console._reconfigure(stream))

    def test_setup_returns_bool(self):
        self.assertIsInstance(console.setup(), bool)


class ColorTest(unittest.TestCase):
    def test_non_tty_has_no_color(self):
        self.assertFalse(console.can_color(mock.Mock(isatty=lambda: False)))

    def test_broken_stream_has_no_color(self):
        stream = mock.Mock()
        stream.isatty.side_effect = OSError("closed")
        self.assertFalse(console.can_color(stream))


class WaitTest(unittest.TestCase):
    @unittest.skipIf(os.name == "nt", "на Windows пауза включена")
    def test_no_pause_outside_windows(self):
        with mock.patch("builtins.input") as read:
            console.wait_before_exit()
        read.assert_not_called()


if __name__ == "__main__":
    unittest.main()


SAMPLE = {
    "model-x": [
        {"ts": "2026-01-01 00:00", "status": "OK", "ttft": 1.0,
         "total_time": 1.0, "tokens": 3},
        {"ts": "2026-01-01 01:00", "status": "OK", "ttft": 2.0,
         "total_time": 2.0, "tokens": 4},
        {"ts": "2026-01-01 02:00", "status": "OK", "ttft": 1.5,
         "total_time": 1.5, "tokens": 3},
    ],
}


class ExportTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        patcher = mock.patch.object(export, "load_metrics", return_value=SAMPLE)
        patcher.start()
        self.addCleanup(patcher.stop)

    def test_json_to_stdout(self):
        data = json.loads(export.export_json())
        self.assertEqual(data["total_models"], 1)
        self.assertEqual(data["models"]["model-x"]["status"], "stable")

    def test_json_to_file(self):
        path = os.path.join(self.tmp.name, "out.json")
        self.assertEqual(export.export_json(path), path)
        with open(path, encoding="utf-8") as f:
            data = json.load(f)
        self.assertIn("model-x", data["models"])

    def test_csv_to_stdout(self):
        text = export.export_csv()
        lines = text.splitlines()
        self.assertTrue(lines[0].startswith("model,status"))
        self.assertIn("model-x", lines[1])

    def test_csv_to_file(self):
        path = os.path.join(self.tmp.name, "out.csv")
        self.assertEqual(export.export_csv(path), path)
        with open(path, encoding="utf-8") as f:
            self.assertIn("model-x", f.read())

    def test_html_to_stdout(self):
        html = export.export_html()
        self.assertIn("<!DOCTYPE html>", html)
        self.assertIn("model-x", html)

    def test_html_escapes_model_id(self):
        evil = "<img src=x onerror=alert(1)>"
        with mock.patch.object(export, "load_metrics",
                               return_value={evil: SAMPLE["model-x"]}):
            html = export.export_html()
        self.assertNotIn(evil, html)
        self.assertIn("&lt;img", html)

    def test_csv_quotes_commas(self):
        mid = "vendor,model"
        with mock.patch.object(export, "load_metrics",
                               return_value={mid: SAMPLE["model-x"]}):
            text = export.export_csv()
        self.assertIn('"vendor,model"', text.splitlines()[1])

    def test_csv_neutralizes_formula_prefix(self):
        mid = "=HYPERLINK(1)"
        with mock.patch.object(export, "load_metrics",
                               return_value={mid: SAMPLE["model-x"]}):
            text = export.export_csv()
        self.assertIn("'=HYPERLINK(1)", text.splitlines()[1])

    def test_html_to_file(self):
        path = os.path.join(self.tmp.name, "out.html")
        self.assertEqual(export.export_html(path), path)
        with open(path, encoding="utf-8") as f:
            self.assertIn("ReformBoss Dashboard", f.read())


if __name__ == "__main__":
    unittest.main()
