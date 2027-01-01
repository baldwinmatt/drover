"""Structure checks for the build-commander agent skill."""
import pathlib
import re
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
SKILL_DIR = ROOT / '.agents/skills/build-commander'
LINK = ROOT / '.claude/skills/build-commander'


class BuildCommanderSkillTest(unittest.TestCase):
    def setUp(self):
        self.skill = (SKILL_DIR / 'SKILL.md').read_text()
        self.worker = (SKILL_DIR / 'references/worker-rules.md').read_text()

    def test_only_the_owner_can_invoke_it(self):
        head = re.match(r'---\n(.*?)\n---\n', self.skill, re.S).group(1)
        self.assertIn('name: build-commander', head.splitlines())
        self.assertIn('disable-model-invocation: true', head.splitlines())

    def test_every_linked_file_ships_with_it(self):
        links = re.findall(r'\]\(([^)]+)\)', self.skill)
        self.assertTrue(links)
        for link in links:
            self.assertTrue((SKILL_DIR / link).is_file(), link)
        self.assertTrue(LINK.is_symlink())
        self.assertEqual(
            LINK.readlink(), pathlib.Path('../../.agents/skills/build-commander'))

    def test_release_archives_include_it(self):
        self.assertIn("'skills/build-commander'", (ROOT / 'tools/package-release.py').read_text())

    def test_the_tools_and_gates_it_names_exist(self):
        mcp = (ROOT / 'src/mcp.rs').read_text()
        named = self.skill + self.worker
        for name in set(re.findall(r'`(drover_[a-z_]+)`', named)):
            self.assertIn(f'"{name}"', mcp, f'{name} is not an MCP tool')
        gates = re.search(r'"gate":\{"enum":\[([^\]]*)\]', mcp).group(1)
        for gate in ('review', 'fix', 'pass', 'pass_with_minors', 'blocked'):
            self.assertIn(f'"{gate}"', gates)
            self.assertIn(f'`{gate}`', named)

    def test_the_message_limits_it_states_are_the_hubs(self):
        size = re.search(r'DELIVERY_MAX_BYTES: usize = (\d+) \* 1024;', (ROOT / 'src/state.rs').read_text()).group(1)
        self.assertIn(f'under {size} KB', self.skill)
        daily = re.search(r'SENDER_DAILY_CAP: usize = (\d+);', (ROOT / 'src/messages.rs').read_text()).group(1)
        self.assertIn(f'limit of {daily} a day', (ROOT / 'docs/maps-and-documents.md').read_text())


if __name__ == '__main__':
    unittest.main()
