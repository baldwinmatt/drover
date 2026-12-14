"""Synthetic before and after pairs for the moved-not-changed check."""
import importlib.util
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


class CommandTests(unittest.TestCase):
    def git(self, root, *args):
        env = dict(os.environ, GIT_AUTHOR_NAME='t', GIT_AUTHOR_EMAIL='t@t', GIT_COMMITTER_NAME='t', GIT_COMMITTER_EMAIL='t@t')
        subprocess.run(['git', *args], cwd=root, check=True, capture_output=True, env=env)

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


if __name__ == '__main__':
    unittest.main()
