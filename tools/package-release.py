#!/usr/bin/env python3
"""Build an immutable local candidate from a Git revision; never publish it.

Run natively for each target. Archives retain the committed source, full
upstream notice files, dependency inventory and exact toolchain/build recipe.
"""
import argparse
import gzip
import hashlib
import io
import json
import os
import re
import shlex
import pathlib
import shutil
import subprocess
import tarfile
import tempfile


def run(*args, cwd=None, env=None):
    return subprocess.check_output(args, cwd=cwd, env=env, text=True).strip()


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def archive(source, path):
    # Fixed ownership/time/order make packaging deterministic for fixed bytes.
    with path.open('xb') as raw, gzip.GzipFile(fileobj=raw, mode='wb', mtime=0, filename='') as gz:
        with tarfile.open(fileobj=gz, mode='w') as tar:
            for item in sorted(source.rglob('*')):
                # Identity metadata (and the local path it records) never ships.
                if item.relative_to(source).parts[0] == '.git':
                    continue
                info = tar.gettarinfo(str(item), str(item.relative_to(source)))
                if info.islnk() or (info.issym() and not item.resolve().is_relative_to(source.resolve())):
                    raise RuntimeError('candidate link escapes its source tree')
                info.uid = info.gid = info.mtime = 0
                info.uname = info.gname = ''
                if item.is_file():
                    with item.open('rb') as stream:
                        tar.addfile(info, stream)
                else:
                    tar.addfile(info)


def pinned_environment(source):
    text = (source / 'rust-toolchain.toml').read_text()
    channels = re.findall(r'^channel\s*=\s*"([0-9]+\.[0-9]+\.[0-9]+)"\s*$', text, re.MULTILINE)
    if len(channels) != 1:
        raise RuntimeError('Source must pin one exact Rust release')
    pin = channels[0]
    env = dict(os.environ)
    for key in list(env):
        if key.startswith(('RUSTC', 'RUSTDOC', 'CARGO_BUILD_RUSTC', 'CARGO_TARGET_')) or key in (
                'RUSTFLAGS', 'CARGO_ENCODED_RUSTFLAGS', 'CARGO_BUILD_RUSTFLAGS', 'CARGO_TARGET_DIR'):
            env.pop(key)
    env['RUSTUP_TOOLCHAIN'] = pin
    env['RUSTC'] = run('rustup', 'which', '--toolchain', pin, 'rustc', env=env)
    env['RUSTDOC'] = run('rustup', 'which', '--toolchain', pin, 'rustdoc', env=env)
    # Empty environment overrides also disable wrappers from global Cargo config.
    env['RUSTC_WRAPPER'] = ''
    env['RUSTC_WORKSPACE_WRAPPER'] = ''
    return pin, env


def licenses(source, destination, target):
    pin, metadata_env = pinned_environment(source)
    with tempfile.TemporaryDirectory(prefix='drover-license-metadata-') as directory:
        metadata_env['CARGO_TARGET_DIR'] = directory
        metadata = json.loads(run('rustup', 'run', pin, 'cargo', 'metadata', '--format-version', '1', '--locked', '--offline', '--filter-platform', target, cwd=source, env=metadata_env))
    nodes = {n['id']: n for n in metadata['resolve']['nodes']}
    pending = [metadata['resolve']['root']]
    closure = set()
    while pending:
        ident = pending.pop()
        if ident in closure:
            continue
        closure.add(ident)
        pending.extend(d['pkg'] for d in nodes[ident]['deps']
                       if any(k['kind'] != 'dev' for k in d['dep_kinds']))
    inventory = []
    for package in sorted(metadata['packages'], key=lambda p: (p['name'], p['version'])):
        if package['id'] not in closure or package['source'] is None:
            continue
        crate = pathlib.Path(package['manifest_path']).parent
        folder = destination / (package['name'] + '-' + package['version'])
        texts = []
        for path in sorted(crate.rglob('*')):
            if path.is_file() and path.name.upper().startswith(('LICENSE', 'LICENCE', 'COPYING', 'COPYRIGHT', 'NOTICE')):
                relative = path.relative_to(crate)
                (folder / relative).parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(path, folder / relative)
                texts.append(str(relative))
        if package.get('license_file'):
            path = (crate / package['license_file']).resolve()
            if not path.is_relative_to(crate.resolve()):
                raise RuntimeError('license_file escapes crate')
            folder.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(path, folder / path.name)
            texts.append(path.name)
        if package['name'] == 'libsqlite3-sys':
            # SQLite's public-domain dedication lives in its bundled C source.
            text = (crate / 'sqlite3/sqlite3.c').read_text()
            start = text.index('/*\n** 2001 September 15')
            end = text.index('*/', start) + 2
            folder.mkdir(parents=True, exist_ok=True)
            (folder / 'SQLITE-PUBLIC-DOMAIN.txt').write_text(text[start:end] + '\n')
            texts.append('SQLITE-PUBLIC-DOMAIN.txt')
        if not texts:
            raise RuntimeError('No upstream license text found for ' + package['name'])
        inventory.append({'name': package['name'], 'version': package['version'],
                          'license': package['license'], 'source': package['source'],
                          'notice_files': sorted(set(texts))})
    destination.mkdir(parents=True, exist_ok=True)
    (destination / 'inventory.json').write_text(json.dumps(inventory, indent=2) + '\n')
    return len(inventory)


def record_identity(source, repo, revision):
    """Make the extracted tree a clean checkout of `revision`.

    The build script derives the build label from Git, so a bare archive would
    be labelled "source not recorded". Fetch only the commit object; the files
    stay exactly those of `git archive`. The reserved identity file is excluded
    so it does not make the tree look dirty.
    """
    # Ignore user and system Git configuration.
    env = dict(os.environ, GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM='1')

    def git(*args):
        subprocess.check_call(['git', *args], cwd=source, env=env, stdout=subprocess.DEVNULL)
    git('init', '-q')
    git('fetch', '-q', '--no-tags', '--depth', '1', str(repo), revision)
    git('reset', '-q', '--mixed', revision)
    with (source / '.git/info/exclude').open('a') as exclude:
        exclude.write('/release-source.json\n')
    if subprocess.check_output(['git', 'status', '--porcelain'], cwd=source, env=env, text=True).strip():
        raise RuntimeError('Extracted source differs from the committed revision')


def check_build_label(revision, label):
    if revision[:7] not in label or 'clean build' not in label:
        raise RuntimeError('Binary build label does not name the clean revision: ' + label)


def extract(tar, destination):
    # Compatible with Python 3.9+. Reject devices, owners, setuid bits and
    # traversal. Create safe internal symbolic links after all regular writes.
    total = 0
    links = []
    for member in tar:
        path = (destination / member.name).resolve()
        if not path.is_relative_to(destination.resolve()) or not (member.isfile() or member.isdir() or member.issym()):
            raise RuntimeError('Unsafe source archive entry')
        total += member.size
        if total > 128 * 1024 * 1024:
            raise RuntimeError('Source archive exceeds 128 MiB')
        if member.issym():
            target = pathlib.Path(member.linkname)
            if target.is_absolute() or not (path.parent / target).resolve().is_relative_to(destination.resolve()):
                raise RuntimeError('Source link escapes archive')
            path.parent.mkdir(parents=True, exist_ok=True)
            links.append((path, member.linkname))
        elif member.isdir():
            path.mkdir(parents=True, exist_ok=True)
        else:
            path.parent.mkdir(parents=True, exist_ok=True)
            with tar.extractfile(member) as source, path.open('xb') as output:
                shutil.copyfileobj(source, output)
            path.chmod(0o755 if member.mode & 0o111 else 0o644)
    for path, target in links:
        if not path.parent.resolve().is_relative_to(destination.resolve()):
            raise RuntimeError('Source link parent escapes archive')
        path.symlink_to(target)
    for path, _ in links:
        if not path.resolve().is_relative_to(destination.resolve()):
            raise RuntimeError("Resolved source link escapes archive")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--revision', default='HEAD')
    parser.add_argument('--out', required=True, type=pathlib.Path)
    parser.add_argument('--source-archive', type=pathlib.Path,
                        help='Build on another native host from a prepared source archive')
    parser.add_argument('--source-sha256', help='Required verified source archive digest')
    args = parser.parse_args()
    repo = pathlib.Path(__file__).resolve().parent.parent
    if args.source_archive:
        if not re.fullmatch('[0-9a-f]{40}', args.revision) or not args.source_sha256:
            raise RuntimeError('Imported source requires exact commit and verified SHA256')
        if sha(args.source_archive) != args.source_sha256:
            raise RuntimeError('Source archive digest mismatch')
        revision = args.revision
    else:
        revision = run('git', 'rev-parse', args.revision + '^{commit}', cwd=repo)
    args.out.mkdir(parents=True, exist_ok=False)
    with tempfile.TemporaryDirectory(prefix='drover-release-') as temp:
        source = pathlib.Path(temp) / 'source'
        source.mkdir()
        if args.source_archive:
            with tarfile.open(args.source_archive, 'r:gz') as tar:
                extract(tar, source)
        else:
            raw = subprocess.check_output(['git', 'archive', revision], cwd=repo)
            with tarfile.open(fileobj=io.BytesIO(raw)) as tar:
                extract(tar, source)
        identity_file = source / 'release-source.json'
        if args.source_archive:
            identity = json.loads(identity_file.read_text())
            if identity.get('revision') != revision or identity.get('format') != 1:
                raise RuntimeError('Source archive revision does not match requested commit')
        else:
            if identity_file.exists():
                raise RuntimeError('Reserved release-source.json is already present in Git tree')
            identity_file.write_text(json.dumps({'format': 1, 'revision': revision}, indent=2) + '\n')
        if not args.source_archive:
            record_identity(source, repo, revision)
        pin, build_env = pinned_environment(source)
        toolchain = run('rustup', 'run', pin, 'rustc', '--version', '--verbose', cwd=source, env=build_env)
        if 'release: ' + pin not in toolchain.splitlines():
            raise RuntimeError('Selected compiler does not match source pin')
        target = next(line.split(': ', 1)[1] for line in toolchain.splitlines() if line.startswith('host: '))
        # Never package current dirty files, scratch state or credentials.
        for required in ['Cargo.lock', 'rust-toolchain.toml', 'LICENSE', 'THIRD_PARTY_NOTICES.md']:
            if not (source / required).is_file():
                raise RuntimeError('Committed candidate missing ' + required)
        prefix = 'drover-' + revision
        src_archive = args.out / (prefix + '-source.tar.gz')
        if args.source_archive:
            shutil.copyfile(args.source_archive, src_archive)
        else:
            archive(source, src_archive)
        build_dir = pathlib.Path(temp) / 'target'
        cargo_home = pathlib.Path(os.environ.get('CARGO_HOME', pathlib.Path.home() / '.cargo')).resolve()
        rust_flags = [f'--remap-path-prefix={temp}=/drover/build',
                      f'--remap-path-prefix={source}=/drover/source',
                      f'--remap-path-prefix={cargo_home}=/drover/cargo']
        build_env['CARGO_ENCODED_RUSTFLAGS'] = '\x1f'.join(rust_flags)
        # The locked cc crate supports shell-aware *FLAGS parsing explicitly.
        # Quotes preserve spaces in source/cache paths as one compiler argument.
        build_env['CC_SHELL_ESCAPED_FLAGS'] = '1'
        c_flags = [f'-ffile-prefix-map={temp}=/drover/build',
                   f'-ffile-prefix-map={source}=/drover/source',
                   f'-ffile-prefix-map={cargo_home}=/drover/cargo']
        build_env['CFLAGS'] = ' '.join(shlex.quote(flag) for flag in c_flags)
        subprocess.check_call(['rustup', 'run', pin, 'cargo', 'build', '--release', '--locked', '--offline', '--target', target, '--target-dir', str(build_dir)], cwd=source, env=build_env)
        stage = pathlib.Path(temp) / 'package'
        stage.mkdir()
        shutil.copyfile(build_dir / target / 'release/drover', stage / 'drover')
        (stage / 'drover').chmod(0o755)
        build_label = run(str(stage / 'drover'), '--version').removeprefix('drover ')
        if not args.source_archive:
            check_build_label(revision, build_label)
        for name in ['LICENSE', 'README.md', 'THIRD_PARTY_NOTICES.md']:
            shutil.copyfile(source / name, stage / name)
        shutil.copytree(source / 'docs', stage / 'docs')
        shutil.copytree(source / '.agents/skills/build-commander', stage / 'skills/build-commander')
        shutil.copytree(source / '.agents/skills/spec-to-map', stage / 'skills/spec-to-map')
        count = licenses(source, stage / 'licenses', target)
        manifest = {'revision': revision, 'target': target, 'build_label': build_label, 'rustc': toolchain,
                    'build': 'rustup run ' + pin + ' cargo build --release --locked --offline --target ' + target + ' --target-dir <temporary>/target',
                    'path_remapping': 'source -> /drover/source; temporary build -> /drover/build; Cargo home -> /drover/cargo (Rust and C)',
                    'source_archive_sha256': sha(src_archive), 'binary_sha256': sha(stage / 'drover'),
                    'dependency_notice_count': count, 'owner_provenance_signoff': 'External owner sign-off required; not generated by packager'}
        (stage / 'manifest.json').write_text(json.dumps(manifest, indent=2) + '\n')
        binary_archive = args.out / (prefix + '-' + target + '.tar.gz')
        archive(stage, binary_archive)
        (args.out / 'manifest.json').write_text(json.dumps(manifest, indent=2) + '\n')
        (args.out / 'SHA256SUMS').write_text(''.join(sha(p) + '  ' + p.name + '\n' for p in [src_archive, binary_archive]))
    print(json.dumps(manifest, indent=2))


if __name__ == '__main__':
    main()
