"""Regression tests for SSH fault-fixture dispatch."""
import json
import os
from pathlib import Path
import select
import subprocess
import tempfile
import time
import unittest


class FakeSshTests(unittest.TestCase):
    def test_release_hold_alone_dispatches_through_source_relay(self):
        fixture = Path(__file__).resolve().parents[1] / 'tests/fixtures/fake-ssh.sh'
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            responder = root / 'responder'
            responder.write_text('#!/bin/sh\nwhile read -r line; do echo \'{"ok":true}\'; done\n')
            responder.chmod(0o700)
            hold = root / 'hold'
            hold.touch()
            env = {k: v for k, v in os.environ.items() if not k.startswith('FAKE_SSH_')}
            env['FAKE_SSH_RELEASE_HOLD'] = str(hold)
            child = subprocess.Popen([str(fixture), '-T', 'fake', str(responder)],
                                     stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                     stderr=subprocess.PIPE, env=env)
            try:
                child.stdin.write(json.dumps({'op': 'source', 'operation': {'action': 'release'}}).encode() + b'\n')
                child.stdin.flush()
                deadline = time.monotonic() + 2
                observed = Path(str(hold) + '.observed')
                while not observed.exists() and time.monotonic() < deadline:
                    time.sleep(.01)
                self.assertTrue(observed.exists(), 'release-only hold never reached source relay')
                self.assertFalse(select.select([child.stdout], [], [], 0)[0], 'held reply escaped')
                hold.unlink()
                stdout, stderr = child.communicate(timeout=3)
                self.assertEqual(child.returncode, 0, stderr)
                self.assertEqual(json.loads(stdout), {'ok': True})
            finally:
                hold.unlink(missing_ok=True)
                if child.poll() is None:
                    child.kill()
                child.communicate()


if __name__ == '__main__':
    unittest.main()
