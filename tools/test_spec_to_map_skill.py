"""Structure checks for the spec-to-map agent skill.

Its templates are read by the map reader in src/planning.rs.
"""
import pathlib
import re
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
SKILL_DIR = ROOT / '.agents/skills/spec-to-map'
LINK = ROOT / '.claude/skills/spec-to-map'


class SpecToMapSkillTest(unittest.TestCase):
    def setUp(self):
        self.skill = (SKILL_DIR / 'SKILL.md').read_text()

    def test_only_the_owner_can_invoke_it(self):
        head = re.match(r'---\n(.*?)\n---\n', self.skill, re.S).group(1)
        self.assertIn('name: spec-to-map', head.splitlines())
        self.assertIn('disable-model-invocation: true', head.splitlines())
        self.assertIn('allow_implicit_invocation: false', (SKILL_DIR / 'agents/openai.yaml').read_text())

    def test_every_linked_file_ships_with_it(self):
        links = re.findall(r'\]\(([^)]+)\)', self.skill)
        self.assertTrue(links)
        for link in links:
            self.assertTrue((SKILL_DIR / link).is_file(), link)
        self.assertTrue(LINK.is_symlink())
        self.assertEqual(LINK.readlink(), pathlib.Path('../../.agents/skills/spec-to-map'))

    def test_release_archives_include_it(self):
        self.assertIn("'skills/spec-to-map'", (ROOT / 'tools/package-release.py').read_text())


if __name__ == '__main__':
    unittest.main()
