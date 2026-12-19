#!/usr/bin/env python3
"""Measure how often a browser suite passes, optionally under CPU load.

Usage:
    python3 tools/flake-rate.py --suite desktop-layout --runs 20 --load 48

Runs `node <suite>.test.mjs` in tests/browser the given number of times while
`--load` busy-loop processes compete for the CPU, then prints JSON on stdout:
per-test pass and failure counts, the failure reasons grouped by their first
assertion line, and the run numbers that failed. A browser suite file is one
test here; the runner does not retry, so there are no retries to count.
Progress goes to stderr. The exit status is 0 whatever the pass rate, because
this tool measures; it is 2 for an unknown suite.
"""
import argparse
import datetime
import json
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
REASON = re.compile(r'(?:\w*Error[^\n:]*:|first_failure|timeout)[^\n]*')
BUSY = 'while True: pass'


def suite_command(suite, root=ROOT):
    root = pathlib.Path(root)
    cwd = root / 'tests/browser'
    if not (cwd / f'{suite}.test.mjs').is_file():
        sys.exit(f'unknown suite {suite!r}: no tests/browser/{suite}.test.mjs')
    return ['node', f'{suite}.test.mjs'], cwd


def start_load(count):
    return [subprocess.Popen([sys.executable, '-c', BUSY], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) for _ in range(count)]


def stop_load(workers):
    for worker in workers:
        worker.kill()
    for worker in workers:
        worker.wait()


def failure_reason(output):
    for line in output.splitlines():
        found = REASON.search(line)
        if found and 'first_failure' not in found.group(0):
            return found.group(0).strip()
    lines = [line.strip() for line in output.splitlines() if line.strip()]
    return lines[-1][:200] if lines else 'no output'


def run_once(command, cwd, timeout):
    try:
        done = subprocess.run(command, cwd=cwd, capture_output=True, text=True, timeout=timeout)
    except subprocess.TimeoutExpired:
        return False, f'timeout after {timeout}s'
    if done.returncode == 0:
        return True, ''
    return False, failure_reason(done.stderr + '\n' + done.stdout)


def git_commit():
    done = subprocess.run(['git', 'rev-parse', '--short', 'HEAD'], cwd=ROOT, capture_output=True, text=True)
    return done.stdout.strip() or 'unknown'


def measure(command, name, runs, load, cwd, timeout=300):
    passes, failures, reasons = 0, [], {}
    workers = start_load(load)
    try:
        for number in range(1, runs + 1):
            ok, reason = run_once(command, cwd, timeout)
            if ok:
                passes += 1
            else:
                failures.append({'run': number, 'reason': reason})
                reasons[reason] = reasons.get(reason, 0) + 1
            print(f'run {number}/{runs}: {"pass" if ok else "FAIL " + reason}', file=sys.stderr)
    finally:
        stop_load(workers)
    return {
        'suite': name,
        'runs': runs,
        'load': load,
        'date': datetime.date.today().isoformat(),
        'commit': git_commit(),
        'tests': {name: {'passes': passes, 'failures': len(failures)}},
        'failure_reasons': reasons,
        'failures': failures,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    parser.add_argument('--suite', required=True, help='name of tests/browser/<suite>.test.mjs')
    parser.add_argument('--runs', type=int, default=20)
    parser.add_argument('--load', type=int, default=0, help='busy-loop processes to run alongside')
    parser.add_argument('--timeout', type=int, default=300, help='seconds per run')
    args = parser.parse_args()
    command, cwd = suite_command(args.suite)
    report = measure(command, args.suite, args.runs, args.load, cwd, args.timeout)
    print(json.dumps(report, indent=2))


if __name__ == '__main__':
    main()
