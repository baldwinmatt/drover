#!/usr/bin/env python3
"""Synthetic tests for tools/upgrade-spoke.py. A fake ssh runs the remote command
in a temporary home; no real host, SSH config or Drover state is touched.
Run with PYTHONDONTWRITEBYTECODE=1 so no __pycache__ is created."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / 'tools/upgrade-spoke.py'
FAKE_SSH = '''#!/bin/sh
# Record the call, honour test knobs, drop options and the host, then run the
# command like a remote login shell would.
echo "$@" >> "$FAKE_HOME/ssh-calls"
[ -n "$FAKE_DOWN" ] && { echo "ssh: connect failed" >&2; exit 255; }
case "$*" in *"cat >"*) [ -n "$FAKE_FAIL_UPLOAD" ] && { echo "disk full" >&2; exit 1; } ;; esac
case "$*" in *"'-c' 'rm -f"*) [ -n "$FAKE_FAIL_RM" ] && { echo "rm lost" >&2; exit 1; } ;; esac
[ -n "$FAKE_NOHASH_BIN" ] && PATH="$FAKE_NOHASH_BIN:$PATH"
while [ "$#" -gt 0 ]; do
  case "$1" in --) shift; break ;; -o) shift 2 ;; -*) shift ;; *) break ;; esac
done
shift
cd "$FAKE_HOME" || exit 1
export HOME="$FAKE_HOME"
case "$*" in *"cat >"*) [ -n "$FAKE_TRUNCATE" ] && { head -c 20 | sh -c "$*"; exit $?; } ;; esac
exec sh -c "$*"
'''


def binary(path, label, staged=None, installed=None, token='', mode=0o755):
    """A fake drover. `staged` / `installed` override --version when it runs from
    a `.new` staging file or from its final place: 'hang', 'fail' or a label."""
    def behave(value):
        if value == 'hang':
            return 'sleep 30'
        if value == 'fail':
            return 'exit 1'
        if value == 'status124':
            return 'exit 124'
        return f'echo "drover {value}"'
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(
        '#!/bin/sh\n# ' + token + '\n'
        'if [ "$1" = --version ]; then\n'
        f'  case "$0" in *.new*) {behave(staged or label)} ;; *) {behave(installed or label)} ;; esac\n'
        '  exit 0\nfi\necho spoke-running\n')
    path.chmod(mode)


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
        self.new = self.root / 'new'

    def run_script(self, *extra, binary_path=None, env=None, timeout=60):
        full = dict(os.environ, FAKE_HOME=str(self.home), PYTHONDONTWRITEBYTECODE='1', **(env or {}))
        return subprocess.run([sys.executable, str(SCRIPT), '--ssh-bin', str(self.ssh), *extra,
                               'owner@box', str(binary_path or self.new)],
                              capture_output=True, text=True, env=full, timeout=timeout)

    def version(self, path):
        return subprocess.run([str(path), '--version'], capture_output=True, text=True).stdout.strip()

    def state(self):
        return {p.name: p.read_text() for p in (self.home / '.drover/spoke').iterdir()}

    def no_stage_files(self, folder=None):
        folder = folder or self.remote.parent
        self.assertEqual([p.name for p in folder.iterdir() if '.new' in p.name], [])

    def test_fresh_install_reports_label_and_keeps_state(self):
        binary(self.new, '0.1.0 (abc1234 clean)')
        before = self.state()
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('drover 0.1.0 (abc1234 clean)', result.stdout)
        self.assertEqual(self.state(), before)
        self.assertTrue(os.access(self.remote, os.X_OK))

    def test_upgrade_keeps_previous_binary_and_state(self):
        binary(self.remote, '0.1.0 (old0000 clean)')
        binary(self.new, '0.1.0 (abc1234 clean)')
        before = self.state()
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('drover 0.1.0 (old0000 clean) -> drover 0.1.0 (abc1234 clean)', result.stdout)
        self.assertIn('abc1234', self.version(self.remote))
        self.assertIn('old0000', self.version(str(self.remote) + '.prev'))
        self.assertEqual(self.state(), before)
        self.no_stage_files()

    def test_idempotent_when_label_and_content_match(self):
        binary(self.new, '0.1.0 (abc1234 clean)')
        self.assertEqual(self.run_script().returncode, 0)
        before = self.remote.stat().st_mtime_ns
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('already up to date', result.stdout)
        self.assertEqual(self.remote.stat().st_mtime_ns, before)
        self.no_stage_files()

    def test_same_label_different_content_is_replaced(self):
        binary(self.remote, '0.1.0 (abc1234 dirty)', token='one')
        binary(self.new, '0.1.0 (abc1234 dirty)', token='two')
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn('already up to date', result.stdout)
        self.assertIn('two', self.remote.read_text())

    def test_binary_the_local_machine_cannot_run_still_installs(self):
        # Cross-built: not runnable here (mode 0644), runnable on the host.
        binary(self.new, '0.1.0 (abc1234 clean)', mode=0o644)
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn('abc1234', self.version(self.remote))

    def test_expect_label_mismatch_aborts_and_leaves_old_working(self):
        binary(self.remote, '0.1.0 (old0000 clean)')
        binary(self.new, '0.1.0 (abc1234 clean)')
        result = self.run_script('--expect-label', 'drover 0.1.0 (other00 clean)')
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('unchanged', result.stderr)
        self.assertIn('old0000', self.version(self.remote))
        self.no_stage_files()

    def test_expect_label_match_installs(self):
        binary(self.new, '0.1.0 (abc1234 clean)')
        result = self.run_script('--expect-label', 'drover 0.1.0 (abc1234 clean)')
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_candidate_that_fails_on_the_host_leaves_old_spoke_and_prev_intact(self):
        binary(self.remote, '0.1.0 (old0000 clean)')
        binary(Path(str(self.remote) + '.prev'), '0.1.0 (prev000 clean)')
        binary(self.new, '0.1.0 (abc1234 clean)', staged='fail')
        result = self.run_script()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('unchanged', result.stderr)
        self.assertIn('old0000', self.version(self.remote))
        self.assertIn('prev000', self.version(str(self.remote) + '.prev'))
        self.no_stage_files()

    def test_failed_upload_says_so_and_leaves_old_spoke(self):
        binary(self.remote, '0.1.0 (old0000 clean)')
        binary(self.new, '0.1.0 (abc1234 clean)')
        result = self.run_script(env={'FAKE_FAIL_UPLOAD': '1'})
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('upload failed', result.stderr)
        self.assertIn('unchanged', result.stderr)
        self.assertIn('old0000', self.version(self.remote))

    def test_installed_binary_that_breaks_after_swap_is_rolled_back(self):
        binary(self.remote, '0.1.0 (old0000 clean)')
        binary(self.new, '0.1.0 (abc1234 clean)', installed='fail')
        result = self.run_script()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('restored', result.stderr)
        self.assertIn('old0000', self.version(self.remote))
        self.assertIn('old0000', result.stderr)
        self.no_stage_files()

    def test_first_install_that_breaks_after_swap_is_removed(self):
        binary(self.new, '0.1.0 (abc1234 clean)', installed='fail')
        result = self.run_script()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('removed', result.stderr)
        self.assertFalse(self.remote.exists())

    def test_installed_label_differing_from_staged_is_rolled_back(self):
        binary(self.remote, '0.1.0 (old0000 clean)')
        binary(self.new, '0.1.0 (abc1234 clean)', installed='0.1.0 (zzzzzzz clean)')
        result = self.run_script()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('old0000', self.version(self.remote))

    def test_broken_installed_binary_does_not_replace_a_good_prev(self):
        binary(self.remote, '0.1.0 (old0000 clean)', installed='fail')
        binary(Path(str(self.remote) + '.prev'), '0.1.0 (prev000 clean)')
        binary(self.new, '0.1.0 (abc1234 clean)')
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('prev000', self.version(str(self.remote) + '.prev'))
        self.assertIn('abc1234', self.version(self.remote))

    def test_hung_staged_version_times_out_and_cleans_up(self):
        binary(self.remote, '0.1.0 (old0000 clean)')
        binary(self.new, '0.1.0 (abc1234 clean)', staged='hang')
        started = time.monotonic()
        result = self.run_script('--timeout', '1', timeout=25)
        self.assertLess(time.monotonic() - started, 20)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('timed out', result.stderr)
        self.assertIn('old0000', self.version(self.remote))
        self.no_stage_files()

    def test_unreachable_host_is_not_treated_as_no_binary(self):
        binary(self.new, '0.1.0 (abc1234 clean)')
        result = self.run_script(env={'FAKE_DOWN': '1'})
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('connect failed', result.stderr)
        self.assertNotIn('upload failed', result.stderr)

    def test_bare_name_installs_under_home_not_through_remote_path(self):
        stale = self.root / 'stalebin'
        binary(stale / 'drover', '0.1.0 (stale00 clean)')
        binary(self.new, '0.1.0 (abc1234 clean)')
        path = os.environ['PATH'] + os.pathsep + str(stale)
        result = self.run_script('--remote-path', 'drover', env={'PATH': path})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn('already up to date', result.stdout)
        self.assertIn('abc1234', self.version(self.home / 'drover'))

    def test_tilde_path_expands_to_the_host_home(self):
        binary(self.new, '0.1.0 (abc1234 clean)')
        result = self.run_script('--remote-path', '~/opt/drover')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('abc1234', self.version(self.home / 'opt/drover'))
        self.assertFalse((self.home / '~').exists())

    def test_path_with_space_and_quote_is_safe(self):
        binary(self.new, '0.1.0 (abc1234 clean)')
        result = self.run_script('--remote-path', "my dir/it's $HOME;drover")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('abc1234', self.version(self.home / "my dir/it's $HOME;drover"))
        self.no_stage_files(self.home / 'my dir')

    def test_directory_empty_or_slash_path_is_refused_before_staging(self):
        (self.home / 'dd').mkdir()
        binary(self.new, '0.1.0 (abc1234 clean)')
        for path in ['dd', '', 'dd/', '~', '.']:
            with self.subTest(path=path):
                result = self.run_script('--remote-path', path)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn('nothing was changed', result.stderr)
                self.assertNotIn('already broken', result.stderr)
                self.assertEqual(sorted(p.name for p in (self.home / 'dd').iterdir()), [])
                self.assertEqual([p.name for p in self.home.iterdir() if '.new' in p.name], [])

    def test_another_runs_staged_file_is_not_touched(self):
        other = Path(str(self.remote) + '.new')
        other.parent.mkdir(parents=True)
        other.write_text('another run staging')
        binary(self.new, '0.1.0 (abc1234 clean)')
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(other.read_text(), 'another run staging')

    def test_truncated_upload_is_detected_before_running_it(self):
        binary(self.remote, '0.1.0 (old0000 clean)')
        binary(self.new, '0.1.0 (abc1234 clean)')
        result = self.run_script(env={'FAKE_TRUNCATE': '1'})
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('does not match', result.stderr)
        self.assertIn('unchanged', result.stderr)
        self.assertIn('old0000', self.version(self.remote))
        self.no_stage_files()

    def test_no_hash_tool_never_claims_up_to_date_on_the_label_alone(self):
        stubs = self.root / 'stubs'
        stubs.mkdir()
        for name in ['sha256sum', 'shasum']:
            (stubs / name).write_text('#!/bin/sh\nexit 1\n')
            (stubs / name).chmod(0o755)
        binary(self.remote, '0.1.0 (abc1234 dirty)', token='one')
        binary(self.new, '0.1.0 (abc1234 dirty)', token='two')
        result = self.run_script(env={'FAKE_NOHASH_BIN': str(stubs)})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn('already up to date', result.stdout)
        self.assertIn('two', self.remote.read_text())

    def test_remote_timeout_status_reads_as_timed_out(self):
        binary(self.remote, '0.1.0 (old0000 clean)')
        binary(self.new, '0.1.0 (abc1234 clean)', staged='status124')
        result = self.run_script()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('timed out', result.stderr)

    def test_failed_cleanup_after_a_good_install_is_a_warning(self):
        binary(self.new, '0.1.0 (abc1234 clean)')
        result = self.run_script(env={'FAKE_FAIL_RM': '1'})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('warning', result.stderr)
        self.assertIn('abc1234', self.version(self.remote))

    def test_path_keeps_trailing_space(self):
        binary(self.new, '0.1.0 (abc1234 clean)')
        result = self.run_script('--remote-path', 'sp ')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue((self.home / 'sp ').exists())

    def test_no_host_key_options_are_added(self):
        binary(self.new, '0.1.0 (abc1234 clean)')
        self.run_script()
        calls = (self.home / 'ssh-calls').read_text()
        self.assertNotIn('StrictHostKeyChecking', calls)
        self.assertNotIn('UserKnownHostsFile', calls)


if __name__ == '__main__':
    unittest.main()
