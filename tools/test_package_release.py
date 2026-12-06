"""Adversarial source archives at the release packaging boundary."""
import io
import importlib.util
import gzip
import hashlib
import json
import os
import subprocess
import sys
import pathlib
import tarfile
import tempfile
import unittest
spec = importlib.util.spec_from_file_location('package_release', pathlib.Path(__file__).with_name('package-release.py'))
release = importlib.util.module_from_spec(spec)
spec.loader.exec_module(release)


class SourceArchiveTests(unittest.TestCase):
    def test_internal_skill_link_round_trips_without_following_it(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            source = root / 'source'
            (source / '.agents/skill').mkdir(parents=True)
            (source / '.agents/skill/SKILL.md').write_text('Synthetic fixture')
            (source / '.claude').mkdir()
            (source / '.claude/skill').symlink_to('../.agents/skill')
            archive = root / 'source.tgz'
            release.archive(source, archive)
            restored = root / 'restored'
            restored.mkdir()
            with tarfile.open(archive) as tar:
                release.extract(tar, restored)
            self.assertTrue((restored / '.claude/skill').is_symlink())
            self.assertEqual((restored / '.claude/skill/SKILL.md').read_text(), 'Synthetic fixture')

    def test_source_pin_selects_real_compiler_despite_conflicting_environment(self):
        with tempfile.TemporaryDirectory() as directory:
            source = pathlib.Path(directory)
            (source / 'rust-toolchain.toml').write_text('[toolchain]\nchannel = "1.95.0"\n')
            original = dict(os.environ)
            try:
                os.environ.update({'RUSTUP_TOOLCHAIN': 'stable', 'RUSTC': '/nonexistent-rustc',
                                   'RUSTC_WRAPPER': '/nonexistent-wrapper', 'CARGO_BUILD_RUSTC': '/nonexistent-cargo-rustc'})
                pin, env = release.pinned_environment(source)
                version = release.run('rustup', 'run', pin, 'rustc', '--version', '--verbose', env=env)
                self.assertIn('release: 1.95.0', version.splitlines())
                self.assertTrue(pathlib.Path(env['RUSTC']).is_file())
                self.assertEqual(env['RUSTC_WRAPPER'], '')
                self.assertNotIn('CARGO_BUILD_RUSTC', env)
            finally:
                os.environ.clear()
                os.environ.update(original)

    def test_imported_source_digest_cannot_be_relabelled_as_another_revision(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            source = root / 'source'
            source.mkdir()
            (source / 'release-source.json').write_text(json.dumps({'format': 1, 'revision': 'a' * 40}))
            archive = root / 'source.tgz'
            release.archive(source, archive)
            digest = hashlib.sha256(archive.read_bytes()).hexdigest()
            result = subprocess.run([sys.executable, release.__file__, '--revision', 'b' * 40,
                                     '--source-archive', str(archive), '--source-sha256', digest,
                                     '--out', str(root / 'candidate')], capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn('Source archive revision does not match requested commit', result.stderr)
            self.assertFalse(list((root / 'candidate').glob('*.tar.gz')))

    def test_chained_links_cannot_escape_after_deferred_installation(self):
        for links in [
            [('escape', '/tmp')],
            [('escape', '../outside')],
            [('one/sub', '..'), ('two', 'one/sub/../..')],
        ]:
            with self.subTest(links=links), tempfile.TemporaryDirectory() as directory:
                raw = io.BytesIO()
                with tarfile.open(fileobj=raw, mode='w') as tar:
                    for name, target in links:
                        member = tarfile.TarInfo(name)
                        member.type = tarfile.SYMTYPE
                        member.linkname = target
                        tar.addfile(member)
                raw.seek(0)
                destination = pathlib.Path(directory) / 'source'
                destination.mkdir()
                with tarfile.open(fileobj=raw) as tar, self.assertRaises(RuntimeError):
                    release.extract(tar, destination)

    def test_extracted_source_records_the_commit_so_the_binary_carries_a_build_label(self):
        # Synthetic: a tiny repository stands in for the Drover checkout.
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            repo = root / 'repo'
            repo.mkdir()
            git = lambda *a, cwd=repo: subprocess.check_output(['git', *a], cwd=cwd, text=True).strip()
            git('init', '-q')
            (repo / 'a.txt').write_text('one')
            git('add', '.')
            git('-c', 'user.name=t', '-c', 'user.email=t@example.com', 'commit', '-qm', 'one')
            revision = git('rev-parse', 'HEAD')
            source = root / 'source'
            raw = subprocess.check_output(['git', 'archive', revision], cwd=repo)
            source.mkdir()
            with tarfile.open(fileobj=io.BytesIO(raw)) as tar:
                release.extract(tar, source)
            (source / 'release-source.json').write_text('{}')
            release.record_identity(source, repo, revision)
            self.assertEqual(git('rev-parse', 'HEAD', cwd=source), revision)
            self.assertEqual(git('status', '--porcelain', cwd=source), '')

    def make_repo(self, root):
        repo = root / 'repo'
        repo.mkdir()
        git = lambda *a, cwd=repo: subprocess.check_output(['git', *a], cwd=cwd, text=True).strip()
        git('init', '-q')
        (repo / 'a.txt').write_text('one')
        git('add', '.')
        git('-c', 'user.name=t', '-c', 'user.email=t@example.com', 'commit', '-qm', 'one')
        return repo, git('rev-parse', 'HEAD')

    def extract_with_identity(self, root, repo, revision, name):
        source = root / name
        source.mkdir()
        raw = subprocess.check_output(['git', 'archive', revision], cwd=repo)
        with tarfile.open(fileobj=io.BytesIO(raw)) as tar:
            release.extract(tar, source)
        release.record_identity(source, repo, revision)
        return source

    def test_source_archive_has_no_git_data_and_is_deterministic(self):
        # Synthetic repository.
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            repo, revision = self.make_repo(root)
            digests = []
            for name in ['one', 'two']:
                source = self.extract_with_identity(root, repo, revision, name)
                out = root / (name + '.tgz')
                release.archive(source, out)
                with tarfile.open(out) as tar:
                    self.assertEqual([n for n in tar.getnames() if n == '.git' or n.startswith('.git/')], [])
                self.assertNotIn(str(repo).encode(), gzip.decompress(out.read_bytes()))
                digests.append(hashlib.sha256(out.read_bytes()).hexdigest())
            self.assertEqual(digests[0], digests[1])

    def test_dirty_extracted_tree_is_refused_before_building(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            repo, revision = self.make_repo(root)
            source = root / 'source'
            source.mkdir()
            (source / 'a.txt').write_text('changed')
            with self.assertRaises(RuntimeError):
                release.record_identity(source, repo, revision)

    def test_build_label_must_name_the_clean_revision(self):
        revision = 'abcdef0123456789' * 2 + 'abcdef01'
        release.check_build_label(revision, 'v0.1.0 \u00b7 abcdef0 \u00b7 clean build')
        for label in ['v0.1.0 \u00b7 abcdef0 \u00b7 dirty build', 'v0.1.0 \u00b7 1234567 \u00b7 clean build',
                      'version unknown \u00b7 source not recorded']:
            with self.assertRaises(RuntimeError):
                release.check_build_label(revision, label)


if __name__ == '__main__':
    unittest.main()
