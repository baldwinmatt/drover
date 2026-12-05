#!/usr/bin/env python3
"""Host-only preflight regression: every native subprocess call is mocked."""
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import native_service_artifacts as artifacts


class LaunchAgentAbsenceTests(unittest.TestCase):
    uid = 501
    label = 'org.drover.hub.synthetic-preflight'

    def diagnostic(self, label=None, uid=None):
        return f'Bad request.\nCould not find service "{label or self.label}" in domain for user gui: {uid or self.uid}\n'.encode()

    def probe_preflight(self, folder, response):
        state = folder / 'state'
        unit = folder / 'synthetic.plist'
        binary, source = folder / 'binary', folder / 'source'
        binary.write_bytes(b'synthetic executable bytes')
        source.write_text('synthetic service source')
        evidence = folder / 'dv24-service-evidence-host-only'
        identity = (state, self.uid, 'launchd', self.label, unit)
        with patch.object(artifacts, 'identity', return_value=identity), \
                patch.object(artifacts.subprocess, 'run', return_value=response) as run:
            try:
                result = artifacts.preflight(state, binary, source, evidence)
            finally:
                run.assert_called_once_with(
                    ['/bin/launchctl', 'print', f'gui/{self.uid}/{self.label}'],
                    capture_output=True, timeout=8)
        return result

    def test_exact_label_absence_never_queries_global_domain(self):
        response = subprocess.CompletedProcess([], 113, b'', self.diagnostic())
        with tempfile.TemporaryDirectory(prefix='dv24-host-preflight-') as name:
            result = self.probe_preflight(Path(name), response)
            proof = json.loads((result / 'preinstall.json').read_text())
            self.assertTrue(proof['registered_label_absent'])
            self.assertEqual(proof['label'], self.label)
            self.assertEqual(proof['probe_exit'], 113)
            self.assertFalse((Path(name) / 'state').exists())
            self.assertNotIn('stderr', proof)
            self.assertNotIn('stdout', proof)

    def test_failed_or_misdirected_probes_never_establish_absence(self):
        cases = [
            ('present', 0, b'job state', b''),
            ('missing-domain', 113, b'', b'Could not find domain for user gui: 501\n'),
            ('generic-failure', 113, b'', b'Bad request.\n'),
            ('wrong-label', 113, b'', self.diagnostic(label='org.drover.hub.other')),
            ('wrong-uid', 113, b'', self.diagnostic(uid=502)),
            ('wrong-exit', 1, b'', self.diagnostic()),
            ('contradictory-success', 0, b'', self.diagnostic()),
            ('unexpected-stdout', 113, b'job state', self.diagnostic()),
            ('unexpected-stderr', 113, b'', self.diagnostic() + b'additional failure\n'),
        ]
        for name, code, stdout, stderr in cases:
            with self.subTest(name=name), tempfile.TemporaryDirectory(prefix='dv24-host-preflight-') as folder:
                with self.assertRaises(AssertionError):
                    self.probe_preflight(Path(folder), subprocess.CompletedProcess([], code, stdout, stderr))
                self.assertFalse((Path(folder) / 'dv24-service-evidence-host-only').exists())
                self.assertFalse((Path(folder) / 'state').exists())


if __name__ == '__main__':
    unittest.main()
