#!/usr/bin/env python3
"""Prove that a refactor slice moved code and did not change it.

Usage:
    python3 tools/check-moved.py BASE HEAD [--profile daemon|e2e] [-- PATH ...]

Diffs BASE against HEAD with no context, turns the removed lines and the added
lines of each hunk into Rust token streams, cuts each stream into units and
compares the multiset of removed units with the multiset of added units. Any
unit that appears more often on one side is printed with its side ("removed"
or "added") and the source line(s) it came from, and the exit status is 1.
If the default diff reports differences, the comparison is retried with the
patience, histogram and minimal algorithms, because git's alignment can split
a pure move mid-list; any clean result passes. Failure prints the default
report plus the algorithms tried. Exit status 0 means the diff only moved code. Exit status 2 means git failed.

Layout is irrelevant, so nothing rustfmt does can fail a pure move. Line
breaks, indentation and wrapping do not matter: a one-line signature equals its
wrapped form. A trailing comma before `)`, `]`, `}` or `>` is dropped, which
covers the comma rustfmt adds when it wraps a list. A changed identifier,
literal, operator or number of calls still changes a unit and fails. Strings
are compared verbatim.

A unit ends at `;`, `{`, `}`, a comma outside any `(` or `[`, a comment, or an
attribute's `]`. A new hunk or file starts a fresh token stream.

Ignored on both sides before comparing:
    `}` closers, `impl Hub {` wrappers, `use` items (including multi-line
    lists), `mod` lines, every comment (`//`, `//!`, `///`, block comments;
    a comment is never code), and a `#[cfg(test)]` attribute directly before a
    `mod` line or a `use` item (blank lines and comments between are fine).
    When that attribute is the last thing in its hunk, the unchanged line after
    the hunk is read from the file at that revision (git show) to decide.
    A hunk that starts inside a multi-line `use x::{...}` list, because the
    opening line is unchanged context, has that tail ignored up to its `;`.
    That is decided only from the file text before the hunk (git show); if it
    cannot be read, the hunk's lines are compared normally.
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

USE_OR_MOD = re.compile(r'\s*(?:pub(?:\([^)]*\))?\s+)?(?:use|mod)\b')

CLOSERS = {')', ']', '}', '>'}


class Lines(list):
    """Diff lines plus the indexes where a new hunk or file starts."""

    def __init__(self, *args):
        super().__init__(*args)
        self.breaks = set()
        self.follow = {}
        self.in_use = set()

    def mark_break(self, follow='', in_use=False):
        self.breaks.add(len(self))
        self.follow[len(self)] = follow
        if in_use:
            self.in_use.add(len(self))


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
    """Yield (hunk lines, text of the file line after the hunk or '', starts inside a use item)."""
    breaks = sorted(getattr(lines, 'breaks', ()))
    follow = getattr(lines, 'follow', {})
    in_use = getattr(lines, 'in_use', ())
    cuts = [0] + [b for b in breaks if 0 < b < len(lines)] + [len(lines)]
    for begin, end in zip(cuts, cuts[1:]):
        yield list(lines[begin:end]), follow.get(begin, ''), begin in in_use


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


NOT_USE_WORDS = {'let', 'fn', 'return', 'if', 'else', 'match', 'for', 'while', 'loop', 'impl',
                 'struct', 'enum', 'mod', 'use', 'const', 'static', 'trait', 'type', 'unsafe', 'async'}


def use_item_at(tokens, index):
    """True if a `use` item, with any visibility prefix, starts at tokens[index]."""
    if tokens[index][1] == 'use':
        return True
    if tokens[index][1] != 'pub':
        return False
    index += 1
    if index < len(tokens) and tokens[index][1] == '(':
        while index < len(tokens) and tokens[index][1] != ')':
            index += 1
        index += 1
    return index < len(tokens) and tokens[index][1] == 'use'


def ends_inside_use(text):
    """True if text, the file lines before a hunk, ends inside a `use` item."""
    inside = False
    tokens = [t for t in tokenize(text) if t[0] != 'comment']
    for index, (_, word, _, _) in enumerate(tokens):
        if inside:
            inside = word != ';'
        elif word == 'use':
            inside = True
    return inside


def use_tail_end(tokens, starts_in_use=False):
    """If the hunk starts inside a `use x::{...}` list (known from the file text before it), return the index after its `;`, else 0."""
    if not starts_in_use:
        return 0
    depth = 0
    lowest = 0
    for index, (kind, text, _, _) in enumerate(tokens):
        if kind == 'comment':
            continue
        if text == '{':
            depth += 1
        elif text == '}':
            depth -= 1
            lowest = min(lowest, depth)
        elif text == ';':
            return index + 1 if lowest < 0 else 0
        elif not (text in (',', '*', '::') or (kind == 'word' and text not in NOT_USE_WORDS)):
            return 0
    return 0


def units_of(seg_lines, starts_in_use=False):
    """Cut one hunk's token stream into (kind, tokens, first_line, last_line)."""
    tokens = drop_trailing_commas(tokenize('\n'.join(seg_lines)))
    units = []
    cur = []
    depth = 0
    stack = []

    def flush():
        nonlocal cur
        if cur:
            units.append(('code', [t[1] for t in cur], cur[0][2], cur[-1][3]))
            cur = []

    index = use_tail_end(tokens, starts_in_use)
    if index:
        units.append(('use', [], tokens[0][2], tokens[index - 1][3]))
    while index < len(tokens):
        kind, text, first, last = tokens[index]
        if kind == 'comment':
            flush()
            index += 1
            continue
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
        if not cur and use_item_at(tokens, index):
            start = index
            while index < len(tokens) and tokens[index][1] != ';':
                index += 1
            index += 1
            units.append(('use', [], tokens[start][2], tokens[min(index, len(tokens)) - 1][3]))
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
    for seg, after, starts_in_use in segments(lines):
        units = [(kind, strip_visibility(words, profile), first, last) for kind, words, first, last in units_of(seg, starts_in_use)]
        for index, (kind, words, first, last) in enumerate(units):
            if kind == 'use':
                continue
            if kind == 'code':
                if len(words) == 3 and words[0] == 'mod' and words[2] in (';', '{'):
                    continue
                if words == ['impl', 'Hub', '{']:
                    continue
            if kind == 'attr' and words == tokens_of('#[cfg(test)]'):
                following = units[index + 1] if index + 1 < len(units) else None
                if following and following[0] == 'use':
                    continue
                if not following and USE_OR_MOD.match(after):
                    continue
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


HUNK = re.compile(r'@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@')
FILE = re.compile(r'diff --git a/(.*) b/(.*)$')


def next_line(read, side, path, start, count):
    """Return the text of the file line after a hunk, or '' if unknown."""
    if read is None or path is None:
        return ''
    source = read(side, path)
    index = start + count if count else start + 1
    return source[index - 1] if 0 < index <= len(source) else ''


def text_before(read, side, path, start, count):
    """Return the text of the file lines before a hunk, or '' if unknown."""
    if read is None or path is None:
        return ''
    return '\n'.join(read(side, path)[:start - 1 if count else start])


def parse_diff(diff, read=None):
    """Split a diff into removed and added Lines.

    read(side, path), side 'old' or 'new', returns that file's lines at the
    revision, and is used to see the line after a hunk.
    """
    removed, added = Lines(), Lines()
    in_header = False
    old_path = new_path = None
    for line in diff.split('\n'):
        if line.startswith('diff --git '):
            in_header = True
            found = FILE.match(line)
            old_path, new_path = found.groups() if found else (None, None)
            removed.mark_break()
            added.mark_break()
            continue
        if in_header:
            in_header = not line.startswith('@@')
            if in_header:
                continue
        if line.startswith('@@'):
            found = HUNK.match(line)
            if found:
                old_start, old_count, new_start, new_count = found.groups()
                old_args = (read, 'old', old_path, int(old_start), int(old_count or 1))
                new_args = (read, 'new', new_path, int(new_start), int(new_count or 1))
                removed.mark_break(next_line(*old_args), ends_inside_use(text_before(*old_args)))
                added.mark_break(next_line(*new_args), ends_inside_use(text_before(*new_args)))
            else:
                removed.mark_break()
                added.mark_break()
            continue
        if line.startswith('-'):
            removed.append(line[1:])
        elif line.startswith('+'):
            added.append(line[1:])
    return removed, added


ALGORITHMS = ('default', 'patience', 'histogram', 'minimal')


def git_diff(base, head, paths, cwd=None, algorithm='default'):
    command = ['git', 'diff', '--unified=0', '--no-color', '--no-renames', '--no-ext-diff']
    if algorithm != 'default':
        command.append(f'--diff-algorithm={algorithm}')
    command += [base, head]
    if paths:
        command += ['--'] + list(paths)
    output = subprocess.run(command, cwd=cwd, check=True, capture_output=True).stdout
    return output.decode('utf-8', errors='surrogateescape')


def git_file(revision, path, cwd=None):
    result = subprocess.run(['git', 'show', f'{revision}:{path}'], cwd=cwd, capture_output=True)
    if result.returncode:
        return []
    return result.stdout.decode('utf-8', errors='surrogateescape').split('\n')


def main(argv=None):
    parser = argparse.ArgumentParser(description='Check that a diff only moved code.')
    parser.add_argument('base')
    parser.add_argument('head')
    parser.add_argument('--profile', choices=sorted(PROFILES), default='daemon')
    parser.add_argument('paths', nargs='*')
    args = parser.parse_args(argv)
    def read(side, path):
        return git_file(args.base if side == 'old' else args.head, path)

    first = None
    for algorithm in ALGORITHMS:
        try:
            diff = git_diff(args.base, args.head, args.paths, algorithm=algorithm)
        except subprocess.CalledProcessError as error:
            sys.stderr.write(error.stderr.decode('utf-8', errors='replace'))
            return 2
        removed, added = parse_diff(diff, read)
        problems = compare(removed, added, args.profile)
        if first is None:
            first = (removed, added, problems)
        if not problems:
            if algorithm != 'default':
                print(f'note: the default diff algorithm reported differences; the {algorithm} algorithm found only a move')
            break
    else:
        removed, added, problems = first
        for side, line in problems:
            print(f'{side}: {line}')
        print(f'tried diff algorithms: {", ".join(ALGORITHMS)}')
    if problems:
        print(f'FAIL: {len(problems)} line(s) differ outside the {args.profile} allowlist')
        return 1
    print(f'OK: {len(removed)} removed and {len(added)} added line(s) only moved ({args.profile} profile)')
    return 0


if __name__ == '__main__':
    sys.exit(main())
