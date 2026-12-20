"""Structure checks for the report-status agent skill."""
import pathlib
import re
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
SKILL = ROOT / '.agents/skills/report-status/SKILL.md'
LINK = ROOT / '.claude/skills/report-status'
WORK = ROOT / '.agents/skills/work-next-ticket/SKILL.md'


class ReportStatusSkillTest(unittest.TestCase):
    def text(self):
        return SKILL.read_text()

    def test_frontmatter_names_the_skill(self):
        head = re.match(r'---\n(.*?)\n---\n', self.text(), re.S)
        self.assertIsNotNone(head, 'missing frontmatter')
        fields = dict(line.split(': ', 1) for line in head.group(1).splitlines())
        self.assertEqual(fields['name'], 'report-status')
        self.assertGreater(len(fields['description']), 20)

    def test_it_gives_the_convention_line_and_when_to_report(self):
        text = self.text()
        self.assertIn('doing: ... | next: ... | blocked: ...', text)
        for moment in ('start', 'milestone', 'blocked', 'done'):
            self.assertRegex(text.lower(), moment)

    def test_it_covers_completion_and_asking(self):
        text = self.text()
        for word in ('completed', 'completion_outcome', 'drover_ask_question', '4000'):
            self.assertIn(word, text)

    def test_it_never_asks_for_private_text(self):
        text = self.text().lower()
        self.assertRegex(text, r'never (include|put)[^.]*question[^.]*answer')
        self.assertIn('token', text)
        self.assertRegex(text, r'full document|whole document')

    def test_it_states_cli_support_and_remote_gaps(self):
        text = self.text()
        for cli in ('Claude Code', 'Codex', 'OpenCode'):
            self.assertIn(cli, text)
        self.assertIn('not verified', text)
        self.assertRegex(text, r'(?i)remote')

    def test_claude_skills_entry_is_a_relative_symlink_like_its_siblings(self):
        self.assertTrue(LINK.is_symlink())
        self.assertEqual(
            LINK.readlink(), pathlib.Path('../../.agents/skills/report-status'))
        self.assertTrue((LINK / 'SKILL.md').is_file())

    def test_work_next_ticket_calls_it_at_each_point(self):
        text = WORK.read_text()
        self.assertIn('report-status', text)
        for moment in ('start', 'milestone', 'block', 'complet'):
            self.assertIn(moment, text.lower())


if __name__ == '__main__':
    unittest.main()
