"""Build profile and artifact integration tests without invoking Rust or native tools."""
import contextlib
import importlib.util
import io
import json
import os
from pathlib import Path
import sys
import tempfile
import tomllib
import unittest
from unittest.mock import Mock, patch

SCRIPTS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(SCRIPTS))
from astra_tools.artifacts import ArtifactIndex, COMPONENT_PACKAGES, ROLES, role_binaries, role_packages, stage, write_release_manifest
from astra_tools.package_checks import verify_manifest
from astra_tools.platform import executable
from astra_tools.workspace import BuildLayout, cargo_profile, resolve_binary_dir

def load_cli(name):
    """Load each command entrypoint as a test subject, never as a scenario dependency."""
    spec = importlib.util.spec_from_file_location(f'astra_{name}_cli', SCRIPTS / f'{name}.py')
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


build = load_cli('build')
astra = load_cli('astra')
test_cli = load_cli('test')


def artifact_fixture(root, *, profile='release', role='client'):
    bins = root / 'custom-target' / 'host' / profile
    bins.mkdir(parents=True, exist_ok=True)
    for binary in ROLES[role].binaries:
        (bins / executable(binary)).write_bytes(b'executable fixture')
    index = ArtifactIndex(root / 'run', 'host')
    archive = index.directory / 'fixture.tar.gz'
    archive.parent.mkdir(parents=True, exist_ok=True)
    archive.write_bytes(b'archive fixture')
    index.add(role=role, profile=profile, binary_dir=bins, staged=index.directory / profile / role, archive=archive)
    index.save()
    return index, bins.resolve()


class ProfileResolutionTests(unittest.TestCase):
    def test_only_dev_and_release_cargo_profiles_exist(self):
        layout = BuildLayout(Path('custom-target'), 'host')
        for profile, cargo in [('debug', 'dev'), ('release', 'release')]:
            with self.subTest(profile=profile):
                self.assertEqual(cargo_profile(profile), cargo)
                self.assertEqual(layout.binary_dir(profile), Path('custom-target/host') / profile)
        for profile in ('invalid', 'dev', 'release-fast', 'release-runtime', 'dev-runtime'):
            with self.subTest(profile=profile), self.assertRaises(ValueError):
                layout.binary_dir(profile)

    def test_workspace_build_profile_settings(self):
        manifest = tomllib.loads((SCRIPTS.parent / 'Cargo.toml').read_text(encoding='utf-8'))
        profiles = manifest['profile']
        self.assertEqual(set(profiles), {'dev', 'release'})
        # Both entry points share these settings, including those for dev build dependencies.
        self.assertEqual(profiles['dev'], {
            'opt-level': 0, 'debug': False, 'debug-assertions': True, 'overflow-checks': True,
            'lto': 'off', 'codegen-units': 256, 'incremental': True, 'panic': 'unwind',
            'build-override': {'opt-level': 0, 'debug': False, 'codegen-units': 256},
        })
        self.assertEqual(profiles['release'], {
            'opt-level': 3, 'debug': False, 'debug-assertions': False, 'overflow-checks': False,
            'lto': 'fat', 'codegen-units': 1, 'incremental': False, 'panic': 'unwind',
            'strip': 'symbols',
        })
        for path in SCRIPTS.parent.glob('crates/*/Cargo.toml'):
            with self.subTest(crate=path.parent.name):
                self.assertNotIn('profile', tomllib.loads(path.read_text(encoding='utf-8')))
        config = tomllib.loads((SCRIPTS.parent / '.cargo/config.toml').read_text(encoding='utf-8'))
        self.assertNotIn('profile', config)
        # build.incremental would override the release profile's incremental = false.
        self.assertNotIn('incremental', config.get('build', {}))

    def test_artifacts_resolve_without_cargo(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            index, bins = artifact_fixture(root)
            with patch.object(BuildLayout, 'discover', side_effect=AssertionError('must not run Cargo')):
                self.assertEqual(resolve_binary_dir(artifact_dir=index.directory), bins)
                explicit = root / 'explicit'
                self.assertEqual(resolve_binary_dir(explicit, artifact_dir=index.directory), explicit.resolve())
            self.assertEqual(index.entries[0]['cargo_profile'], 'release')
            self.assertNotIn('symbols_archive', index.entries[0])
            self.assertNotIn('symbols_archive_sha256', index.entries[0])
            self.assertFalse(hasattr(index, 'symbol_archives'))

    def test_artifacts_from_removed_profiles_rejected(self):
        with tempfile.TemporaryDirectory() as temporary:
            index, _ = artifact_fixture(Path(temporary))
            path = index.directory / 'artifacts.json'
            original = json.loads(path.read_text())
            for cargo in ('release-runtime', 'release-fast', 'dev', None):
                with self.subTest(cargo=cargo):
                    data = json.loads(json.dumps(original))
                    data['entries'][0]['cargo_profile'] = cargo
                    path.write_text(json.dumps(data))
                    with self.assertRaisesRegex(ValueError, 'removed Cargo profile'):
                        ArtifactIndex.load(index.directory)

    def test_manifest_records_derived_cargo_profile(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / 'payload.bin').write_bytes(b'x')
            versions = {pkg: '0.1.0' for pkg in role_packages(('server',))}
            manifest = write_release_manifest(root, '0.1.0', 'host', versions,
                                              role='server', profile='debug')
            self.assertEqual((manifest['profile'], manifest['cargo_profile']), ('debug', 'dev'))
            with self.assertRaises(ValueError):
                stage('server', root / 'bins', root / 'staged', target='host',
                      versions=versions, label='0.1.0', profile='invalid')
            self.assertFalse((root / 'staged').exists())


class BuildCommandTests(unittest.TestCase):
    def test_tui_roles_build_the_main_binary_without_a_silent_startup_helper(self):
        helper = 'astra-tui-startup'
        self.assertNotIn(helper, COMPONENT_PACKAGES)
        for target in ('x86_64-pc-windows-msvc', 'aarch64-pc-windows-msvc',
                       'x86_64-unknown-linux-gnu', 'aarch64-apple-darwin'):
            for role in ROLES:
                with self.subTest(target=target, role=role):
                    command = build.build_command((role,), target, 'release')
                    binaries = [command[i + 1] for i, item in enumerate(command) if item == '--bin']
                    self.assertNotIn(helper, binaries)
                    self.assertEqual('astra-tui' in binaries, role == 'client')
                    self.assertNotIn('astra-server-tui', binaries)
                    self.assertEqual('astra-service' in binaries, 'windows' in target and role == 'client')
                    packages = [command[i + 1] for i, item in enumerate(command) if item == '-p']
                    self.assertNotIn(helper, packages)

    def test_tui_artifacts_exclude_stale_helper_and_keep_platform_specific_components(self):
        obsolete = ('astra-tui-startup', 'astra-manager')
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            bins = root / 'bins'
            bins.mkdir()
            for binary in role_binaries(('client', 'server'), target='x86_64-pc-windows-msvc'):
                (bins / executable(binary)).write_bytes(b'executable fixture')
            # Old build outputs must not leak into new packages or manifests.
            for helper in obsolete:
                (bins / executable(helper)).write_bytes(b'obsolete binary fixture')
            versions = {name: '0.1.0' for name in role_packages(('client', 'server'), target='x86_64-pc-windows-msvc')}
            for target in ('x86_64-pc-windows-msvc', 'x86_64-unknown-linux-gnu', 'aarch64-apple-darwin'):
                index = ArtifactIndex(root / target, target)
                for role in ('client', 'server'):
                    with self.subTest(target=target, role=role):
                        staged = stage(role, bins, index.directory / role, target=target,
                                       versions=versions, label='0.1.0', profile='release')
                        manifest = verify_manifest(staged, role)
                        index.add(role=role, profile='release', binary_dir=bins, staged=staged)
                        for helper in obsolete:
                            self.assertFalse((staged / executable(helper)).exists())
                            self.assertNotIn(helper, manifest['components'])
                            self.assertNotIn(executable(helper), {entry['path'] for entry in manifest['files']})
                            self.assertNotIn(helper, index.entries[-1]['binaries'])
                        primary = 'astra-tui' if role == 'client' else 'astra-server-core'
                        self.assertTrue((staged / executable(primary)).is_file())
                        self.assertEqual(manifest['components'][primary], versions[primary])
                        self.assertIn(primary, index.entries[-1]['binaries'])
                        self.assertFalse((staged / executable('astra-server-tui')).exists())
                        self.assertNotIn('astra-server-tui', manifest['components'])
                        service = 'windows' in target and role == 'client'
                        self.assertEqual((staged / executable('astra-service')).is_file(), service)
                        self.assertEqual('astra-service' in manifest['components'], service)
                        self.assertEqual('astra-service' in index.entries[-1]['binaries'], service)

    def test_default_and_role_selection(self):
        args = build.argument_parser().parse_args([])
        self.assertEqual((args.profile, args.role), ('release', 'client'))
        for roles in [('client',), ('server',), build.BUILD_ROLES]:
            with self.subTest(roles=roles):
                command = build.build_command(roles, 'host', 'release', timings=True)
                binaries = [command[i + 1] for i, item in enumerate(command) if item == '--bin']
                self.assertEqual(set(binaries), {binary for role in roles for binary in ROLES[role].binaries})
                self.assertEqual(len(binaries), len(set(binaries)))
                self.assertNotIn('--bins', command)
                self.assertIn('--timings', command)
                self.assertEqual(command[command.index('--profile') + 1], 'release')

    def run_build(self, root, arguments, *, form_answers=None):
        layout = BuildLayout(root / 'custom-target', 'host')
        versions = [{'name': name, 'version': '0.1.0'} for name in role_packages(build.BUILD_ROLES)]
        calls = []

        def run(command, **kwargs):
            if command[0] == 'cargo':
                selected = command[command.index('--profile') + 1]
                bins = layout.target_directory / layout.target / ('debug' if selected == 'dev' else selected)
                bins.mkdir(parents=True, exist_ok=True)
                names = [command[i + 1] for i, item in enumerate(command) if item == '--bin']
                for name in names:
                    (bins / executable(name)).write_bytes(b'executable fixture')
                if '--timings' in command:
                    report = layout.target_directory / 'cargo-timings' / 'cargo-timing.html'
                    report.parent.mkdir(exist_ok=True)
                    report.write_text('<html>timing fixture</html>')
                calls.append(command)
            return Mock(returncode=0, stdout='revision\n')

        interaction = '--non-interactive' if form_answers is None else '--interactive'
        argv = ['build.py', interaction, '--output-dir', str(root / 'dist'), *arguments]
        with patch.object(sys, 'argv', argv), patch.object(build, 'ROOT', root), \
             patch('builtins.input', side_effect=form_answers or AssertionError('must not prompt')), \
             patch.object(build, 'build_environment', return_value={'PATH': os.environ.get('PATH', '')}), \
             patch.object(build.BuildLayout, 'discover', return_value=(layout, {'packages': versions})), \
             patch.object(build.shutil, 'which', return_value='tool'), \
             patch.object(build.subprocess, 'run', side_effect=run), \
             contextlib.redirect_stdout(io.StringIO()):
            build.main()
        runs = list((root / 'dist').glob('*/artifacts.json'))
        self.assertEqual(len(runs), 1)
        return calls, ArtifactIndex.load(runs[0])

    def test_default_build_only_emits_release_with_metadata(self):
        with tempfile.TemporaryDirectory() as temporary:
            calls, index = self.run_build(Path(temporary), [])
            self.assertEqual(len(calls), 1)
            self.assertEqual(calls[0][calls[0].index('--profile') + 1], 'release')
            entry, = index.entries
            self.assertEqual(entry['role'], 'client')
            self.assertEqual((entry['profile'], entry['cargo_profile']), ('release', 'release'))
            self.assertNotIn('symbols_archive', entry)
            self.assertNotIn('symbols_archive_sha256', entry)
            self.assertFalse((index.directory / 'release/symbols').exists())
            self.assertNotIn('mode', entry)
            manifest = json.loads((index.directory / entry['staged'] / 'manifest.json').read_text())
            self.assertEqual(manifest['cargo_profile'], 'release')
            self.assertNotIn('mode', manifest)

    def test_manager_is_built_and_staged_without_host_alias(self):
        with tempfile.TemporaryDirectory() as temporary:
            calls, index = self.run_build(Path(temporary), ['--role', 'all', '--profile', 'both'])
            for command in calls:
                binaries = [command[i + 1] for i, value in enumerate(command) if value == '--bin']
                self.assertNotIn('astra-manager', binaries)
                self.assertIn('astra-tui', binaries)
                self.assertNotIn('astra-server-tui', binaries)
                self.assertEqual(set(binaries), set(role_binaries(build.BUILD_ROLES, target='host')))
            for entry in index.entries:
                if entry['role'] not in ('client', 'server'):
                    continue
                bins = Path(entry['binary_dir'])
                self.assertFalse((bins / executable('astra-manager')).exists())
                staged = index.directory / entry['staged']
                self.assertFalse((staged / executable('astra-manager')).exists())
                primary = 'astra-tui' if entry['role'] == 'client' else 'astra-server-core'
                primary_bin = bins / executable(primary)
                self.assertTrue(primary_bin.is_file())
                self.assertEqual((staged / primary_bin.name).read_bytes(), primary_bin.read_bytes())
                manifest = json.loads((staged / 'manifest.json').read_text())
                self.assertNotIn('astra-manager', manifest['components'])
                self.assertNotIn('astra-server-tui', manifest['components'])
                self.assertIn(primary, manifest['components'])
                expected_binaries = set(role_binaries((entry['role'],), target=manifest['target']))
                self.assertTrue({executable(name) for name in expected_binaries} <= {p.name for p in bins.iterdir()})
                self.assertEqual(set(manifest['components']), expected_binaries)
                self.assertNotIn('symbols_archive', entry)
                self.assertNotIn('symbols_archive_sha256', entry)
                self.assertFalse((index.directory / entry['profile'] / 'symbols').exists())

    def test_both_profiles_copy_each_timing_report(self):
        with tempfile.TemporaryDirectory() as temporary:
            calls, index = self.run_build(Path(temporary), ['--profile', 'both', '--role', 'server', '--timings'])
            self.assertEqual([c[c.index('--profile') + 1] for c in calls], ['dev', 'release'])
            self.assertEqual([entry['profile'] for entry in index.entries], ['debug', 'release'])
            for selected in ('dev', 'release'):
                self.assertTrue((index.directory / f'cargo-timing-{selected}.html').is_file())

    def test_debug_alias_overrides_release_selection(self):
        with tempfile.TemporaryDirectory() as temporary:
            for extra in (['--debug'], ['--profile', 'release', '--debug']):
                with self.subTest(extra=extra):
                    calls, _ = self.run_build(Path(temporary) / ('a' if len(extra) == 1 else 'b'), extra)
                    self.assertEqual(calls[0][calls[0].index('--profile') + 1], 'dev')

    def test_form_choices_drive_build_profiles_and_artifacts(self):
        with tempfile.TemporaryDirectory() as temporary:
            calls, index = self.run_build(Path(temporary), [], form_answers=[
                '1', 'both', '2', 'server', '3', 'yes', 'b'])
            self.assertEqual([c[c.index('--profile') + 1] for c in calls], ['dev', 'release'])
            self.assertEqual([(e['role'], e['profile']) for e in index.entries],
                             [('server', 'debug'), ('server', 'release')])
            self.assertTrue(all(e['archive'] is not None for e in index.entries))

    def test_unavailable_roles_are_rejected_before_creating_artifacts(self):
        with tempfile.TemporaryDirectory() as temporary, contextlib.redirect_stderr(io.StringIO()):
            root = Path(temporary)
            for role in ('controller', 'web'):
                with self.subTest(role=role):
                    with self.assertRaises(SystemExit) as error:
                        self.run_build(root, ['--role', role])
                    self.assertEqual(error.exception.code, 2)
            self.assertFalse((root / 'dist').exists())
            self.assertFalse((root / 'custom-target').exists())


class ConsumerCommandTests(unittest.TestCase):
    def test_test_cli_infers_profile_and_update_binary_directory(self):
        with tempfile.TemporaryDirectory() as temporary:
            index, bins = artifact_fixture(Path(temporary))
            argv = ['test.py', 'check', 'unit', '--artifact-dir', str(index.directory)]
            with patch.object(sys, 'argv', argv), patch.object(test_cli, 'build_environment', return_value={}), \
                 patch.object(test_cli, 'host_target', return_value='host'), \
                 patch.object(test_cli, 'run_steps', return_value=[]) as runner, \
                 contextlib.redirect_stdout(io.StringIO()):
                test_cli.main()
            steps = runner.call_args.args[0]
            commands = [s.command for s in steps if s.command[0] == 'cargo']
            self.assertEqual(len(commands), 2)
            for command in commands:
                self.assertEqual(command[command.index('--profile') + 1], 'release')
            self.assertEqual(runner.call_args.kwargs['env']['ASTRA_UPDATE_TEST_BIN'], str(bins))

    def test_test_cli_selects_dev_or_release(self):
        for extra, expected in [([], 'release'), (['--debug'], 'dev')]:
            with self.subTest(extra=extra), patch.object(sys, 'argv', ['test.py', 'check', *extra]), \
                 patch.object(test_cli, 'build_environment', return_value={}), \
                 patch.object(test_cli, 'host_target', return_value='host'), \
                 patch.object(test_cli, 'run_steps', return_value=[]) as runner, \
                 contextlib.redirect_stdout(io.StringIO()):
                test_cli.main()
                command = runner.call_args.args[0][0].command
                self.assertEqual(command[command.index('--profile') + 1], expected)

    def test_mode_option_was_removed_from_consumers(self):
        for module, name in [(test_cli, 'test.py'), (astra, 'astra.py')]:
            with self.subTest(command=name), patch.object(sys, 'argv', [name, '--mode', 'fast']), \
                 contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as error:
                module.main()
            self.assertEqual(error.exception.code, 2)

    def test_launcher_uses_index_path(self):
        with tempfile.TemporaryDirectory() as temporary:
            index, bins = artifact_fixture(Path(temporary))
            argv = ['astra.py', '--check', '--artifact-dir', str(index.directory)]
            with patch.object(sys, 'argv', argv), \
                 patch.object(astra.subprocess, 'run') as validate:
                astra.main()
            self.assertEqual(validate.call_args.args[0][0], str(bins / executable('astra-core')))
            self.assertEqual(validate.call_args.args[0][1], '--check')


if __name__ == '__main__':
    unittest.main()
