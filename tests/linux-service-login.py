#!/usr/bin/env python3
"""Opt-in driver for the task VM's genuine last-logout/fresh-PAM-login gate.

Transfers only an already-built Linux candidate and original synthetic fixture.
Never builds in the guest, changes accounts/lingering, or terminates a user.
"""
import argparse
import base64
import hashlib
import json
import re
from pathlib import Path
import shlex
import struct
import subprocess
import time
import uuid


def run(arguments, timeout=45):
    result = subprocess.run(arguments, text=True, capture_output=True, timeout=timeout)
    if result.returncode:
        # Commands never include token/ticket values. Do not dump captured
        # product stdout or arbitrary manager output into an exception.
        raise RuntimeError('owned fixture command failed, exit ' + str(result.returncode))
    return result.stdout


def ssh(wrapper, code, timeout=45):
    return run([str(wrapper), shlex.join(['python3', '-c', code])], timeout)


def logout_observer(admin, code, timeout=45):
    # Only this read-only metadata observation needs to traverse another
    # account's protected runtime directory. Test/PAM SSH stays unprivileged.
    assert Path(admin).name == 'ssh-admin', 'logout observer requires ssh-admin'
    arguments = [str(admin), shlex.join(['sudo', '-n', '/usr/bin/python3', '-c', code])]
    try:
        result = subprocess.run(arguments, text=True, capture_output=True, timeout=timeout)
    except subprocess.TimeoutExpired as error:
        status, stderr, kind = 'timeout', error.stderr, 'timeout'
    else:
        if result.returncode == 0:
            return result.stdout
        status, stderr, kind = result.returncode, result.stderr, 'failed'
    if isinstance(stderr, bytes):
        stderr = stderr.decode('utf-8', errors='replace')
    # This specific observer contains no product/auth/open/login output.
    # Keep its bounded diagnostic without weakening generic child privacy.
    stderr = re.sub(r'https?://\S+', '[private URL]', stderr or '')[:8192]
    raise RuntimeError('owned logout observer ' + kind + ': ' + json.dumps({'exit': status, 'stderr': stderr})) from None


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--run', action='store_true', required=True)
    parser.add_argument('--vm-root', type=Path, required=True)
    parser.add_argument('--binary', type=Path, required=True)
    parser.add_argument('--revision', required=True)
    parser.add_argument('--stage-dir', help='reviewed new /home/dv11test/dv24-login-* directory')
    parser.add_argument('--state-dir', help='reviewed new /tmp/dv24-service-* directory')
    args = parser.parse_args()
    root, binary = args.vm_root.resolve(strict=True), args.binary.resolve(strict=True)
    assert root.name.startswith('dv11vm.'), 'only the explicit task-owned VM is supported'
    assert len(args.revision) == 40 and all(c in '0123456789abcdef' for c in args.revision)
    header = binary.read_bytes()[:20]
    assert header[:6] == b'\x7fELF\x02\x01' and struct.unpack('<H', header[18:20])[0] == 183, 'candidate must be little-endian Linux arm64 ELF'
    binary_hash = hashlib.sha256(binary.read_bytes()).hexdigest()
    test, admin = root / 'ssh-test', root / 'ssh-admin'
    config = root / 'test-ssh.config'
    for path in [test, admin, config]:
        assert path.is_file()
    marker = root.name
    stage = args.stage_dir or '/home/dv11test/dv24-login-' + uuid.uuid4().hex
    assert Path(stage).parent == Path('/home/dv11test') and Path(stage).name.startswith('dv24-login-')
    selected_state = args.state_dir
    if selected_state:
        assert Path(selected_state).parent == Path('/tmp') and Path(selected_state).name.startswith('dv24-service-')
    fixture = Path(__file__).resolve().with_name('native-service.py')
    artifacts = fixture.with_name('native_service_artifacts.py')
    service_source = fixture.parents[1] / 'src/service.rs'
    guest_evidence = stage + '/dv24-service-evidence-linux'
    local_evidence = root / ('dv24-service-evidence-linux-' + uuid.uuid4().hex)
    state = None
    cleaned = False

    try:
        ssh(test, "from pathlib import Path;import os;assert os.getuid()==1001;assert Path('/etc/drover-disposable-task').read_text().strip()==" + repr(marker) + ";p=Path(" + repr(stage) + ");p.mkdir(mode=0o700);(p/'owner').write_text(" + repr(marker) + ")")
        for source, name in [(binary, 'drover'), (fixture, 'native-service.py'), (artifacts, 'native_service_artifacts.py'), (service_source, 'service.rs')]:
            run(['/usr/bin/scp', '-F', str(config), str(source), 'dv11test:' + stage + '/' + name])
        ssh(test, "from pathlib import Path;import os,hashlib; p=Path(" + repr(stage) + ");assert (p/'owner').read_text()==" + repr(marker) + ";assert hashlib.sha256((p/'drover').read_bytes()).hexdigest()==" + repr(binary_hash) + ";os.chmod(p/'drover',0o700)")
        fixture_args = ['env', 'PATH=/opt/drover-v11-tools/bin:/usr/bin:/bin', 'python3', stage + '/native-service.py', '--binary', stage + '/drover', '--herdr', '/opt/drover-v11-tools/bin/herdr', '--keep-enabled', '--service-source', stage + '/service.rs', '--evidence-dir', guest_evidence]
        if selected_state:
            fixture_args += ['--state-dir', selected_state]
        # Retain only the allowlisted service artifacts on the *same* SSH
        # login. Opening SCP after this handoff would itself create an extra
        # PAM login and could autostart the enabled service before the gate.
        artifact_names = ['owner.json', 'preinstall.json', 'service.json', 'definition.service', 'parity.json']
        held = "import subprocess,json,base64;from pathlib import Path;subprocess.run(" + repr(fixture_args) + ",check=True);p=Path(" + repr(guest_evidence) + ");print(json.dumps({'artifact_bundle':{n:base64.b64encode((p/n).read_bytes()).decode() for n in " + repr(artifact_names) + "}}))"
        output = ssh(test, held, timeout=240)
        handoff = next(json.loads(line) for line in output.splitlines() if line.startswith('{') and json.loads(line).get('result') == 'partial-login-handoff')
        state = handoff['state_dir']
        assert handoff['uid'] == 1001 and Path(state).name.startswith('dv24-service-')
        assert not selected_state or state == selected_state
        assert handoff['evidence_dir'] == guest_evidence
        local_evidence.mkdir(mode=0o700)
        bundle = next(json.loads(line)['artifact_bundle'] for line in output.splitlines() if line.startswith('{') and 'artifact_bundle' in json.loads(line))
        assert set(bundle) == set(artifact_names)
        for name in artifact_names:
            destination = local_evidence / name
            with destination.open('xb') as file:
                file.write(base64.b64decode(bundle[name], validate=True))
            destination.chmod(0o600)
        assert json.loads((local_evidence / 'parity.json').read_text())['binary_sha256'] == binary_hash
        print(json.dumps({'phase': 'native-artifacts-retained', 'evidence_dir': str(local_evidence)}), flush=True)
        print(json.dumps({'phase': 'stopped-enabled', 'handoff': handoff, 'revision': args.revision, 'binary_sha256': binary_hash}), flush=True)

        # Observer is a different account. Never keep the tested user's SSH
        # connection or a multiplexed observer session alive across this gate.
        observer = '''import json,subprocess
from pathlib import Path
def call(args):return subprocess.run(args,text=True,capture_output=True)
result=call(['systemctl','show','user@1001.service','--property=ActiveState,MainPID'])
props=dict(line.split('=',1) for line in result.stdout.splitlines() if '=' in line)
sessions=call(['loginctl','show-user','1001','--property=Sessions','--value'])
linger=call(['loginctl','show-user','1001','--property=Linger','--value'])
print(json.dumps({'active':props.get('ActiveState'),'pid':props.get('MainPID'),'bus':Path('/run/user/1001/bus').exists(),'sessions':sessions.stdout.strip(),'sessions_known':sessions.returncode==0,'linger':linger.stdout.strip()}))
'''
        observed = None
        for _ in range(45):
            observed = json.loads(logout_observer(admin, observer))
            if observed['active'] == 'inactive' and observed['pid'] == '0' and not observed['bus'] and not observed['sessions']:
                break
            time.sleep(1)
        else:
            raise AssertionError('last logout did not stop the test-user manager; no user/session was terminated')
        print(json.dumps({'phase': 'complete-last-logout', 'observation': observed}), flush=True)

        # This next test-user SSH connection is the new PAM/logind login. Only
        # read-only service status is permitted before observing auto-start.
        fresh = '''import hashlib,http.cookiejar,json,os,subprocess,time,urllib.request
from pathlib import Path
assert os.getuid()==1001
state=Path(STATE);tier=state/'state';binary=BINARY
def cli(action):return json.loads(subprocess.check_output([binary,'service',action,'--state-dir',str(state)],text=True,timeout=30))
assert subprocess.check_output(['loginctl','show-user','1001','--property=Linger','--value'],text=True).strip()=='no'
deadline=time.monotonic()+25
while True:
 status=cli('status')
 if status['state']=='running' and status['pid']:break
 assert time.monotonic()<deadline,'enabled service did not auto-start on fresh login'
 time.sleep(.2)
assert Path('/run/user/1001/bus').is_socket()
pid=status['pid'];unit=Path(status['unit_path'])
import re
listen=json.loads(re.search(r'^listen = (".*")$',(state/'config'/'config.toml').read_text(),re.M).group(1))
base='http://'+listen
opener=urllib.request.build_opener(urllib.request.ProxyHandler({}),urllib.request.HTTPCookieProcessor(http.cookiejar.CookieJar()))
token=(tier/'auth-token').read_text().strip()
for _ in range(50):
 try:
  opener.open(urllib.request.Request(base+'/api/login',data=json.dumps({'token':token}).encode(),headers={'Content-Type':'application/json'}),timeout=2).read();break
 except OSError:time.sleep(.1)
else:raise AssertionError('auto-started hub did not become reachable')
owner=json.loads(opener.open(base+'/api/service',timeout=5).read())['service']
assert owner['can_restart'] and owner['process']['pid']==pid
projects=json.loads(opener.open(base+'/api/overview',timeout=5).read())['projects']
assert any(p['id']==PROJECT for p in projects)
cli('stop')
assert cli('status')['pid'] is None
names=['state/state.json','config/config.toml','state/auth-token','fixture-owner']
before={name:(state/name).read_bytes() for name in names}
result=cli('uninstall')
assert not result['installed'] and not unit.exists()
assert {name:(state/name).read_bytes() for name in names}==before
print(json.dumps({'result':'passed','kind':'actual systemd user service and fresh PAM login','new_login_pid':pid,'state_dir':str(state),'unit':str(unit),'data_sha256':{name:hashlib.sha256(value).hexdigest() for name,value in before.items()}}))
'''
        fresh = fresh.replace('STATE', repr(state)).replace('BINARY', repr(stage + '/drover')).replace('PROJECT', repr(handoff['project_id']))
        outcome = json.loads(ssh(test, fresh, timeout=90))
        assert outcome['result'] == 'passed'
        print(json.dumps({'phase': 'fresh-login-and-uninstall', 'observation': outcome, 'revision': args.revision, 'binary_sha256': binary_hash}), flush=True)
        cleanup = "import shutil;from pathlib import Path;state=Path(" + repr(state) + ");stage=Path(" + repr(stage) + ");assert (stage/'owner').read_text()==" + repr(marker) + ";assert not (state/'state'/'service.json').exists();assert (state/'fixture-owner').read_text()=='original synthetic service fixture\\n';shutil.rmtree(state);shutil.rmtree(stage)"
        ssh(test, cleanup)
        cleaned = True
    finally:
        if not cleaned:
            print(json.dumps({'cleanup': 'preserved-for-inspection', 'owned_stage': stage, 'fixture_state': state}), flush=True)


if __name__ == '__main__':
    main()
