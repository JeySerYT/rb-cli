"""Тесты автозапуска фонового агента: команды и файлы, без изменений в системе."""

import unittest
from unittest import mock

from rb_tui import schedule


class AgentCommandTest(unittest.TestCase):
    def test_frozen_build_uses_its_own_binary(self):
        with mock.patch.object(schedule.sys, "frozen", True, create=True), \
                mock.patch.object(schedule.sys, "executable", r"C:\x\rb-tui.exe"):
            cmd = schedule.agent_command(300, 1)
        self.assertEqual(cmd[0], r"C:\x\rb-tui.exe")
        self.assertEqual(cmd[1:], ["--daemon", "--every", "300",
                                   "--probe-budget", "1"])

    def test_python_fallback_runs_module(self):
        with mock.patch.object(schedule.shutil, "which", return_value=None), \
                mock.patch.object(schedule.sys, "frozen", False, create=True):
            cmd = schedule.agent_command(600, 2)
        self.assertEqual(cmd[1:3], ["-m", "rb_tui"])
        self.assertEqual(cmd[-5:], ["--daemon", "--every", "600",
                                    "--probe-budget", "2"])

    def test_human_every(self):
        self.assertEqual(schedule.human_every(300), "5 мин")
        self.assertEqual(schedule.human_every(7200), "2 ч")
        self.assertEqual(schedule.human_every(45), "45 с")


class WindowsTaskTest(unittest.TestCase):
    def test_run_value_quotes_paths(self):
        value = schedule.windows_run_value(
            [r"C:\Program Files\rb-tui.exe", "--daemon"])
        self.assertIn('"C:\\Program Files\\rb-tui.exe"', value)
        self.assertIn("--daemon", value)

    def test_launcher_hides_window_and_escapes_quotes(self):
        text = schedule.windows_launcher_text(
            [r"C:\Program Files\rb-tui.exe", "--daemon"])
        self.assertIn("sh.Run", text)
        self.assertIn(", 0, False", text)
        self.assertIn('""C:\\Program Files\\rb-tui.exe""', text)

    def test_install_writes_run_key(self):
        with mock.patch.object(schedule, "_write"), \
                mock.patch.object(schedule, "_registry_set") as set_value, \
                mock.patch.object(schedule, "_start_now", return_value=True):
            ok, msg = schedule.install(system="win32")
        self.assertTrue(ok)
        set_value.assert_called_once()
        self.assertIn("wscript.exe", set_value.call_args.args[0])
        self.assertIn("5 мин", msg)

    def test_install_reports_registry_failure(self):
        with mock.patch.object(schedule, "_write"), \
                mock.patch.object(schedule, "_registry_set",
                                  side_effect=OSError("denied")):
            ok, msg = schedule.install(system="win32")
        self.assertFalse(ok)
        self.assertIn("denied", msg)

    def test_status_reads_run_key(self):
        with mock.patch.object(schedule, "_registry_get",
                               return_value="wscript.exe agent.vbs"):
            ok, msg = schedule.status(system="win32")
        self.assertTrue(ok)
        self.assertIn("wscript.exe", msg)

    def test_uninstall_removes_run_key(self):
        with mock.patch.object(schedule, "_registry_delete", return_value=True), \
                mock.patch.object(schedule.os, "remove"):
            ok, msg = schedule.uninstall(system="win32")
        self.assertTrue(ok)
        self.assertIn("удалён", msg)


class SystemdTest(unittest.TestCase):
    def test_service_runs_daemon(self):
        text = schedule.systemd_service_text(
            ["/usr/bin/rb-tui", "--daemon", "--every", "300"])
        self.assertIn("Type=simple", text)
        self.assertIn("ExecStart=/usr/bin/rb-tui --daemon --every 300", text)
        self.assertIn("Restart=on-failure", text)

    def test_service_quotes_paths_with_spaces(self):
        text = schedule.systemd_service_text(
            ["/opt/my tools/rb-tui", "--daemon"])
        self.assertIn("'/opt/my tools/rb-tui'", text)

    def test_install_enables_service(self):
        with mock.patch.object(schedule, "_write"), \
                mock.patch.object(schedule.shutil, "which",
                                  return_value="/bin/systemctl"), \
                mock.patch.object(schedule, "_run", return_value=(True, "")) as run:
            ok, msg = schedule.install(system="linux")
        self.assertTrue(ok)
        self.assertIn("systemd", msg)
        self.assertTrue(any("enable" in call.args[0]
                            for call in run.call_args_list))


class LaunchdTest(unittest.TestCase):
    def test_plist_runs_at_load_and_keeps_alive(self):
        text = schedule.launchd_plist_text(
            ["/usr/local/bin/rb-tui", "--daemon", "--every", "300"])
        self.assertIn("<key>RunAtLoad</key><true/>", text)
        self.assertIn("<key>KeepAlive</key><true/>", text)
        self.assertIn("<string>--daemon</string>", text)

    def test_plist_escapes_arguments(self):
        text = schedule.launchd_plist_text(["/tmp/a&b"])
        self.assertIn("/tmp/a&amp;b", text)
        self.assertNotIn("/tmp/a&b", text)


if __name__ == "__main__":
    unittest.main()
