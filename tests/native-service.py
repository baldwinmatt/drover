#!/usr/bin/env python3
"""Opt-in real native-manager acceptance; never part of cargo test.

Run only in a coordinated native window. Creates a new private override root (config/, state/, share/) and owns
only its derived unit. --keep-enabled is for an isolated Linux PAM/login test;
it leaves that fixture stopped/enabled and prints its exact cleanup arguments.
No Herdr or agent server is started or stopped by this fixture.
"""
import argparse
import copy
import hashlib
import http.cookiejar
import json
import os
from pathlib import Path
import shutil
import socket
import re
import subprocess
import tempfile
import time
import urllib.error
import urllib.request
import uuid
import traceback
from native_service_artifacts import preflight, capture, state_tier, config_file


def port():
    with socket.socket() as listener:
        listener.bind(('127.0.0.1', 0))
        return listener.getsockname()[1]


def finish_fixture(state, evidence, cli, installed, preserve, failed):
    """Complete the fixture's cleanup or retained-state handoff."""
    cleanup_attempted = False
    # Failure is an inspection boundary: retain its first evidence and native
    # resources. Cleanup requires a separate, coordinated scope afterward.
    installed = installed or (state_tier(state) / 'service.json').exists()
    if installed and not preserve and not failed:
        try:
            cleanup_attempted = True
            cli('uninstall')
            installed = False
        except Exception as error:
            failure = evidence / 'cleanup-failure.json'
            with failure.open('x') as file:
                json.dump({'kind': type(error).__name__, 'service_failure': getattr(error, 'service_failure', None)}, file, indent=2)
            failure.chmod(0o600)
            print(json.dumps({'cleanup': 'needs-inspection', 'owned_fixture_state': str(state)}))
    if failed:
        print(json.dumps({'cleanup': 'failed-state-retained', 'owned_fixture_state': str(state),
                          'service_still_installed': installed, 'exact_owned_uninstall_attempted': cleanup_attempted,
                          'evidence_dir': str(evidence)}), flush=True)
    if not installed and not preserve and not failed:
        shutil.rmtree(state)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--binary', type=Path, required=True)
    parser.add_argument('--herdr', type=Path, required=True)
    parser.add_argument('--keep-enabled', action='store_true')
    parser.add_argument('--state-dir', type=Path, help='reviewed absolute, new task-only fixture directory')
    parser.add_argument('--evidence-dir', type=Path, help='new absolute dv24-service-evidence-* directory')
    parser.add_argument('--service-source', type=Path, default=Path(__file__).resolve().parents[1] / 'src/service.rs')
    args = parser.parse_args()
    assert os.geteuid() != 0, 'native user-service acceptance must use a non-root user'
    assert not args.keep_enabled or os.uname().sysname == 'Linux'
    binary, herdr = args.binary.resolve(strict=True), args.herdr.resolve(strict=True)
    source = args.service_source.resolve(strict=True)
    if args.state_dir:
        assert args.state_dir.is_absolute() and args.state_dir.name.startswith('dv24-service-')
        evidence = preflight(args.state_dir, binary, source, args.evidence_dir)
        args.state_dir.mkdir(mode=0o700)  # Never reuse or overwrite a prior fixture.
        state = args.state_dir.resolve(strict=True)
    else:
        state = Path(tempfile.mkdtemp(prefix='dv24-service-')).resolve()
        evidence = preflight(state, binary, source, args.evidence_dir, state_created=True)
    print(json.dumps({'phase': 'preinstall-absence-established', 'evidence_dir': str(evidence)}), flush=True)
    os.chmod(state, 0o700)
    (state / 'fixture-owner').write_text('original synthetic service fixture\n')
    configured_port = port()
    # config.toml in the config tier holds how the hub connects; JSON strings are valid TOML basic strings.
    config = config_file(state)
    config.parent.mkdir(mode=0o700)
    config.write_text('[restart]\nlisten = %s\nherdr_bin = %s\nherdr_session = %s\n' % tuple(json.dumps(v) for v in (
        f'127.0.0.1:{configured_port}', str(herdr), 'drover-service-fixture-' + uuid.uuid4().hex)))
    os.chmod(config, 0o600)
    installed = False
    preserve = False
    failed = False
    latest_url = None
    opener = None

    def cli(action):
        try:
            result = subprocess.run([str(binary), 'service', action, '--state-dir', str(state)],
                                    text=True, capture_output=True, timeout=45, check=True)
        except subprocess.CalledProcessError as error:
            # Only known service-command stderr: never open/login stdout,
            # private URLs, tokens, HTTP bodies or arbitrary service logs.
            error.service_failure = {'action': action, 'exit': error.returncode,
                                     'stderr': re.sub(r'https?://\S+', '[private URL]', error.stderr or '')[:8192]}
            raise
        return json.loads(result.stdout)

    def wait_state(expected, old_pid=None):
        deadline = time.monotonic() + 25
        while time.monotonic() < deadline:
            status = cli('status')
            if status['state'] == expected and (old_pid is None or status['pid'] != old_pid):
                return status
            time.sleep(.15)
        raise AssertionError('native manager did not reach expected state: ' + json.dumps(status))

    def login():
        nonlocal latest_url, opener
        result = subprocess.run([str(binary), 'open', '--state-dir', str(state), '--no-browser'],
                                text=True, capture_output=True, timeout=40, check=True)
        # Ticket is kept in memory and never printed into the evidence output.
        direct = next(line for line in result.stdout.splitlines() if line.startswith('http://'))
        from urllib.parse import urlsplit
        selected = urlsplit(direct)
        latest_url = selected.scheme + '://' + selected.netloc
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}),
                                             urllib.request.HTTPCookieProcessor(http.cookiejar.CookieJar()))
        opener.open(direct, timeout=8).read()

    def api(path, data=None, expected=200):
        payload = None if data is None else json.dumps(data).encode()
        request = urllib.request.Request(latest_url + '/api' + path, data=payload,
                                         headers={} if payload is None else {'Content-Type': 'application/json'})
        try:
            response = opener.open(request, timeout=12)
        except urllib.error.HTTPError as error:
            assert error.code == expected, error.code
            return json.loads(error.read())
        assert response.status == expected
        return json.loads(response.read())

    def restart_with(configure):
        current = api('/settings')['settings']
        saved = copy.deepcopy(current['stored'])
        configure(saved)
        updated = api('/settings', {'revision': current['revision'], 'config': saved})['settings']
        assert updated['pending_restart']
        assert 'herdr_bin' not in updated['overrides'] and 'listen' not in updated['overrides']
        owner = api('/service')['service']
        assert owner['can_restart'] and owner['process']['pid'] == cli('status')['pid']
        request = {'request_id': uuid.uuid4().hex, 'generation': owner['generation'],
                   'revision': updated['revision'], 'process': owner['process']}
        api('/service/restart', request, expected=202)
        wait_state('running', owner['pid'])
        login()
        # A lost-response retry reads the durable receipt, never restarts again.
        pid = cli('status')['pid']
        api('/service/restart', request, expected=202)
        time.sleep(.7)
        assert cli('status')['pid'] == pid
        return api('/settings')['settings']

    try:
        status = cli('install')
        installed = True
        assert status['installed'] and status['state_dir'] == str(state_tier(state))
        unit = Path(status['unit_path'])
        parity = capture(state, binary, source, evidence)
        print(json.dumps({'phase': 'before-first-start', **parity, 'evidence_dir': str(evidence)}), flush=True)
        cli('start')
        first = wait_state('running')
        login()
        unauthenticated = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        for route, payload in [('/service', None), ('/service/restart', b'{}')]:
            request = urllib.request.Request(latest_url + '/api' + route, data=payload,
                                             headers={} if payload is None else {'Content-Type': 'application/json'})
            try:
                unauthenticated.open(request, timeout=5)
                raise AssertionError('service owner operation was public')
            except urllib.error.HTTPError as error:
                assert error.code == 401
        assert api('/service')['service']['can_restart']
        project = api('/projects', {'name': 'Original service acceptance project'})['project']
        token_hash = hashlib.sha256((state_tier(state) / 'auth-token').read_bytes()).hexdigest()
        assert cli('status')['pid'] == first['pid'], 'open must reuse the installed service'
        # Signal the exact manager job, not an unverified/reused OS PID.
        if status['manager'] == 'launchd':
            kill = ['/bin/launchctl', 'kill', 'SIGKILL', f"gui/{os.geteuid()}/{status['label']}"]
        else:
            kill = ['/usr/bin/systemctl', '--user', 'kill', '--kill-whom=main',
                    '--signal=KILL', status['label'] + '.service']
        crash_at = time.monotonic()
        subprocess.run(kill, check=True, capture_output=True, timeout=8)
        recovered = wait_state('running', first['pid'])
        recovery_seconds = round(time.monotonic() - crash_at, 3)
        login()
        assert any(p['id'] == project['id'] for p in api('/overview')['projects'])
        assert hashlib.sha256((state_tier(state) / 'auth-token').read_bytes()).hexdigest() == token_hash
        cli('stop')
        wait_state('stopped')
        time.sleep(6)
        assert cli('status')['pid'] is None, 'explicit stop must outlive restart backoff'
        login()  # open must start the same installed service, never an unmanaged hub.
        wait_state('running')
        assert api('/service')['service']['can_restart']
        missing = str(state_tier(state) / 'missing-herdr')
        active = restart_with(lambda c: c['restart'].update(herdr_bin=missing))
        assert active['active_restart']['herdr_bin'] == missing
        assert not active['pending_restart']
        assert any('Herdr' in warning and 'unavailable' in warning for warning in cli('status')['warnings'])
        new_port = port()
        active = restart_with(lambda c: c['restart'].update(herdr_bin=str(herdr), listen=f'127.0.0.1:{new_port}'))
        assert active['active_restart']['listen'] == f'127.0.0.1:{new_port}'
        assert active['active_restart']['herdr_bin'] == str(herdr)
        assert not active['pending_restart']
        cli('stop')
        wait_state('stopped')
        paths = ['state/state.json', 'config/config.toml', 'state/auth-token', 'fixture-owner']
        before = {name: (state / name).read_bytes() for name in paths}
        if args.keep_enabled:
            preserve = True
            print(json.dumps({'result': 'partial-login-handoff', 'state_dir': str(state),
                              'label': status['label'], 'unit_path': str(unit),
                              'project_id': project['id'],
                              'evidence_dir': str(evidence),
                              'old_pid': first['pid'], 'recovered_pid': recovered['pid'],
                              'recovery_seconds': recovery_seconds,
                              'uid': os.geteuid(), 'remaining': 'fresh real login startup and data-preserving uninstall'}))
        else:
            cli('uninstall')
            installed = False
            assert not unit.exists() and not (state_tier(state) / 'service.json').exists()
            assert {name: (state / name).read_bytes() for name in paths} == before
            print(json.dumps({'result': 'passed', 'platform': os.uname().sysname,
                              'native_manager': status['manager'], 'state_dir': str(state),
                              'old_pid': first['pid'], 'recovered_pid': recovered['pid'],
                              'recovery_seconds': recovery_seconds, 'explicit_stop_observation_seconds': 6,
                              'preserved_data_sha256': {name: hashlib.sha256(data).hexdigest() for name, data in before.items()},
                              'checks': ['native install/start', 'service-owned open', 'native crash recovery',
                                         'explicit stop/backoff', 'service-owned open after stop', 'pending settings restart',
                                         'mutable stored configuration', 'missing dependency warning',
                                         'new listen address', 'no-repeat restart receipt', 'data-preserving uninstall'],
                              'gap': 'full macOS logout/login not exercised; Linux login handoff requires --keep-enabled'}))
    except Exception as error:
        failed = True
        safe_trace = re.sub(r'https?://\S+', '[private URL]', traceback.format_exc())
        failure = evidence / 'failure.json'
        with failure.open('x') as file:
            json.dump({'kind': type(error).__name__, 'trace': safe_trace,
                       'service_failure': getattr(error, 'service_failure', None)}, file, indent=2)
        failure.chmod(0o600)
        print(json.dumps({'result': 'failed', 'kind': type(error).__name__, 'owned_fixture_state': str(state), 'evidence_dir': str(evidence)}), flush=True)
        raise RuntimeError('native acceptance failed; inspect retained private fixture evidence') from None
    finally:
        finish_fixture(state, evidence, cli, installed, preserve, failed)


if __name__ == '__main__':
    main()
