#!/usr/bin/env python3
"""Acceptance evidence only: exact native ownership and source-render parity.

Never installs, starts, stops, or signals a job. Captures only generated service
metadata/definition, never state.json, auth tokens, browser tickets or logs.

`--state-dir` is the override root holding config/, state/ and share/; the
service lives in its state/ tier (src/paths.rs), which also names the label.
"""
import argparse
import hashlib
import html
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import tempfile


def digest(data):
    return hashlib.sha256(data).hexdigest()


def state_tier(root):
    return root / 'state'


def config_file(root):
    return root / 'config' / 'config.toml'


def identity(root):
    """The override root, uid, manager, label and unit; the label hashes the state tier."""
    state = root.resolve()
    uid = os.geteuid()
    manager = 'launchd' if os.uname().sysname == 'Darwin' else 'systemd'
    assert os.uname().sysname in ('Darwin', 'Linux') and uid != 0
    label = 'org.drover.hub.' + digest(f'{uid}:{state_tier(state)}'.encode())[:32]
    home = Path(os.environ['HOME'])
    assert home.is_absolute()
    if manager == 'launchd':
        unit = home / 'Library/LaunchAgents' / (label + '.plist')
    else:
        config = Path(os.environ.get('XDG_CONFIG_HOME', str(home / '.config')))
        assert config.is_absolute()
        unit = config / 'systemd/user' / (label + '.service')
    return state, uid, manager, label, unit


def write_new(path, data):
    descriptor = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(descriptor, 'wb') as file:
        file.write(data)


def owned_file(path):
    descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW)
    with os.fdopen(descriptor, 'rb') as file:
        metadata = os.fstat(file.fileno())
        assert stat.S_ISREG(metadata.st_mode) and metadata.st_uid == os.geteuid()
        assert stat.S_IMODE(metadata.st_mode) == 0o600 and metadata.st_size <= 131072
        return file.read()


def preflight(state, binary, source, evidence=None, state_created=False):
    state, uid, manager, label, unit = identity(state)
    state_absent = not os.path.lexists(state)
    assert state_absent or state_created, 'reviewed state path already exists'
    if state_created:
        metadata = state.lstat()
        assert stat.S_ISDIR(metadata.st_mode) and metadata.st_uid == uid
        assert stat.S_IMODE(metadata.st_mode) == 0o700
    assert not os.path.lexists(unit) and not os.path.lexists(state_tier(state) / 'service.json')
    if manager == 'launchd':
        probe = subprocess.run(['/bin/launchctl', 'print', f'gui/{uid}/{label}'], capture_output=True, timeout=8)
        # The measured missing-service diagnostic also identifies the GUI domain.
        # A generic failure or missing domain cannot establish label absence.
        expected = f'Bad request.\nCould not find service "{label}" in domain for user gui: {uid}\n'.encode()
        assert probe.returncode == 113 and probe.stdout == b'' and probe.stderr == expected, \
            f'exact label absence is not established for gui/{uid}/{label}'
    else:
        probe = subprocess.run(['/usr/bin/systemctl', '--user', 'show', label + '.service', '--property=LoadState', '--value'], capture_output=True, timeout=8)
        assert probe.stdout.decode().strip() == 'not-found', 'reviewed label exists or user manager is unavailable'
    if evidence is None:
        evidence = Path(tempfile.mkdtemp(prefix='dv24-service-evidence-')).resolve()
    else:
        assert evidence.is_absolute() and evidence.name.startswith('dv24-service-evidence-')
        evidence.mkdir(mode=0o700)  # Exclusive, never reuse another evidence directory.
        evidence = evidence.resolve()
    marker = {'kind': 'original ticket24 native service evidence', 'uid': uid, 'state_dir': str(state)}
    write_new(evidence / 'owner.json', json.dumps(marker, indent=2).encode())
    proof = {**marker, 'manager': manager, 'label': label, 'unit_path': str(unit),
             'state_absent_before_creation': state_absent,
             'state_created_exclusively_by_fixture': state_created,
             'unit_absent': True, 'manifest_absent': True, 'registered_label_absent': True,
             'probe_exit': probe.returncode, 'binary_sha256': digest(binary.read_bytes()),
             'service_source_sha256': digest(source.read_bytes())}
    write_new(evidence / 'preinstall.json', json.dumps(proof, indent=2).encode())
    return evidence


def capture(state, binary, source, evidence):
    state, uid, manager, label, unit = identity(state)
    metadata = evidence.lstat()
    assert stat.S_ISDIR(metadata.st_mode) and metadata.st_uid == uid and stat.S_IMODE(metadata.st_mode) == 0o700
    marker = json.loads(owned_file(evidence / 'owner.json'))
    assert marker == {'kind': 'original ticket24 native service evidence', 'uid': uid, 'state_dir': str(state)}
    proof = json.loads(owned_file(evidence / 'preinstall.json'))
    assert proof['binary_sha256'] == digest(binary.read_bytes())
    assert proof['service_source_sha256'] == digest(source.read_bytes())
    manifest_bytes = owned_file(state_tier(state) / 'service.json')
    manifest = json.loads(manifest_bytes)
    assert set(manifest) == {'version', 'generation', 'uid', 'manager', 'label', 'unit_path', 'state_dir', 'executable', 'path', 'herdr_setting', 'herdr_executable'}
    assert manifest['version'] == 1 and manifest['uid'] == uid and manifest['manager'] == manager
    assert manifest['label'] == label and manifest['unit_path'] == str(unit) and manifest['state_dir'] == str(state_tier(state))
    assert manifest['executable'] == str(binary.resolve(strict=True))
    assert re.fullmatch('[0-9a-f]{32}', manifest['generation'])
    captured_path = ':'.join(str(Path(p).absolute()) for p in os.environ['PATH'].split(':'))
    assert manifest['path'] == captured_path
    # The fixture writes `herdr_bin = "<json string>"` itself; a line match avoids tomllib, absent before Python 3.11 on the guest.
    setting = json.loads(re.search(r'^herdr_bin = (".*")$', config_file(state).read_text(), re.M).group(1))
    resolved_herdr = Path(setting) if '/' in setting else Path(shutil.which(setting, path=captured_path) or '/missing-herdr')
    assert manifest['herdr_setting'] == setting and manifest['herdr_executable'] == str(resolved_herdr.resolve(strict=True))
    # Expand the *current production source's exact format literal*, not a
    # separately maintained snapshot. No Rust/product execution is involved.
    variant = 'Launchd' if manager == 'launchd' else 'Systemd'
    literal = re.search(r'Manager::' + variant + r' => format!\(\s*("(?:[^"\\]|\\.)*")', source.read_text())
    assert literal, 'production renderer shape changed; review evidence expansion'
    template = json.loads(literal.group(1))
    args = [manifest['executable'], 'hub', '--state-dir', str(state), '--service-generation', manifest['generation']]
    environment = [('PATH', manifest['path']), ('DROVER_SERVICE_HERDR', manifest['herdr_executable']), ('DROVER_SERVICE_HERDR_SETTING', setting)]
    if manager == 'launchd':
        escape = lambda value: html.escape(value, quote=True).replace('&#x27;', '&apos;')
        values = [escape(label), escape(manifest['executable']), ''.join('<string>' + escape(v) + '</string>' for v in args), escape(str(state_tier(state))), ''.join('<key>' + escape(k) + '</key><string>' + escape(v) + '</string>' for k, v in environment), escape(str(state_tier(state) / 'service.stdout.log')), escape(str(state_tier(state) / 'service.stderr.log'))]
    else:
        def quote(value):
            return '"' + value.replace('\\', '\\\\').replace('"', '\\"').replace('%', '%%') + '"'
        # WorkingDirectory is a scalar: preserve raw path characters, escape
        # specifiers only, and protect its final whitespace/backslash with /.
        directory = str(state_tier(state)).replace('%', '%%') + '/.'
        values = [label, ' '.join(quote(v.replace('$', '$$')) for v in args), directory, ''.join('Environment=' + quote(k + '=' + v) + '\n' for k, v in environment)]
    expected = template.format(*values).encode()
    actual = owned_file(unit)
    assert actual == expected, 'installed definition differs from production source/manifest expansion'
    write_new(evidence / 'service.json', manifest_bytes)
    write_new(evidence / ('definition.plist' if manager == 'launchd' else 'definition.service'), actual)
    parity = {'result': 'exact-source-manifest-definition-parity', 'before_first_start': True,
              'state_dir': str(state), 'label': label, 'unit_path': str(unit),
              'definition_sha256': digest(actual), 'manifest_sha256': digest(manifest_bytes),
              'binary_sha256': proof['binary_sha256'], 'service_source_sha256': proof['service_source_sha256']}
    write_new(evidence / 'parity.json', json.dumps(parity, indent=2).encode())
    return parity


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('action', choices=['preflight', 'capture'])
    parser.add_argument('--state-dir', type=Path, required=True)
    parser.add_argument('--binary', type=Path, required=True)
    parser.add_argument('--service-source', type=Path, required=True)
    parser.add_argument('--evidence-dir', type=Path, required=True)
    parser.add_argument('--state-created-exclusively', action='store_true')
    args = parser.parse_args()
    if args.action == 'preflight':
        result = {'evidence_dir': str(preflight(args.state_dir, args.binary, args.service_source, args.evidence_dir, args.state_created_exclusively))}
    else:
        result = capture(args.state_dir, args.binary, args.service_source, args.evidence_dir)
    print(json.dumps(result))
