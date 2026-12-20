#!/usr/bin/env python3
"""Measure how often a browser suite passes, optionally under CPU load.

Usage:
    python3 tools/flake-rate.py --suite desktop-layout --runs 20 --load 48
    python3 tools/flake-rate.py --cmd 'target/debug/deps/e2e-<hash> agents::' --runs 10 --load 16

Runs `node <suite>.test.mjs` in tests/browser the given number of times while
`--load` busy-loop processes compete for the CPU, then prints JSON on stdout:
the suite's own pass and failure counts, a per-check pass count for suites
that end with a JSON line holding a `checks` array, the failure reasons grouped
by their first error line, the run numbers that failed, and `dirty` (true when
the working tree had uncommitted changes). The runner does not retry, so there
are no retries to count. A timed-out run has its whole process group killed.
Progress goes to stderr. The exit status is 0 whatever the pass rate, because
this tool measures; it is 1 for bad arguments, an unknown suite, or a missing
debug binary or tests/browser/node_modules.
"""
import argparse
import contextlib
import datetime
import json
import os
import pathlib
import re
import shlex
import signal
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
REASON = re.compile(r'\w*Error[^\n:]*:[^\n]*')
BUSY = 'while True: pass'
SIGNALS = (signal.SIGTERM, signal.SIGINT)


def fail(message):
    print(message, file=sys.stderr)
    sys.exit(1)


def suite_command(suite, root=ROOT):
    root = pathlib.Path(root)
    cwd = root / 'tests/browser'
    if not (cwd / f'{suite}.test.mjs').is_file():
        fail(f'unknown suite {suite!r}: no tests/browser/{suite}.test.mjs')
    return ['node', f'{suite}.test.mjs'], cwd


def unblock_signals():
    """Run in a child before exec: it must not inherit the parent's blocked SIGTERM and SIGINT."""
    signal.pthread_sigmask(signal.SIG_SETMASK, [])


def start_load(count):
    tag = f'flake-rate-load-{os.getpid()}'  # lets a process listing tell this run's workers apart
    return [subprocess.Popen([sys.executable, '-c', BUSY, tag], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, preexec_fn=unblock_signals) for _ in range(count)]


def stop_load(workers):
    for worker in workers:
        worker.kill()
    for worker in workers:
        worker.wait()


def failure_reason(output):
    for line in output.splitlines():
        found = REASON.search(line)
        if found:
            return found.group(0).strip()
    lines = [line.strip() for line in output.splitlines() if line.strip()]
    return lines[-1][:200] if lines else 'no output'


def checks_of(output):
    """The `checks` array of the last JSON line the suite printed, if any."""
    for line in reversed(output.splitlines()):
        line = line.strip()
        if line.startswith('{'):
            try:
                checks = json.loads(line).get('checks')
            except (ValueError, AttributeError):
                return []
            return [str(c) for c in checks] if isinstance(checks, list) else []
    return []


CURRENT = {'child': None, 'workers': []}


def kill_group(child):
    try:
        os.killpg(child.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass


@contextlib.contextmanager
def signals_blocked():
    """Hold SIGTERM and SIGINT until the block ends, so a signal cannot land between a spawn and recording it."""
    old = signal.pthread_sigmask(signal.SIG_BLOCK, SIGNALS)
    try:
        yield
    finally:
        signal.pthread_sigmask(signal.SIG_SETMASK, old)


def cleanup_and_exit(number, frame):
    """On SIGTERM or SIGINT stop the busy-loop workers and the suite's process group, then exit 128 + signal.

    Further signals are ignored while cleaning up, so a second one cannot skip stopping the workers."""
    for each in SIGNALS:
        signal.signal(each, signal.SIG_IGN)
    if CURRENT['child'] is not None:
        kill_group(CURRENT['child'])
    stop_load(CURRENT['workers'])
    sys.exit(128 + number)


def run_once(command, cwd, timeout):
    """Return (ok, reason, checks). The suite runs in its own process group so a timeout cannot leak Chrome or the hub."""
    with signals_blocked():
        child = subprocess.Popen(command, cwd=cwd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, start_new_session=True, preexec_fn=unblock_signals)
        CURRENT['child'] = child
    try:
        out, err = child.communicate(timeout=timeout)
    except subprocess.TimeoutExpired:
        kill_group(child)
        child.communicate()
        return False, f'timeout after {timeout}s', []
    finally:
        CURRENT['child'] = None
    if child.returncode == 0:
        return True, '', checks_of(out)
    return False, failure_reason(err + '\n' + out), []


def git(*args, root=ROOT):
    return subprocess.run(['git', *args], cwd=root, capture_output=True, text=True).stdout.strip()


def git_commit():
    return git('rev-parse', '--short', 'HEAD') or 'unknown'


def git_dirty(root=ROOT):
    return bool(git('status', '--porcelain', root=root))


def preflight(root=ROOT):
    root = pathlib.Path(root)
    if not (root / 'target/debug/drover').is_file():
        fail('missing target/debug/drover: run `cargo build --locked` first')
    if not (root / 'tests/browser/node_modules').is_dir():
        fail('missing tests/browser/node_modules: run `npm ci` in tests/browser first')


def measure(command, name, runs, load, cwd, timeout=300):
    passes, failures, reasons, checks = 0, [], {}, {}
    previous = {n: signal.signal(n, cleanup_and_exit) for n in SIGNALS}
    workers = []
    try:
        with signals_blocked():
            workers = start_load(load)
            CURRENT['workers'] = workers
        for number in range(1, runs + 1):
            ok, reason, done = run_once(command, cwd, timeout)
            if ok:
                passes += 1
                for check in dict.fromkeys(done):
                    checks[check] = checks.get(check, 0) + 1
            else:
                failures.append({'run': number, 'reason': reason})
                reasons[reason] = reasons.get(reason, 0) + 1
            print(f'run {number}/{runs}: {"pass" if ok else "FAIL " + reason}', file=sys.stderr)
    finally:
        for number, handler in previous.items():
            signal.signal(number, handler)
        CURRENT['workers'] = []
        stop_load(workers)
    return {
        'suite': name,
        'runs': runs,
        'load': load,
        'date': datetime.date.today().isoformat(),
        'commit': git_commit(),
        'dirty': git_dirty(),
        'tests': {name: {'passes': passes, 'failures': len(failures)}, **{c: {'passes': n, 'missing': runs - n} for c, n in checks.items() if c != name}},
        'failure_reasons': reasons,
        'failures': failures,
    }


def parse_args(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    parser.add_argument('--suite', help='name of tests/browser/<suite>.test.mjs')
    parser.add_argument('--cmd', help='instead of a browser suite, any command line, run from the repository root (for example a built cargo test binary); a zero exit status is a pass')
    parser.add_argument('--runs', type=int, default=20)
    parser.add_argument('--load', type=int, default=0, help='busy-loop processes to run alongside')
    parser.add_argument('--timeout', type=int, default=300, help='seconds per run')
    args = parser.parse_args(argv)
    if args.cmd is not None and not args.cmd.strip():
        fail('--cmd must not be blank')
    if bool(args.suite) == bool(args.cmd):
        fail('give exactly one of --suite and --cmd')
    if args.runs < 1:
        fail('--runs must be at least 1')
    if args.load < 0:
        fail('--load must be 0 or more')
    if args.timeout < 1:
        fail('--timeout must be at least 1')
    return args


def target_of(args):
    """The command, its working directory and the name to report under."""
    if args.cmd:
        return shlex.split(args.cmd), ROOT, args.cmd
    command, cwd = suite_command(args.suite)
    return command, cwd, args.suite


def main():
    args = parse_args()
    command, cwd, name = target_of(args)
    if args.suite:
        preflight()
    report = measure(command, name, args.runs, args.load, cwd, args.timeout)
    print(json.dumps(report, indent=2))


if __name__ == '__main__':
    main()
