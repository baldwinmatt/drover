#!/usr/bin/env python3
"""Install or upgrade the Drover binary on an execution host over your own SSH.

Owner-run: the hub never runs this. It uses your SSH config and known_hosts as
they are (the only option it adds is ConnectTimeout), uploads the binary through
ssh without running it locally (so a binary cross-built for the host works),
runs the staged copy on the host to read its build label, swaps it in with an
atomic rename, then runs the installed binary again. If that check fails it
restores the previous binary. The previous binary is kept as <path>.prev. It
never touches the spoke state directory (spoke ID, outbox, journal) and never
restarts the spoke; restart it yourself.

Assumes a POSIX login shell on the host (not fish or csh).
"""
import argparse
import os
import signal
import subprocess
import sys

RESOLVE = ('case "$1" in "~") p=$HOME;; "~/"*) p=${HOME}/${1#"~/"};; /*) p=$1;; *) p=$HOME/$1;; esac; '
           'printf %s "$p"')
# Exit 3: nothing installed. Otherwise the binary's own status and output.
VERSION = ('[ -e "$1" ] || exit 3; '
           'if command -v timeout >/dev/null 2>&1; then exec timeout "$2" "$1" --version; '
           'else exec "$1" --version; fi')
UPLOAD = 'set -e; mkdir -p "$(dirname "$1")"; cat > "$1"; chmod 755 "$1"'
HASH = 'for f; do (sha256sum "$f" 2>/dev/null || shasum -a 256 "$f" 2>/dev/null) | cut -d" " -f1; done'
SWAP = ('set -e; if [ "$3" = keep ]; then cp -p "$1" "$1.prev.tmp"; mv -f "$1.prev.tmp" "$1.prev"; fi; '
        'mv -f "$2" "$1"')
RESTORE = 'mv -f "$1.prev" "$1"'
REMOVE = 'rm -f "$1"'


class Abort(Exception):
    pass


class Result:
    def __init__(self, rc, out, err, timed_out):
        self.rc, self.timed_out = rc, timed_out
        self.out = out.decode(errors='replace').strip()
        self.err = err.decode(errors='replace').strip()

    @property
    def lost(self):
        """The ssh call itself failed or hung, so what ran on the host is unknown."""
        return self.timed_out or self.rc == 255


class Host:
    def __init__(self, args):
        self.ssh = [args.ssh_bin, '-T', '-o', f'ConnectTimeout={args.connect_timeout}']
        for option in args.ssh_option:
            self.ssh += ['-o', option]
        self.ssh += ['--', args.host]
        self.timeout = args.timeout
        self.upload_timeout = args.upload_timeout

    def run(self, script, *params, data=None, timeout=None):
        command = ' '.join(quote(p) for p in ['sh', '-c', script, 'sh', *params])
        proc = subprocess.Popen(self.ssh + [command], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                stderr=subprocess.PIPE, start_new_session=True)
        try:
            out, err = proc.communicate(data, timeout=timeout or self.timeout)
            return Result(proc.returncode, out, err, False)
        except subprocess.TimeoutExpired:
            os.killpg(proc.pid, signal.SIGKILL)
            out, err = proc.communicate()
            return Result(None, out, err, True)

    def version(self, path):
        return self.run(VERSION, path, str(self.timeout))


def quote(text):
    return "'" + text.replace("'", "'\"'\"'") + "'"


def describe(result, what):
    if result.timed_out:
        return f'{what} timed out'
    return f'{what} failed (status {result.rc}): {result.err or result.out or "no output"}'


def flow(host, args, data, note):
    resolved = host.run(RESOLVE, args.remote_path)
    if resolved.lost or resolved.rc != 0 or not resolved.out:
        raise Abort(describe(resolved, 'looking up the install path') + '; nothing was changed on the host')
    dest = resolved.out
    stage, prev = dest + '.new', dest + '.prev'
    unchanged = f'the installed binary at {dest} is unchanged'

    probe = host.version(dest)
    if probe.lost:
        raise Abort(describe(probe, 'checking the installed binary') + f'; nothing was changed on the host')
    installed = probe.rc == 0 and bool(probe.out)
    current = probe.out if installed else None
    exists = probe.rc != 3

    note['stage'] = stage
    upload = host.run(UPLOAD, stage, data=data, timeout=host.upload_timeout)
    if upload.rc != 0:
        raise Abort(describe(upload, 'upload') + f'; {unchanged}')
    check = host.version(stage)
    new = check.out
    if check.rc != 0 or not new:
        raise Abort(describe(check, 'running the uploaded binary on the host') + f'; {unchanged}')
    if args.expect_label and new != args.expect_label:
        raise Abort(f'the uploaded binary reports {new!r}, not the expected {args.expect_label!r}; {unchanged}')

    if installed and current == new:
        hashes = host.run(HASH, dest, stage).out.split('\n')
        if len(hashes) != 2 or not all(hashes) or hashes[0] == hashes[1]:
            print(f'already up to date: {new}')
            return

    keep = 'keep' if installed else 'skip'
    swap = host.run(SWAP, dest, stage, keep)
    if swap.rc != 0:
        raise Abort(describe(swap, 'the install step') + f'; the host may have changed: check {dest} and {prev} '
                    f'(a staged copy may remain at {stage})')

    after = host.version(dest)
    if after.rc == 0 and after.out == new:
        print(f'{current or "(none)"} -> {after.out}')
        print('Restart the spoke on the host to use it (state is kept); '
              'then run drover doctor --host from the hub to confirm the label.')
        return
    reason = (describe(after, 'the installed binary') if after.rc != 0 or after.timed_out
              else f'the installed binary reports {after.out!r}, not {new!r}')
    if installed:
        undo = host.run(RESTORE, dest)
        outcome = (f'the previous binary was restored at {dest}' if undo.rc == 0
                   else f'restoring it failed, so check {dest} and {prev}')
    elif exists:
        outcome = f'the previous binary at {dest} was already broken and could not be restored; the new one is installed'
    else:
        undo = host.run(REMOVE, dest)
        outcome = (f'the new binary was removed from {dest}' if undo.rc == 0
                   else f'removing it failed, so check {dest}')
    raise Abort(f'{reason}; {outcome}')


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('host', help='SSH destination as in your ssh config, e.g. user@linux-box')
    p.add_argument('binary', help='local drover binary built for the host (same source as the hub); never run locally')
    p.add_argument('--remote-path', default='.local/bin/drover',
                   help='install path on the host: absolute, ~/..., or relative to its home (never looked up '
                        'on PATH; default %(default)s)')
    p.add_argument('--expect-label', help='abort unless the uploaded binary reports exactly this --version output')
    p.add_argument('--ssh-bin', default='ssh')
    p.add_argument('--ssh-option', action='append', default=[], metavar='OPT',
                   help='extra option passed to ssh as -o OPT (repeatable)')
    p.add_argument('--connect-timeout', type=int, default=15, help='ssh ConnectTimeout seconds (default %(default)s)')
    p.add_argument('--timeout', type=int, default=60, help='seconds per remote command (default %(default)s)')
    p.add_argument('--upload-timeout', type=int, default=600, help='seconds for the upload (default %(default)s)')
    args = p.parse_args()
    try:
        with open(args.binary, 'rb') as f:
            data = f.read()
    except OSError as error:
        sys.exit(f'upgrade-spoke: cannot read {args.binary}: {error}; nothing was changed on the host')
    host = Host(args)
    note = {}
    error = None
    try:
        flow(host, args, data, note)
    except Abort as abort:
        error = str(abort)
    finally:
        if 'stage' in note:
            gone = host.run(REMOVE, note['stage'], timeout=20)
            if gone.rc != 0:
                error = (error or '') + f'; could not remove the staged file {note["stage"]}'
            elif error:
                error += '; the staged file was removed'
    if error:
        sys.exit('upgrade-spoke: ' + error)


if __name__ == '__main__':
    main()
