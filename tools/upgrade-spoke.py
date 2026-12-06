#!/usr/bin/env python3
"""Install or upgrade the Drover binary on an execution host over your own SSH.

Owner-run: the hub never runs this. It uses your SSH config and known_hosts
as they are (no host-key options are added), copies the binary through ssh,
verifies it runs on the host, then swaps it in atomically, keeping the old
one as <path>.prev. It never touches the spoke state directory (spoke ID,
outbox, journal) and never restarts the spoke; restart it yourself.
"""
import argparse
import shlex
import subprocess
import sys


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('host', help='SSH destination as in your ssh config, e.g. user@linux-box')
    p.add_argument('binary', help='local drover binary built for the host (the same source as the hub)')
    p.add_argument('--remote-path', default='.local/bin/drover',
                   help='install path on the host; relative paths are under its home (default %(default)s)')
    p.add_argument('--ssh-bin', default='ssh')
    p.add_argument('--ssh-option', action='append', default=[], metavar='OPT',
                   help='extra option passed to ssh as -o OPT (repeatable)')
    args = p.parse_args()
    ssh = [args.ssh_bin, '-T']
    for option in args.ssh_option:
        ssh += ['-o', option]
    ssh.append(args.host)
    dest = shlex.quote(args.remote_path)
    stage = shlex.quote(args.remote_path + '.new')
    prev = shlex.quote(args.remote_path + '.prev')

    def remote(command, data=None):
        return subprocess.run(ssh + [command], input=data, capture_output=True)

    def fail(message):
        sys.exit('upgrade-spoke: ' + message + '; the installed spoke is unchanged')

    try:
        local = subprocess.run([args.binary, '--version'], capture_output=True, text=True, timeout=30)
        with open(args.binary, 'rb') as f:
            data = f.read()
    except (OSError, subprocess.SubprocessError) as error:
        fail(f'cannot run {args.binary}: {error}')
    new = local.stdout.strip()
    if local.returncode != 0 or not new:
        fail(f'{args.binary} --version failed')

    old = remote(f'{dest} --version')
    current = old.stdout.decode().strip() if old.returncode == 0 else None
    if current == new:
        print(f'already up to date: {new}')
        return
    # Stage beside the target so the final rename is atomic on one filesystem.
    staged = remote(f'set -e; mkdir -p "$(dirname {dest})"; cat > {stage}; chmod 755 {stage}', data)
    if staged.returncode != 0:
        remote(f'rm -f {stage}')
        fail('upload failed: ' + staged.stderr.decode().strip())
    check = remote(f'{stage} --version')
    got = check.stdout.decode().strip()
    if check.returncode != 0 or got != new:
        remote(f'rm -f {stage}')
        fail(f'the uploaded binary does not run on the host as {new!r} (got {got!r})')
    swap = remote(f'set -e; if [ -e {dest} ]; then cp -p {dest} {prev}; fi; mv -f {stage} {dest}')
    if swap.returncode != 0:
        remote(f'rm -f {stage}')
        fail('install failed: ' + swap.stderr.decode().strip())
    after = remote(f'{dest} --version').stdout.decode().strip()
    print(f'{current or "(none)"} -> {after}')
    print('Restart the spoke on the host to use it (state is kept); '
          'then run drover doctor --host from the hub to confirm the label.')


if __name__ == '__main__':
    main()
