#!/usr/bin/env python3
"""Synthetic tests for tools/upgrade-spoke.py. A fake ssh runs the remote command
in a temporary home; no real host, SSH config or Drover state is touched."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / 'tools/upgrade-spoke.py'
FAKE_SSH = '''#!/bin/sh
# Record options, drop them and the host, then run the command like a remote login shell.
echo "$@" >> "$FAKE_HOME/ssh-calls"
while [ "$#" -gt 0 ]; do
  case "$1" in -o) shift 2 ;; -*) shift ;; *) break ;; esac
done
shift
cd "$FAKE_HOME" && HOME="$FAKE_HOME" exec sh -c "$*"
'''


def binary(path, label, broken=False):
    body = 'exit 1' if broken else f'echo "drover {label}"'
    path.write_text(f'#!/bin/sh\nif [ "$1" = --version ]; then {body}; exit 0; fi\necho spoke-running\n')
    path.chmod(0o755)


class UpgradeTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.home = self.root / 'home'
        (self.home / '.drover/spoke').mkdir(parents=True)
        for name in ['spoke-id', 'outbox.jsonl', 'journal.jsonl']:
            (self.home / '.drover/spoke' / name).write_text('keep ' + name)
        self.ssh = self.root / 'ssh'
        self.ssh.write_text(FAKE_SSH)
        self.ssh.chmod(0o755)
        self.remote = self.home / '.local/bin/drover'

    def run_script(self, new):
        env = dict(os.environ, FAKE_HOME=str(self.home))
        return subprocess.run([sys.executable, str(SCRIPT), '--ssh-bin', str(self.ssh), 'owner@box', str(new)],
                              capture_output=True, text=True, env=env)

    def state(self):
        return {p.name: p.read_text() for p in (self.home / '.drover/spoke').iterdir()}

    def test_fresh_install_reports_label_and_keeps_state(self):
        new = self.root / 'new'
        binary(new, '0.1.0 (abc1234 clean)')
        before = self.state()
        result = self.run_script(new)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('drover 0.1.0 (abc1234 clean)', result.stdout)
        self.assertEqual(self.state(), before)
        self.assertTrue(os.access(self.remote, os.X_OK))

    def test_upgrade_keeps_previous_binary_and_state(self):
        binary(self.remote.parent.mkdir(parents=True) or self.remote, '0.1.0 (old0000 clean)')
        new = self.root / 'new'
        binary(new, '0.1.0 (abc1234 clean)')
        before = self.state()
        result = self.run_script(new)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('drover 0.1.0 (old0000 clean) -> drover 0.1.0 (abc1234 clean)', result.stdout)
        out = subprocess.check_output([str(self.remote), '--version'], text=True)
        self.assertIn('abc1234', out)
        prev = subprocess.check_output([str(self.remote) + '.prev', '--version'], text=True)
        self.assertIn('old0000', prev)
        self.assertEqual(self.state(), before)

    def test_idempotent_when_label_matches(self):
        new = self.root / 'new'
        binary(new, '0.1.0 (abc1234 clean)')
        self.assertEqual(self.run_script(new).returncode, 0)
        before = self.remote.stat().st_mtime_ns
        result = self.run_script(new)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('already', result.stdout)
        self.assertEqual(self.remote.stat().st_mtime_ns, before)

    def test_failed_candidate_leaves_old_spoke_working(self):
        self.remote.parent.mkdir(parents=True)
        binary(self.remote, '0.1.0 (old0000 clean)')
        new = self.root / 'new'
        binary(new, '0.1.0 (abc1234 clean)', broken=True)
        result = self.run_script(new)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('old0000', subprocess.check_output([str(self.remote), '--version'], text=True))
        self.assertEqual([p.name for p in self.remote.parent.iterdir()], ['drover'])

    def test_no_host_key_options_are_added(self):
        new = self.root / 'new'
        binary(new, '0.1.0 (abc1234 clean)')
        self.run_script(new)
        calls = (self.home / 'ssh-calls').read_text()
        self.assertNotIn('StrictHostKeyChecking', calls)
        self.assertNotIn('UserKnownHostsFile', calls)


if __name__ == '__main__':
    unittest.main()
