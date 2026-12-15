"""Synthetic before and after pairs for the moved-not-changed check."""
import contextlib
import importlib.util
import io
import os
import pathlib
import subprocess
import tempfile
import unittest

spec = importlib.util.spec_from_file_location('check_moved', pathlib.Path(__file__).with_name('check-moved.py'))
check = importlib.util.module_from_spec(spec)
spec.loader.exec_module(check)

BEFORE = '''\
use std::fmt;
impl Hub {
    fn keep(&self) -> u8 {
        1
    }
    fn moved(&self) -> u8 {
        2
    }
}
'''


def lines(text):
    return text.splitlines()


def tail(text):
    """Lines of a hunk that starts inside a use item."""
    out = check.Lines()
    out.mark_break('', True)
    out.extend(text.splitlines())
    return out


class CompareTests(unittest.TestCase):
    def test_pure_move_passes(self):
        removed = lines('    fn moved(&self) -> u8 {\n        2\n    }\n')
        added = lines('    fn moved(&self) -> u8 {\n        2\n    }\n')
        self.assertEqual(check.compare(removed, added), [])

    def test_reordered_and_reindented_move_passes(self):
        removed = lines('fn a() {\n    one();\n    two();\n}\nfn b() {\n    three();\n}')
        added = lines('  fn b() {\n  three();\n  }\n  fn a() {\n  one();\n  two();\n  }')
        self.assertEqual(check.compare(removed, added), [])

    def test_changed_line_fails_on_both_sides(self):
        removed = lines('    fn moved(&self) -> u8 {\n        2\n    }')
        added = lines('    fn moved(&self) -> u8 {\n        3\n    }')
        self.assertEqual(check.compare(removed, added), [('removed', '2'), ('added', '3')])

    def test_duplicated_line_fails(self):
        problems = check.compare(['call();'], ['call();', 'call();'])
        self.assertEqual(problems, [('added', 'call();')])

    def test_allowlisted_lines_pass(self):
        removed = lines('use a::b;\nimpl Hub {\nuse c::{\n    d,\n    e,\n};\n}\n\nmod old;')
        added = lines('use a::b::c;\nuse x::{\n    y,\n};\nimpl Hub {\n}\nmod new {\nmod tests;\n')
        self.assertEqual(check.compare(removed, added), [])

    def test_use_list_members_do_not_hide_real_changes(self):
        self.assertEqual(check.compare([], ['use a::{', '    b,', '};', 'let x = 1;']), [('added', 'let x = 1;')])

    def test_pub_super_widening_passes_in_daemon_profile(self):
        self.assertEqual(check.compare(['fn helper() {'], ['pub(super) fn helper() {']), [])

    def test_crate_widening_fails_daemon_but_passes_e2e(self):
        removed, added = ['fn helper() {'], ['pub(crate) fn helper() {']
        self.assertEqual(
            check.compare(removed, added, 'daemon'),
            [('removed', 'fn helper() {'), ('added', 'pub(crate) fn helper() {')],
        )
        self.assertEqual(check.compare(removed, added, 'e2e'), [])

    def test_plain_pub_is_never_allowed(self):
        self.assertEqual(len(check.compare(['fn helper() {'], ['pub fn helper() {'], 'e2e')), 2)

    def test_multiline_use_skipping_resets_at_each_hunk(self):
        diff = 'diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1 +1 @@\n-use a::{\n+use z::{\n@@ -5 +5 @@\n-two();\n+three();\n'
        removed, added = check.parse_diff(diff)
        self.assertEqual(check.compare(removed, added), [('removed', 'two();'), ('added', 'three();')])

    def test_multiline_use_skipping_resets_at_each_file(self):
        diff = 'diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1 +1 @@\n-use a::{\n+use z::{\ndiff --git a/b b/b\n--- a/b\n+++ b/b\n@@ -5 +5 @@\n-two();\n+three();\n'
        removed, added = check.parse_diff(diff)
        self.assertEqual(check.compare(removed, added), [('removed', 'two();'), ('added', 'three();')])

    def test_parse_diff_skips_file_headers(self):
        diff = 'diff --git a/x.rs b/x.rs\n--- a/x.rs\n+++ b/x.rs\n@@ -1 +1 @@\n-old\n+new\n'
        self.assertEqual(check.parse_diff(diff), (['old'], ['new']))

    def test_parse_diff_keeps_content_lines_that_look_like_headers(self):
        diff = 'diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n---foo\n+++bar\n'
        self.assertEqual(check.parse_diff(diff), (['--foo'], ['++bar']))

    def test_parse_diff_does_not_split_lines_at_unicode_separators(self):
        for sep in ('\u2028', '\u2029', '\x85', '\x0b', '\x0c', '\x1c', '\r'):
            diff = 'diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1 +1 @@\n-let s = "a%sb";\n+let s = "a%sc";\n' % (sep, sep)
            removed, added = check.parse_diff(diff)
            self.assertEqual(
                check.compare(removed, added),
                [('removed', 'let s = "a%sb";' % sep), ('added', 'let s = "a%sc";' % sep)],
                repr(sep),
            )

    def test_use_line_with_trailing_comment_ends_the_use(self):
        problems = check.compare(['use a::b; // note', 'fn old() {}'], ['fn new() {}'])
        self.assertEqual(problems, [('removed', 'fn old() {}'), ('added', 'fn new() {}')])

    def test_wrapped_signature_with_widening_and_trailing_comma_passes(self):
        removed = ['    async fn send(&self, id: &str, text: &str) -> Result<Vec<crate::state::DeliveryView>> {']
        added = lines(
            'pub(super) async fn send(\n    &self,\n    id: &str,\n    text: &str,\n) -> Result<Vec<crate::state::DeliveryView>> {'
        )
        self.assertEqual(check.compare(removed, added, 'daemon'), [])

    def test_rewrapped_call_chain_passes(self):
        removed = ['let v = a.b(x).c(y).d();']
        added = lines('let v = a\n    .b(x)\n    .c(y)\n    .d();')
        self.assertEqual(check.compare(removed, added), [])
        self.assertEqual(check.compare(added, removed), [])

    def test_wrapped_call_arguments_and_struct_literal_pass(self):
        removed = lines('call(a, b);\nlet s = S { x: 1, y: 2 };')
        added = lines('call(\n    a,\n    b,\n);\nlet s = S {\n    x: 1,\n    y: 2,\n};')
        self.assertEqual(check.compare(removed, added), [])

    def test_changed_tokens_fail_in_wrapped_code(self):
        wrapped = lines('call(\n    a,\n    b,\n);')
        for changed in ('call(a, c);', 'call(a, b, b);', 'calls(a, b);', 'call(a, b) + 1;', 'call(a, "b");'):
            self.assertNotEqual(check.compare(wrapped, [changed]), [], changed)
        self.assertNotEqual(check.compare(['call(a, b);'], ['call(a, b);', 'call(a, b);']), [])

    def test_changed_string_literal_fails_even_when_wrapped(self):
        removed = ['let s = "a  b";']
        added = lines('let s =\n    "a b";')
        self.assertEqual(len(check.compare(removed, added)), 2)

    def test_cfg_test_before_mod_passes(self):
        self.assertEqual(check.compare([], lines('#[cfg(test)]\nmod test_support;')), [])
        self.assertEqual(check.compare(lines('#[cfg(test)]\nmod tests {\n}'), lines('#[cfg(test)]\nmod tests;')), [])

    def test_cfg_test_before_anything_else_fails(self):
        problems = check.compare([], lines('#[cfg(test)]\nfn helper() {'))
        self.assertEqual(problems, [('added', '#[cfg(test)]'), ('added', 'fn helper() {')])

    def test_other_attribute_before_mod_fails(self):
        self.assertEqual(check.compare([], ['#[allow(dead_code)]', 'mod m;']), [('added', '#[allow(dead_code)]')])

    def test_cfg_test_before_use_passes(self):
        self.assertEqual(check.compare([], lines('#[cfg(test)]\nuse runtime::monitor;')), [])
        self.assertEqual(check.compare([], lines('#[cfg(test)]\npub use a::b;')), [])

    def test_cfg_test_before_multiline_use_passes(self):
        self.assertEqual(check.compare([], lines('#[cfg(test)]\nuse socket::{\n    serve_conn,\n    other,\n};')), [])

    def test_cfg_test_before_other_items_still_fails(self):
        for item in ('fn helper() {', 'struct S;', 'impl S {', 'let x = 1;', 'x.run();'):
            problems = check.compare([], ['#[cfg(test)]', item])
            self.assertIn(('added', '#[cfg(test)]'), problems, item)

    def test_cfg_test_with_blank_line_before_use_passes(self):
        self.assertEqual(check.compare([], lines('#[cfg(test)]\n\nuse a::b;')), [])
        self.assertEqual(check.compare([], lines('#[cfg(test)]\n\nfn f() {')), [('added', '#[cfg(test)]'), ('added', 'fn f() {')])

    def test_use_with_a_changed_statement_after_cfg_test_use_still_fails(self):
        problems = check.compare([], lines('#[cfg(test)]\nuse a::b;\nlet x = 1;'))
        self.assertEqual(problems, [('added', 'let x = 1;')])

    def test_hunk_starting_inside_a_use_list_passes(self):
        removed = tail('    d,\n    e,\n};')
        added = tail('    d,\n    e,\n    f,\n};')
        self.assertEqual(check.compare(removed, added), [])
        self.assertEqual(check.compare([], tail('    f,\n};')), [])
        self.assertEqual(check.compare([], tail('    f,\n    g::{h, i},\n};')), [])

    def test_hunk_starting_inside_a_use_list_still_checks_later_code(self):
        added = tail('    f,\n};\nlet x = 1;')
        self.assertEqual(check.compare([], added), [('added', 'let x = 1;')])

    def test_unproven_use_tail_is_compared_normally(self):
        problems = check.compare(['    a,', '    b,', '};'], ['    a,', '    c,', '};'])
        self.assertIn(('removed', 'b,'), problems)
        self.assertIn(('added', 'c,'), problems)

    def test_use_tail_is_decided_from_the_file_text_before_the_hunk(self):
        self.assertTrue(check.ends_inside_use('mod a;\nuse a::{\n    b,'))
        self.assertTrue(check.ends_inside_use('pub(super) use a::{\n    b,'))
        self.assertTrue(check.ends_inside_use('use a::{\n    b, // use c;\n'))
        self.assertFalse(check.ends_inside_use('use a::{b};\nlet s = S {\n    a,'))
        self.assertFalse(check.ends_inside_use(''))

    def test_hunk_in_a_struct_literal_after_a_use_is_not_a_use_tail(self):
        files = {('old', 'a.rs'): ['use a::b;', 'let s = S {', '    a,', '    b,', '};'],
                 ('new', 'a.rs'): ['use a::b;', 'let s = S {', '    a,', '    c,', '};']}
        text = 'diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -4,2 +4,2 @@\n-    b,\n-};\n+    c,\n+};\n'
        removed, added = check.parse_diff(text, lambda side, path: files[(side, path)])
        self.assertEqual(check.compare(removed, added), [('removed', 'b,'), ('added', 'c,')])

    def test_rewrapped_use_list_tail_from_a_real_diff_passes(self):
        files = {('old', 'a.rs'): ['use a::{', '    b, c,', '    d,', '};', 'fn f() {}'],
                 ('new', 'a.rs'): ['use a::{', '    b,', '    c,', '    d,', '};', 'fn f() {}']}
        text = 'diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -2,2 +2,3 @@\n-    b, c,\n-    d,\n+    b,\n+    c,\n+    d,\n'
        removed, added = check.parse_diff(text, lambda side, path: files[(side, path)])
        self.assertEqual(check.compare(removed, added), [])
        self.assertTrue(removed.in_use and added.in_use)

    def test_visibility_prefixed_use_items_are_ignored(self):
        for prefix in ('pub ', 'pub(super) ', 'pub(crate) ', 'pub(in crate::a) '):
            self.assertEqual(check.compare([], [prefix + 'use a::b;']), [], prefix)
        self.assertEqual(check.compare([], ['pub(super) use a::{', '    b,', '};']), [])
        self.assertEqual(check.compare([], ['pub(super) fn x() {}']), [('added', 'pub(super) fn x() {}')])
        self.assertEqual(check.compare([], ['pub(crate) fn x() {}']), [('added', 'pub(crate) fn x() {}')])

    def test_hunk_ending_a_block_is_not_mistaken_for_a_use_tail(self):
        self.assertEqual(check.compare([], lines('    call();\n}\n')), [('added', 'call();')])
        self.assertEqual(check.compare([], lines('    let x = 1;\n};')), [('added', '};'), ('added', 'let x = 1;')])

    def test_added_comments_and_module_docs_are_ignored(self):
        added = lines('//! Socket code.\n\n/// Doc.\n// plain\n/* block */\nfn f() {\n}')
        self.assertEqual(check.compare(lines('fn f() {\n}'), added), [])
        self.assertEqual(check.compare([], ['//! Only a doc line']), [])

    def test_comment_does_not_hide_code_on_the_same_line(self):
        self.assertEqual(check.compare([], ['call(); // note']), [('added', 'call(); // note')])
        self.assertEqual(check.compare(['call();'], ['call(); // note']), [])

    def test_lone_cfg_test_at_end_of_hunk_uses_the_next_file_line(self):
        def diff(next_text):
            text = 'diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -3,0 +4 @@ mod x;\n+#[cfg(test)]\n'
            files = {('new', 'a.rs'): ['', '', '', '#[cfg(test)]', next_text], ('old', 'a.rs'): []}
            removed, added = check.parse_diff(text, lambda side, path: files[(side, path)])
            return check.compare(removed, added)

        self.assertEqual(diff('use socket::serve_conn;'), [])
        self.assertEqual(diff('mod socket;'), [])
        self.assertEqual(diff('fn helper() {'), [('added', '#[cfg(test)]')])
        self.assertEqual(diff(''), [('added', '#[cfg(test)]')])


class CommandTests(unittest.TestCase):
    def git(self, root, *args):
        env = dict(os.environ, GIT_AUTHOR_NAME='t', GIT_AUTHOR_EMAIL='t@t', GIT_COMMITTER_NAME='t', GIT_COMMITTER_EMAIL='t@t')
        subprocess.run(['git', *args], cwd=root, check=True, capture_output=True, env=env)

    def test_command_accepts_cfg_test_added_before_an_unchanged_use(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            self.git(root, 'init', '-q')
            (root / 'a.rs').write_text('mod a;\nuse b::c;\nfn f() {}\n')
            self.git(root, 'add', '.')
            self.git(root, 'commit', '-qm', 'base')
            (root / 'a.rs').write_text('mod a;\n#[cfg(test)]\nuse b::c;\nfn f() {}\n')
            self.git(root, 'commit', '-qam', 'cfg')
            (root / 'a.rs').write_text('mod a;\n#[cfg(test)]\nuse b::c;\n#[cfg(test)]\nfn f() {}\n')
            self.git(root, 'commit', '-qam', 'cfg fn')
            cwd = os.getcwd()
            os.chdir(root)
            try:
                self.assertEqual(check.main(['HEAD~2', 'HEAD~1']), 0)
                self.assertEqual(check.main(['HEAD~1', 'HEAD']), 1)
            finally:
                os.chdir(cwd)

    def test_command_reports_offending_lines_and_exit_status(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            self.git(root, 'init', '-q')
            (root / 'a.rs').write_text(BEFORE)
            self.git(root, 'add', '.')
            self.git(root, 'commit', '-qm', 'base')
            (root / 'a.rs').write_text(BEFORE.replace('        2\n', '        3\n'))
            self.git(root, 'commit', '-qam', 'change')
            cwd = os.getcwd()
            os.chdir(root)
            try:
                self.assertEqual(check.main(['HEAD~1', 'HEAD']), 1)
                self.assertEqual(check.main(['HEAD', 'HEAD']), 0)
                self.assertEqual(check.main(['HEAD~1', 'no-such-revision']), 2)
            finally:
                os.chdir(cwd)

    def run_main(self, outcomes):
        """Run main with git_diff patched; outcomes maps algorithm to a diff text."""
        calls = []

        def fake(base, head, paths, cwd=None, algorithm='default'):
            calls.append(algorithm)
            return outcomes[algorithm]

        original_diff, original_file = check.git_diff, check.git_file
        check.git_diff, check.git_file = fake, lambda *args: []
        out = io.StringIO()
        try:
            with contextlib.redirect_stdout(out):
                status = check.main(['a', 'b'])
        finally:
            check.git_diff, check.git_file = original_diff, original_file
        return status, calls, out.getvalue()

    HEAD = 'diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n'
    CLEAN = HEAD + '-call();\n+call();\n'
    CHANGED = HEAD + '-call(1);\n+call(2);\n'

    def test_default_algorithm_clean_is_not_retried(self):
        status, calls, _ = self.run_main({a: self.CLEAN for a in check.ALGORITHMS})
        self.assertEqual((status, calls), (0, ['default']))

    def test_a_later_algorithm_finding_a_clean_move_passes(self):
        outcomes = {a: self.CHANGED for a in check.ALGORITHMS}
        outcomes['histogram'] = self.CLEAN
        status, calls, out = self.run_main(outcomes)
        self.assertEqual((status, calls), (0, ['default', 'patience', 'histogram']))
        self.assertIn('histogram', out)

    def test_real_change_fails_under_every_algorithm(self):
        status, calls, out = self.run_main({a: self.CHANGED for a in check.ALGORITHMS})
        self.assertEqual((status, calls), (1, list(check.ALGORITHMS)))
        self.assertIn('removed: call(1);', out)
        self.assertIn('tried diff algorithms: default, patience, histogram, minimal', out)

    def test_git_error_stops_with_status_2(self):
        def boom(*args, **kwargs):
            raise subprocess.CalledProcessError(128, 'git', stderr=b'bad')
        original = check.git_diff
        check.git_diff = boom
        try:
            self.assertEqual(check.main(['a', 'b']), 2)
        finally:
            check.git_diff = original

    def test_real_change_in_a_repo_fails_under_every_algorithm(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            self.git(root, 'init', '-q')
            (root / 'a.rs').write_text(BEFORE)
            self.git(root, 'add', '.')
            self.git(root, 'commit', '-qm', 'base')
            (root / 'a.rs').write_text(BEFORE.replace('        2\n', '        3\n'))
            self.git(root, 'commit', '-qam', 'change')
            cwd = os.getcwd()
            os.chdir(root)
            try:
                for algorithm in check.ALGORITHMS:
                    diff = check.git_diff('HEAD~1', 'HEAD', [], algorithm=algorithm)
                    removed, added = check.parse_diff(diff)
                    self.assertTrue(check.compare(removed, added), algorithm)
                self.assertEqual(check.main(['HEAD~1', 'HEAD']), 1)
            finally:
                os.chdir(cwd)


if __name__ == '__main__':
    unittest.main()
