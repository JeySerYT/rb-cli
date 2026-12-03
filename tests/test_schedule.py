"""Тесты планировщика: команды и файлы, без изменений в системе."""

import unittest
from unittest import mock

from rb_tui import schedule


class SyncCommandTest(unittest.TestCase):
    def test_frozen_build_uses_its_own_binary(self):
        with mock.patch.object(schedule.sys, "frozen", True, create=True), \
                mock.patch.object(schedule.sys, "executable", r"C:\x\rb-tui.exe"):
            cmd = schedule.sync_command()
        self.assertEqual(cmd[0], r"C:\x\rb-tui.exe")
        self.assertIn("--sync", cmd)
        self.assertIn("--probe-budget", cmd)
        self.assertIn("0", cmd)

    def test_python_fallback_runs_module(self):
        with mock.patch.object(schedule.shutil, "which", return_value=None), \
                mock.patch.object(schedule.sys, "frozen", False, create=True):
            cmd = schedule.sync_command()
        self.assertEqual(cmd[1:3], ["-m", "rb_tui"])
        self.assertEqual(cmd[-3:], ["--sync", "--probe-budget", "0"])


class WindowsTaskTest(unittest.TestCase):
    def test_run_value_quotes_paths(self):
        value = schedule.windows_run_value([r"C:\Program Files\rb-tui.exe", "--sync"])
        self.assertIn('"C:\\Program Files\\rb-tui.exe"', value)
        self.assertIn("--sync", value)

    def test_install_writes_run_key(self):
        with mock.patch.object(schedule, "_registry_set") as set_value:
            ok, msg = schedule.install(system="win32")
        self.assertTrue(ok)
        set_value.assert_called_once()
        self.assertIn("автозапуск", msg)

    def test_install_reports_registry_failure(self):
        with mock.patch.object(schedule, "_registry_set", side_effect=OSError("denied")):
            ok, msg = schedule.install(system="win32")
        self.assertFalse(ok)
        self.assertIn("denied", msg)

    def test_status_reads_run_key(self):
        with mock.patch.object(schedule, "_registry_get",
                               return_value="rb-tui --sync"):
            ok, msg = schedule.status(system="win32")
        self.assertTrue(ok)
        self.assertIn("--sync", msg)

    def test_uninstall_removes_run_key(self):
        with mock.patch.object(schedule, "_registry_delete", return_value=True):
            ok, msg = schedule.uninstall(system="win32")
        self.assertTrue(ok)
        self.assertIn("удалён", msg)


class SystemdTest(unittest.TestCase):
    def test_service_runs_sync(self):
        text = schedule.systemd_service_text(["/usr/bin/rb-tui", "--sync"])
        self.assertIn("Type=oneshot", text)
        self.assertIn("ExecStart=/usr/bin/rb-tui --sync", text)

    def test_service_quotes_paths_with_spaces(self):
        text = schedule.systemd_service_text(["/opt/my tools/rb-tui", "--sync"])
        self.assertIn("'/opt/my tools/rb-tui'", text)

    def test_timer_starts_on_boot_and_repeats(self):
        text = schedule.systemd_timer_text(6)
        self.assertIn("OnStartupSec=", text)
        self.assertIn("OnUnitActiveSec=6h", text)
        self.assertIn("WantedBy=timers.target", text)

    def test_install_enables_timer(self):
        with mock.patch.object(schedule, "_write"), \
                mock.patch.object(schedule.shutil, "which", return_value="/bin/systemctl"), \
                mock.patch.object(schedule, "_run", return_value=(True, "")) as run:
            ok, msg = schedule.install(system="linux")
        self.assertTrue(ok)
        self.assertIn("timer", msg)
        self.assertTrue(any("enable" in call.args[0] for call in run.call_args_list))


class LaunchdTest(unittest.TestCase):
    def test_plist_runs_at_load_and_interval(self):
        text = schedule.launchd_plist_text(["/usr/local/bin/rb-tui", "--sync"], 6)
        self.assertIn("<key>RunAtLoad</key><true/>", text)
        self.assertIn("<integer>21600</integer>", text)
        self.assertIn("<string>--sync</string>", text)

    def test_plist_escapes_arguments(self):
        text = schedule.launchd_plist_text(["/tmp/a&b"], 1)
        self.assertIn("/tmp/a&amp;b", text)
        self.assertNotIn("/tmp/a&b", text)


if __name__ == "__main__":
    unittest.main()
