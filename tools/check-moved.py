#!/usr/bin/env python3
"""Prove that a refactor slice moved code and did not change it.

Usage:
    python3 tools/check-moved.py BASE HEAD [--profile daemon|e2e] [-- PATH ...]

Diffs BASE against HEAD with no context, turns the removed lines and the added
lines of each hunk into Rust token streams, cuts each stream into units and
compares the multiset of removed units with the multiset of added units. Any
unit that appears more often on one side is printed with its side ("removed"
or "added") and the source line(s) it came from, and the exit status is 1.
Exit status 0 means the diff only moved code. Exit status 2 means git failed.

Layout is irrelevant, so nothing rustfmt does can fail a pure move. Line
breaks, indentation and wrapping do not matter: a one-line signature equals its
wrapped form. A trailing comma before `)`, `]`, `}` or `>` is dropped, which
covers the comma rustfmt adds when it wraps a list. A changed identifier,
literal, operator or number of calls still changes a unit and fails. Strings
and comments are compared verbatim (comments with whitespace collapsed).

A unit ends at `;`, `{`, `}`, a comma outside any `(` or `[`, a comment, or an
attribute's `]`. A new hunk or file starts a fresh token stream.

Ignored on both sides before comparing:
    `}` closers, `impl Hub {` wrappers, `use` items (including multi-line
    lists and a comment trailing on the same line), `mod` lines, and a
    `#[cfg(test)]` attribute directly before a `mod` line.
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

TOKEN = re.compile(r"""
    (?P<ws>[ \t\r\n]+)
  | (?P<comment>//[^\n]*|/\*.*?(?:\*/|\Z))
  | (?P<lit>b?r(?P<hashes>\#*)".*?"(?P=hashes)|b?r\#*".*\Z|b?"(?:\\.|[^"\\])*"|b?".*\Z
      |b?'(?:\\(?:u\{[^}]*\}|x[0-9a-fA-F]{2}|.)|[^\\'\n])')
  | (?P<word>'[^\W\d]\w*|[^\W\d]\w*|\d\w*(?:\.\d\w*)?)
  | (?P<op>\.\.=|\.\.\.|::|->|=>|==|!=|<=|>=|&&|\|\||\+=|-=|\*=|/=|%=|\^=|&=|\|=|\.\.)
  | (?P<other>.)
""", re.VERBOSE | re.DOTALL)

CLOSERS = {')', ']', '}', '>'}


class Lines(list):
    """Diff lines plus the indexes where a new hunk or file starts."""

    def __init__(self, *args):
        super().__init__(*args)
        self.breaks = set()

    def mark_break(self):
        self.breaks.add(len(self))


def tokenize(text):
    """Return [(kind, text, first_line, last_line)] without whitespace."""
    tokens = []
    line = 0
    last = 0
    for match in TOKEN.finditer(text):
        kind = match.lastgroup
        if kind == 'hashes':
            kind = 'lit'
        line += text.count('\n', last, match.start())
        last = match.start()
        span = text.count('\n', match.start(), match.end())
        if kind != 'ws':
            value = match.group()
            if kind == 'comment':
                value = ' '.join(re.split(r'[ \t\r\n]+', value.strip(' \t\r\n')))
            tokens.append((kind, value, line, line + span))
    return tokens


def segments(lines):
    breaks = sorted(getattr(lines, 'breaks', ()))
    cuts = [0] + [b for b in breaks if 0 < b < len(lines)] + [len(lines)]
    for begin, end in zip(cuts, cuts[1:]):
        yield list(lines[begin:end])


def strip_visibility(words, profile):
    prefixes = [tokens_of(prefix) for prefix in PROFILES[profile]]
    out = []
    index = 0
    while index < len(words):
        for prefix in prefixes:
            if words[index:index + len(prefix)] == prefix:
                index += len(prefix)
                break
        else:
            out.append(words[index])
            index += 1
    return out


def tokens_of(text):
    return [t[1] for t in tokenize(text)]


def drop_trailing_commas(tokens):
    kept = []
    for index, token in enumerate(tokens):
        if token[1] == ',' and token[0] == 'other' and index + 1 < len(tokens) and tokens[index + 1][1] in CLOSERS:
            continue
        kept.append(token)
    return kept


def units_of(seg_lines):
    """Cut one hunk's token stream into (kind, tokens, first_line, last_line)."""
    tokens = drop_trailing_commas(tokenize('\n'.join(seg_lines)))
    units = []
    cur = []
    depth = 0
    stack = []
    use_end_line = None

    def flush():
        nonlocal cur
        if cur:
            units.append(('code', [t[1] for t in cur], cur[0][2], cur[-1][3]))
            cur = []

    index = 0
    while index < len(tokens):
        kind, text, first, last = tokens[index]
        if kind == 'comment':
            flush()
            if use_end_line != first:
                units.append(('comment', [text], first, last))
            index += 1
            continue
        use_end_line = None
        nxt = tokens[index + 1][1] if index + 1 < len(tokens) else ''
        if not cur and text == '#' and (nxt == '[' or (nxt == '!' and index + 2 < len(tokens) and tokens[index + 2][1] == '[')):
            start = index
            index += 2 if nxt == '[' else 3
            nest = 1
            while index < len(tokens) and nest:
                nest += {'[': 1, ']': -1}.get(tokens[index][1], 0)
                index += 1
            units.append(('attr', [t[1] for t in tokens[start:index]], tokens[start][2], tokens[index - 1][3]))
            continue
        if not cur and (text == 'use' or (text == 'pub' and nxt == 'use')):
            while index < len(tokens) and tokens[index][1] != ';':
                index += 1
            use_end_line = tokens[index][3] if index < len(tokens) else None
            index += 1
            continue
        cur.append(tokens[index])
        if text in ('(', '['):
            depth += 1
        elif text in (')', ']'):
            depth = max(depth - 1, 0)
        elif text == '{':
            flush()
            stack.append(depth)
            depth = 0
        elif text == '}':
            cur.pop()
            flush()
            depth = stack.pop() if stack else 0
        elif text in (';', ',') and depth == 0:
            flush()
        index += 1
    flush()
    return units


def significant(lines, profile):
    """Yield (key, display) for each unit that is not allowlisted."""
    for seg in segments(lines):
        units = [(kind, strip_visibility(words, profile), first, last) for kind, words, first, last in units_of(seg)]
        for index, (kind, words, first, last) in enumerate(units):
            if kind == 'code':
                if len(words) == 3 and words[0] == 'mod' and words[2] in (';', '{'):
                    continue
                if words == ['impl', 'Hub', '{']:
                    continue
            if kind == 'attr' and words == tokens_of('#[cfg(test)]'):
                following = units[index + 1] if index + 1 < len(units) else None
                if following and following[0] == 'code' and len(following[1]) == 3 and following[1][0] == 'mod' and following[1][2] in (';', '{'):
                    continue
            display = ' '.join(part.strip() for part in seg[first:last + 1])
            yield tuple(words), display


def compare(removed, added, profile='daemon'):
    """Return a list of (side, line) for every unmatched unit."""
    gone = collections.Counter()
    came = collections.Counter()
    samples = {}
    for key, display in significant(removed, profile):
        gone[key] += 1
        samples.setdefault(key, display)
    for key, display in significant(added, profile):
        came[key] += 1
        samples.setdefault(key, display)
    problems = []
    for key, count in sorted((gone - came).items()):
        problems.extend([('removed', samples[key])] * count)
    for key, count in sorted((came - gone).items()):
        problems.extend([('added', samples[key])] * count)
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
