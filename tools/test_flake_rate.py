"""Tests for flake-rate.py using tiny fake suites instead of Chrome."""
import importlib.util
import json
import os
import pathlib
import sys
import tempfile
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
