#!/usr/bin/env python3
"""Prove that a refactor slice moved code and did not change it.

Usage:
    python3 tools/check-moved.py BASE HEAD [--profile daemon|e2e] [-- PATH ...]

Diffs BASE against HEAD with no context, normalises every removed and added
line (trim, collapse whitespace, drop a visibility prefix), and compares the
multiset of removed lines with the multiset of added lines. Any line that
appears more often on one side is printed with its side ("removed" or
"added") and the exit status is 1. Exit status 0 means the diff only moved
code. Exit status 2 means git failed.

Ignored on both sides before comparing:
    blank lines, `}` lines, `impl Hub {` wrappers, `use` lines (including
    multi-line lists) and `mod` lines.
Visibility widening is allowed by dropping the prefix before comparing:
    daemon profile (default)  `pub(super)`
    e2e profile               `pub(super)` and `pub(crate)`

Whoever lands a slice runs it. It is not wired into CI. It reads git output
only and writes no files.
"""
import argparse
import collections
import re
import subprocess
import sys

PROFILES = {
    'daemon': ('pub(super)',),
    'e2e': ('pub(super)', 'pub(crate)'),
}

IGNORED_EXACT = {'', '}', 'impl Hub {'}
USE_START = re.compile(r'^use\b')
MOD_LINE = re.compile(r'^mod\s+\w+\s*(;|\{)$')


def normalise(line, profile):
    text = ' '.join(line.split())
    for prefix in PROFILES[profile]:
        if text.startswith(prefix + ' '):
            text = text[len(prefix) + 1:]
            break
    return text


def code_of(text):
    return text.split('//', 1)[0].rstrip()


class Lines(list):
    """Diff lines plus the indexes where a new hunk or file starts."""

    def __init__(self, *args):
        super().__init__(*args)
        self.breaks = set()

    def mark_break(self):
        self.breaks.add(len(self))


def significant(lines, profile):
    """Yield (normalised, raw) for each line that is not allowlisted."""
    in_use = False
    breaks = getattr(lines, 'breaks', ())
    for index, raw in enumerate(lines):
        if index in breaks:
            in_use = False
        text = normalise(raw, profile)
        if in_use:
            in_use = not code_of(text).endswith(';')
            continue
        if text in IGNORED_EXACT or MOD_LINE.match(text):
            continue
        if USE_START.match(text) or text.startswith('pub use '):
            in_use = not code_of(text).endswith(';')
            continue
        yield text, raw.strip()


def compare(removed, added, profile='daemon'):
    """Return a list of (side, line) for every unmatched line."""
    gone = collections.Counter()
    came = collections.Counter()
    samples = {}
    for text, raw in significant(removed, profile):
        gone[text] += 1
        samples.setdefault(text, raw)
    for text, raw in significant(added, profile):
        came[text] += 1
        samples.setdefault(text, raw)
    problems = []
    for text, count in sorted((gone - came).items()):
        problems.extend([('removed', samples[text])] * count)
    for text, count in sorted((came - gone).items()):
        problems.extend([('added', samples[text])] * count)
    return problems


def parse_diff(diff):
    removed, added = Lines(), Lines()
    in_header = False
    for line in diff.split('\n'):
        if line.startswith('diff --git '):
            in_header = True
            removed.mark_break()
            added.mark_break()
            continue
        if in_header:
            in_header = not line.startswith('@@')
            continue
        if line.startswith('@@'):
            removed.mark_break()
            added.mark_break()
            continue
        if line.startswith('-'):
            removed.append(line[1:])
        elif line.startswith('+'):
            added.append(line[1:])
    return removed, added


def git_diff(base, head, paths, cwd=None):
    command = ['git', 'diff', '--unified=0', '--no-color', '--no-renames', '--no-ext-diff', base, head]
    if paths:
        command += ['--'] + list(paths)
    output = subprocess.run(command, cwd=cwd, check=True, capture_output=True).stdout
    return output.decode('utf-8', errors='surrogateescape')


def main(argv=None):
    parser = argparse.ArgumentParser(description='Check that a diff only moved code.')
    parser.add_argument('base')
    parser.add_argument('head')
    parser.add_argument('--profile', choices=sorted(PROFILES), default='daemon')
    parser.add_argument('paths', nargs='*')
    args = parser.parse_args(argv)
    try:
        diff = git_diff(args.base, args.head, args.paths)
    except subprocess.CalledProcessError as error:
        sys.stderr.write(error.stderr.decode('utf-8', errors='replace'))
        return 2
    removed, added = parse_diff(diff)
    problems = compare(removed, added, args.profile)
    for side, line in problems:
        print(f'{side}: {line}')
    if problems:
        print(f'FAIL: {len(problems)} line(s) differ outside the {args.profile} allowlist')
        return 1
    print(f'OK: {len(removed)} removed and {len(added)} added line(s) only moved ({args.profile} profile)')
    return 0


if __name__ == '__main__':
    sys.exit(main())
