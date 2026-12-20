"""Tests for flake-rate.py using tiny fake suites instead of Chrome."""
import importlib.util
import json
import os
import pathlib
import subprocess
import sys
import tempfile
import time
import unittest

spec = importlib.util.spec_from_file_location('flake_rate', pathlib.Path(__file__).with_name('flake-rate.py'))
flake = importlib.util.module_from_spec(spec)
spec.loader.exec_module(flake)


class FlakeRateTest(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.counter = pathlib.Path(self.dir.name) / 'count'

    def command(self, body):
        script = pathlib.Path(self.dir.name) / 'fake.py'
        script.write_text(body)
        return [sys.executable, str(script)]

    def test_all_passing_runs_are_counted(self):
        report = flake.measure(self.command('print("ok")'), 'fake', runs=3, load=0, cwd=self.dir.name)
        self.assertEqual(report['runs'], 3)
        self.assertEqual(report['tests']['fake'], {'passes': 3, 'failures': 0})
        self.assertEqual(report['failures'], [])

    def test_failures_are_grouped_by_assertion_message(self):
        body = f'''
import pathlib, sys
p = pathlib.Path({str(self.counter)!r})
n = int(p.read_text()) if p.exists() else 0
p.write_text(str(n + 1))
if n % 2:
    sys.stderr.write("AssertionError [ERR_ASSERTION]: collapsed groups survive refresh\\n")
    sys.exit(1)
'''
        report = flake.measure(self.command(body), 'fake', runs=4, load=0, cwd=self.dir.name)
        self.assertEqual(report['tests']['fake'], {'passes': 2, 'failures': 2})
        self.assertEqual(report['failure_reasons'], {'AssertionError [ERR_ASSERTION]: collapsed groups survive refresh': 2})
        self.assertEqual([f['run'] for f in report['failures']], [2, 4])

    def test_timeout_counts_as_failure(self):
        report = flake.measure(self.command('import time; time.sleep(30)'), 'fake', runs=1, load=0, cwd=self.dir.name, timeout=1)
        self.assertEqual(report['tests']['fake'], {'passes': 0, 'failures': 1})
        self.assertEqual(report['failure_reasons'], {'timeout after 1s': 1})

    def test_timeout_kills_the_whole_process_group(self):
        marker = pathlib.Path(self.dir.name) / 'child.pid'
        body = f'''
import pathlib, subprocess, sys, time
child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"])
pathlib.Path({str(marker)!r}).write_text(str(child.pid))
time.sleep(60)
'''
        flake.measure(self.command(body), 'fake', runs=1, load=0, cwd=self.dir.name, timeout=2)
        pid = int(marker.read_text())
        deadline = time.time() + 5
        while time.time() < deadline:
            try:
                os.kill(pid, 0)
            except ProcessLookupError:
                return
            time.sleep(0.1)
        os.kill(pid, 9)
        self.fail('child of a timed-out suite still running')

    def test_checks_array_is_reported_per_check(self):
        body = 'import json; print("noise"); print(json.dumps({"ok": True, "checks": ["a", "b"]}))'
        report = flake.measure(self.command(body), 'fake', runs=2, load=0, cwd=self.dir.name)
        self.assertEqual(report['tests']['fake'], {'passes': 2, 'failures': 0})
        self.assertEqual(report['tests']['a'], {'passes': 2, 'missing': 0})
        self.assertEqual(report['tests']['b'], {'passes': 2, 'missing': 0})

    def test_failed_run_counts_no_checks(self):
        body = f'''
import json, pathlib, sys
p = pathlib.Path({str(self.counter)!r})
n = int(p.read_text()) if p.exists() else 0
p.write_text(str(n + 1))
if n == 0:
    sys.stderr.write("Error: boom\\n"); sys.exit(1)
print(json.dumps({{"checks": ["a"]}}))
'''
        report = flake.measure(self.command(body), 'fake', runs=2, load=0, cwd=self.dir.name)
        self.assertEqual(report['tests']['fake'], {'passes': 1, 'failures': 1})
        self.assertEqual(report['tests']['a'], {'passes': 1, 'missing': 1})

    def test_timeout_text_in_output_is_not_a_tool_timeout(self):
        self.assertEqual(flake.failure_reason('retry timeout after 5s\n'), 'retry timeout after 5s')

    def test_invalid_runs_and_load_exit_1(self):
        for argv in (['--suite', 'x', '--runs', '0'], ['--suite', 'x', '--load', '-1']):
            with self.assertRaises(SystemExit) as caught:
                flake.parse_args(argv)
            self.assertEqual(caught.exception.code, 1)

    def test_cmd_mode_parses_and_excludes_suite(self):
        args = flake.parse_args(['--cmd', 'cargo test --locked --test e2e agents::', '--runs', '3'])
        self.assertEqual(args.cmd, 'cargo test --locked --test e2e agents::')
        self.assertIsNone(args.suite)
        for argv in (['--suite', 'x', '--cmd', 'true'], []):
            with self.assertRaises(SystemExit) as caught:
                flake.parse_args(argv)
            self.assertEqual(caught.exception.code, 1)

    def test_blank_cmd_exits_1_before_any_load_starts(self):
        for blank in (' ', '\t'):
            with self.assertRaises(SystemExit) as caught:
                flake.parse_args(['--cmd', blank])
            self.assertEqual(caught.exception.code, 1)

    def test_cmd_mode_runs_the_command_in_the_repo_root_and_counts_passes(self):
        command, cwd, name = flake.target_of(flake.parse_args(['--cmd', 'true']))
        self.assertEqual(command, ['true'])
        self.assertEqual(cwd, flake.ROOT)
        self.assertEqual(name, 'true')
        report = flake.measure(self.command('import sys; sys.exit(0)'), 'any command', runs=2, load=0, cwd=self.dir.name)
        self.assertEqual(report['tests']['any command'], {'passes': 2, 'failures': 0})

    def test_preflight_names_missing_binary_and_modules(self):
        root = pathlib.Path(self.dir.name)
        with self.assertRaises(SystemExit) as caught:
            flake.preflight(root)
        self.assertEqual(caught.exception.code, 1)
        
        (root / 'target/debug').mkdir(parents=True)
        (root / 'target/debug/drover').write_text('')
        with self.assertRaises(SystemExit) as caught:
            flake.preflight(root)
        (root / 'tests/browser/node_modules').mkdir(parents=True)
        flake.preflight(root)

    def test_dirty_flag_follows_the_working_tree(self):
        repo = pathlib.Path(self.dir.name) / 'repo'
        repo.mkdir()
        run = lambda *a: subprocess.run(['git', *a], cwd=repo, check=True, capture_output=True)
        run('init', '-q')
        run('-c', 'user.name=t', '-c', 'user.email=t@t', 'commit', '-q', '--allow-empty', '-m', 'x')
        self.assertFalse(flake.git_dirty(repo))
        (repo / 'f').write_text('x')
        self.assertTrue(flake.git_dirty(repo))
        report = flake.measure(self.command('pass'), 'fake', runs=1, load=0, cwd=self.dir.name)
        self.assertIn('dirty', report)

    def test_sigterm_stops_load_workers_and_the_suite_group(self):
        suite_pid = pathlib.Path(self.dir.name) / 'suite.pid'
        suite = self.command(f'import os, pathlib, time; pathlib.Path({str(suite_pid)!r}).write_text(str(os.getpid())); time.sleep(60)')
        driver = pathlib.Path(self.dir.name) / 'driver.py'
        driver.write_text(f'''
import importlib.util, sys
spec = importlib.util.spec_from_file_location("flake_rate", {str(pathlib.Path(flake.__file__))!r})
flake = importlib.util.module_from_spec(spec)
spec.loader.exec_module(flake)
start = flake.start_load
def traced(count):
    workers = start(count)
    print(" ".join(str(w.pid) for w in workers), flush=True)
    return workers
flake.start_load = traced
flake.measure({suite!r}, "fake", runs=1, load=2, cwd={self.dir.name!r})
''')
        child = subprocess.Popen([sys.executable, str(driver)], stdout=subprocess.PIPE, text=True)
        pids = [int(p) for p in child.stdout.readline().split()]
        deadline = time.time() + 10
        while not suite_pid.exists() and time.time() < deadline:
            time.sleep(0.05)
        pids.append(int(suite_pid.read_text()))
        child.terminate()
        child.wait(timeout=10)
        deadline = time.time() + 5
        alive = pids
        while alive and time.time() < deadline:
            alive = [p for p in alive if self.is_running(p)]
            time.sleep(0.1)
        for p in alive:
            os.kill(p, 9)
        self.assertEqual(alive, [], 'processes left running after SIGTERM')

    def test_sigterm_right_after_start_leaves_no_worker_and_exits_nonzero(self):
        driver = pathlib.Path(self.dir.name) / 'driver2.py'
        driver.write_text(f'''
import importlib.util, sys
spec = importlib.util.spec_from_file_location("flake_rate", {str(pathlib.Path(flake.__file__))!r})
flake = importlib.util.module_from_spec(spec)
spec.loader.exec_module(flake)
import time
start = flake.start_load
def slow(count):
    workers = start(count)
    time.sleep(0.6)  # a signal arriving here is the window under test
    return workers
flake.start_load = slow
print("ready", flush=True)
flake.measure([sys.executable, "-c", "import time; time.sleep(60)"], "fake", runs=1, load=6, cwd={self.dir.name!r})
''')
        for delay in (0.05, 0.2, 0.4, 0.8):
            child = subprocess.Popen([sys.executable, str(driver)], stdout=subprocess.PIPE, text=True)
            child.stdout.readline()
            time.sleep(delay)
            child.terminate()
            code = child.wait(timeout=15)
            tag = f'flake-rate-load-{child.pid}'
            time.sleep(0.3)
            left = subprocess.run(['pgrep', '-f', tag], capture_output=True, text=True).stdout.split()
            for pid in left:
                os.kill(int(pid), 9)
            self.assertEqual(left, [], f'workers left after SIGTERM at delay {delay}')
            self.assertNotEqual(code, 0, f'exit code after SIGTERM at delay {delay}')

    def test_children_do_not_inherit_blocked_signals(self):
        with flake.signals_blocked():
            workers = flake.start_load(1)
            ok, _, checks = flake.run_once(self.command('import json, signal; print(json.dumps({"checks": [str(sorted(int(s) for s in signal.pthread_sigmask(signal.SIG_BLOCK, [])))]}))'), self.dir.name, 20)
        try:
            self.assertTrue(ok)
            self.assertEqual(checks, ['[]'], 'the suite inherited a blocked signal mask')
            workers[0].terminate()
            workers[0].wait(timeout=5)  # raises if SIGTERM stayed blocked in the worker
        finally:
            flake.stop_load(workers)

    @staticmethod
    def is_running(pid):
        try:
            os.kill(pid, 0)
        except ProcessLookupError:
            return False
        done = subprocess.run(['ps', '-o', 'stat=', '-p', str(pid)], capture_output=True, text=True)
        return bool(done.stdout.strip()) and not done.stdout.strip().startswith('Z')

    def test_load_workers_start_and_stop(self):
        workers = flake.start_load(3)
        try:
            self.assertEqual(len(workers), 3)
            self.assertTrue(all(w.poll() is None for w in workers))
        finally:
            flake.stop_load(workers)
        self.assertTrue(all(w.poll() is not None for w in workers))

    def test_suite_command_points_at_browser_suite(self):
        root = pathlib.Path(self.dir.name)
        (root / 'tests/browser').mkdir(parents=True)
        (root / 'tests/browser/desktop-layout.test.mjs').write_text('')
        command, cwd = flake.suite_command('desktop-layout', root)
        self.assertEqual(command, ['node', 'desktop-layout.test.mjs'])
        self.assertEqual(cwd, root / 'tests/browser')
        with self.assertRaises(SystemExit):
            flake.suite_command('nope', root)

    def test_report_is_json_serialisable_with_commit_and_date(self):
        report = flake.measure(self.command('pass'), 'fake', runs=1, load=0, cwd=self.dir.name)
        text = json.dumps(report)
        self.assertIn('"commit"', text)
        self.assertRegex(report['date'], r'^\d{4}-\d{2}-\d{2}$')


if __name__ == '__main__':
    unittest.main()
