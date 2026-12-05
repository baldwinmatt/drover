#!/usr/bin/env python3
"""Host-only transport/privacy regression; every subprocess is mocked."""
import importlib.util
import json
from pathlib import Path
import shlex
import subprocess
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location('linux_service_acceptance', Path(__file__).with_name('linux-service-login.py'))
controller = importlib.util.module_from_spec(spec)
spec.loader.exec_module(controller)


class LogoutObserverTests(unittest.TestCase):
    admin = Path('/synthetic/dv11vm.fixture/ssh-admin')
    test_user = Path('/synthetic/dv11vm.fixture/ssh-test')
    code = "from pathlib import Path; print(Path('/run/user/1001/bus').exists())"

    def test_only_logout_observer_uses_admin_and_noninteractive_privileged_python(self):
        response = subprocess.CompletedProcess([], 0, '{"bus":false}\n', '')
        with patch.object(controller.subprocess, 'run', return_value=response) as run:
            self.assertEqual(controller.logout_observer(self.admin, self.code), response.stdout)
        arguments = run.call_args.args[0]
        self.assertEqual(arguments[0], str(self.admin))
        self.assertEqual(shlex.split(arguments[1]), ['sudo', '-n', '/usr/bin/python3', '-c', self.code])
        self.assertEqual(run.call_args.kwargs, {'text': True, 'capture_output': True, 'timeout': 45})

    def test_test_user_and_fresh_login_transport_stays_unprivileged(self):
        response = subprocess.CompletedProcess([], 0, 'public result', '')
        with patch.object(controller.subprocess, 'run', return_value=response) as run:
            self.assertEqual(controller.ssh(self.test_user, self.code), response.stdout)
        arguments = run.call_args.args[0]
        self.assertEqual(arguments[0], str(self.test_user))
        self.assertEqual(shlex.split(arguments[1]), ['python3', '-c', self.code])
        self.assertNotIn('sudo', shlex.split(arguments[1]))

    def test_test_user_wrapper_is_refused_before_privileged_execution(self):
        with patch.object(controller.subprocess, 'run') as run:
            with self.assertRaisesRegex(AssertionError, 'ssh-admin'):
                controller.logout_observer(self.test_user, self.code)
            run.assert_not_called()

    def test_permission_or_sudo_refusal_retains_bounded_observer_stderr_not_stdout(self):
        for stderr in ['PermissionError: [Errno 13] protected metadata', 'sudo: a password is required', 'metadata read failure https://private.invalid/?ticket=secret ' + 'x' * 12000]:
            with self.subTest(stderr=stderr[:40]):
                response = subprocess.CompletedProcess([], 1, 'PRIVATE_PRODUCT_STDOUT', stderr)
                with patch.object(controller.subprocess, 'run', return_value=response):
                    with self.assertRaises(RuntimeError) as failure:
                        controller.logout_observer(self.admin, self.code)
                message = str(failure.exception)
                self.assertIn('logout observer', message)
                self.assertIn(stderr.split()[0], message)
                self.assertNotIn('PRIVATE_PRODUCT_STDOUT', message)
                self.assertNotIn('ticket=secret', message)
                self.assertLessEqual(len(message), 8400)

    def test_observer_timeout_does_not_expose_other_child_output_or_command(self):
        timeout = subprocess.TimeoutExpired(['PRIVATE_COMMAND'], 1, output='PRIVATE_PRODUCT_STDOUT', stderr=b'bounded observer timeout')
        with patch.object(controller.subprocess, 'run', side_effect=timeout):
            with self.assertRaises(RuntimeError) as failure:
                controller.logout_observer(self.admin, self.code)
        self.assertIn('observer timeout', str(failure.exception))
        self.assertNotIn('PRIVATE_PRODUCT_STDOUT', str(failure.exception))
        self.assertNotIn('PRIVATE_COMMAND', str(failure.exception))

    def test_generic_product_transport_keeps_all_captured_output_private(self):
        response = subprocess.CompletedProcess([], 1, 'PRIVATE_PRODUCT_STDOUT', 'PRIVATE_PRODUCT_STDERR')
        with patch.object(controller.subprocess, 'run', return_value=response):
            with self.assertRaises(RuntimeError) as failure:
                controller.run(['synthetic-product'])
        self.assertNotIn('PRIVATE_PRODUCT_STDOUT', str(failure.exception))
        self.assertNotIn('PRIVATE_PRODUCT_STDERR', str(failure.exception))

    def test_malformed_observer_success_is_not_interpreted_as_absence(self):
        response = subprocess.CompletedProcess([], 0, 'not a JSON observation', '')
        with patch.object(controller.subprocess, 'run', return_value=response):
            with self.assertRaises(ValueError):
                json.loads(controller.logout_observer(self.admin, self.code))


if __name__ == '__main__':
    unittest.main()
