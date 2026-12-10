#!/usr/bin/env python3
"""Host-only fixture cleanup regression. No native manager is ever invoked."""
import contextlib
import importlib.util
import io
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock

spec = importlib.util.spec_from_file_location('native_service_acceptance', Path(__file__).with_name('native-service.py'))
fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)


def records(folder):
    state, evidence, unit = folder / 'dv24-service-synthetic', folder / 'evidence', folder / 'unit.plist'
    state.mkdir()
    evidence.mkdir()
    # The fixture root holds the config/ and state/ tiers; the service lives in state/.
    (state / 'config').mkdir()
    (state / 'state').mkdir()
    for name in ['state/state.json', 'config/config.toml', 'state/service.json', 'fixture-owner']:
        (state / name).write_bytes(('synthetic ' + name).encode())
    unit.write_bytes(b'synthetic native definition')
    (evidence / 'owner.json').write_bytes(b'synthetic evidence marker')
    return state, evidence, unit


def snapshot(folder):
    return {str(path.relative_to(folder)): path.read_bytes() for path in folder.rglob('*') if path.is_file()}


class FixtureCleanupTests(unittest.TestCase):
    def finish(self, state, evidence, cli, installed, preserve=False, failed=False):
        with contextlib.redirect_stdout(io.StringIO()) as output:
            fixture.finish_fixture(state, evidence, cli, installed, preserve, failed)
        return [json.loads(line) for line in output.getvalue().splitlines()]

    def test_failed_installed_fixture_preserves_first_failure_and_makes_no_manager_calls(self):
        for installed_flag in [True, False]:
            with self.subTest(installed_flag=installed_flag), tempfile.TemporaryDirectory(prefix='dv24-cleanup-host-') as name:
                folder = Path(name)
                state, evidence, unit = records(folder)
                first_failure = b'{"kind":"SyntheticFailure","service_failure":{"action":"start","exit":1,"stderr":"bounded refusal"}}'
                (evidence / 'failure.json').write_bytes(first_failure)
                before = snapshot(folder)
                def uninstall(action):
                    self.assertEqual(action, 'uninstall')
                    unit.unlink()
                    (state / 'state' / 'service.json').unlink()
                cli = Mock(side_effect=uninstall)
                output = self.finish(state, evidence, cli, installed_flag, failed=True)
                cli.assert_not_called()
                self.assertEqual(snapshot(folder), before)
                self.assertEqual((evidence / 'failure.json').read_bytes(), first_failure)
                self.assertEqual(output[-1]['cleanup'], 'failed-state-retained')
                self.assertTrue(output[-1]['service_still_installed'])
                self.assertFalse(output[-1]['exact_owned_uninstall_attempted'])

    def test_successful_cleanup_uninstalls_once_and_removes_only_fixture_state(self):
        with tempfile.TemporaryDirectory(prefix='dv24-cleanup-host-') as name:
            state, evidence, unit = records(Path(name))
            def uninstall(action):
                self.assertEqual(action, 'uninstall')
                unit.unlink()
                (state / 'state' / 'service.json').unlink()
            cli = Mock(side_effect=uninstall)
            self.finish(state, evidence, cli, True)
            cli.assert_called_once_with('uninstall')
            self.assertFalse(state.exists())
            self.assertFalse(unit.exists())
            self.assertEqual((evidence / 'owner.json').read_bytes(), b'synthetic evidence marker')

    def test_successful_already_uninstalled_fixture_needs_no_manager_call(self):
        with tempfile.TemporaryDirectory(prefix='dv24-cleanup-host-') as name:
            state, evidence, unit = records(Path(name))
            unit.unlink()
            (state / 'state' / 'service.json').unlink()
            cli = Mock()
            self.finish(state, evidence, cli, False)
            cli.assert_not_called()
            self.assertFalse(state.exists())
            self.assertTrue(evidence.exists())

    def test_successful_keep_enabled_handoff_retains_unit_state_and_evidence(self):
        with tempfile.TemporaryDirectory(prefix='dv24-cleanup-host-') as name:
            folder = Path(name)
            state, evidence, unit = records(folder)
            before = snapshot(folder)
            cli = Mock()
            self.finish(state, evidence, cli, True, preserve=True)
            cli.assert_not_called()
            self.assertEqual(snapshot(folder), before)

    def test_successful_run_cleanup_refusal_preserves_resources_and_bounded_evidence(self):
        with tempfile.TemporaryDirectory(prefix='dv24-cleanup-host-') as name:
            state, evidence, unit = records(Path(name))
            error = RuntimeError('synthetic cleanup refusal')
            error.service_failure = {'action': 'uninstall', 'exit': 1, 'stderr': 'bounded refusal'}
            cli = Mock(side_effect=error)
            self.finish(state, evidence, cli, True)
            cli.assert_called_once_with('uninstall')
            self.assertTrue(state.exists() and unit.exists() and (state / 'state' / 'service.json').exists())
            failure = json.loads((evidence / 'cleanup-failure.json').read_text())
            self.assertEqual(failure['service_failure'], error.service_failure)


if __name__ == '__main__':
    unittest.main()
