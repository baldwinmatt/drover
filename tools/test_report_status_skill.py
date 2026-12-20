"""Structure checks for the report-status agent skill."""
import pathlib
import re
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
MCP = ROOT / 'src/mcp.rs'
STATE = ROOT / 'src/state.rs'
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
        section = re.search(r'## When to report\n(.*?)\n## ', text, re.S).group(1)
        bullets = [l.lower() for l in section.splitlines() if l.startswith('- ')]
        for moment in ('start', 'milestone', 'blocked', 'done'):
            self.assertTrue(
                any(l.startswith(f'- **{moment}**') for l in bullets),
                f'no bullet for {moment}')
        self.assertIn('all three parts', text)
        self.assertNotIn('only if it adds nothing', text)

    def test_the_limit_matches_max_text_and_named_tools_exist(self):
        limit = re.search(r'const MAX_TEXT: usize = (\d+);', STATE.read_text()).group(1)
        text = self.text()
        self.assertIn(f'{limit} characters', text)
        mcp = MCP.read_text()
        for name in set(re.findall(r'`(drover_[a-z_]+)`', text)):
            self.assertIn(f'"{name}"', mcp, f'{name} is not an MCP tool')
        for param in ('completed', 'completion_outcome', 'choices'):
            self.assertIn(f'"{param}"', mcp)

    def test_a_missing_tool_never_tells_the_agent_to_stop_the_task(self):
        text = self.text()
        self.assertNotRegex(text, r'(?i)\bsay so and stop\b|\band stop\.')
        self.assertRegex(text, r'(?i)carry on with the task')

    def test_it_covers_completion_and_asking(self):
        text = self.text()
        for word in ('completed', 'completion_outcome', 'drover_ask_question', '4000'):
            self.assertIn(word, text)

    def test_it_never_asks_for_private_text(self):
        text = self.text().lower()
        self.assertRegex(text, r'never (include|put)[^.]*question[^.]*answer')
        self.assertRegex(text, r'(?i)\btokens?\b')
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
