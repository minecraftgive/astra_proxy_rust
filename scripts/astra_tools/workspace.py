"""Workspace paths and native build environment shared by all command entrypoints."""
from dataclasses import dataclass
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess

ROOT = Path(__file__).resolve().parents[2]
# The workspace defines exactly these two Cargo profiles (see Cargo.toml).
CARGO_PROFILES = {'debug': 'dev', 'release': 'release'}


def cargo_profile(profile='release'):
    """Map a logical artifact profile (debug/release) to its Cargo profile (dev/release)."""
    try:
        return CARGO_PROFILES[profile]
    except KeyError:
        raise ValueError(f'Unsupported build profile: {profile}') from None


def reference_engine_dir(explicit=None, *, env=None):
    """Resolve one test-only engine cache without replacing another platform's files."""
    env = os.environ if env is None else env
    selected = explicit or env.get('ASTRA_TEST_ENGINES_DIR')
    return Path(selected or ROOT / '.test-tools' / ('windows-reference-bin' if os.name == 'nt' else 'bin')).resolve()


def reference_engine(name, directory=None):
    from .platform import executable
    if name not in ('xray', 'sing-box'):
        raise ValueError(f'Unknown reference engine: {name}')
    path = reference_engine_dir(directory) / executable(name)
    if not path.is_file():
        raise FileNotFoundError(f'Test engine missing: {path}; run scripts/install_test_servers.py --destination {path.parent}')
    with path.open('rb') as stream:
        magic = stream.read(4)
    if os.name == 'nt' and magic[:2] != b'MZ':
        raise RuntimeError(f'Test engine is not a Windows executable: {path} (magic {magic.hex()}); preserve it and install a Windows cache separately')
    return path


def _apply_windows_toolchain(instances, env, arch, *, from_fallback=False):
    """Select the highest-priority valid Visual Studio instance and import its build environment."""
    ordered = sorted(
        instances,
        key=lambda item: (not item.get('isPrerelease', False), tuple(map(int, item['installationVersion'].split('.')))),
        reverse=True,
    )
    for instance in ordered:
        installation = Path(instance['installationPath'])
        compilers = sorted((installation / 'VC/Tools/MSVC').glob(f'*/bin/Hostx64/{arch}/cl.exe'), reverse=True)
        setup = installation / 'Common7/Tools/VsDevCmd.bat'
        if not compilers or not setup.is_file():
            continue
        # The path comes from vswhere or Program Files, not a user command; reject cmd metacharacters.
        if any(c in str(setup) for c in '\r\n"&|<>^%'):
            raise ValueError(f'Unsupported Visual Studio installation path: {installation}')
        command = f'call "{setup}" -no_logo -arch={arch} -host_arch=x64 >nul && set'
        loaded = subprocess.run(f'"{env.get("COMSPEC", "cmd.exe")}" /d /s /c "{command}"',
                                env=env, capture_output=True, text=True, check=True)
        allowed = {'path', 'include', 'lib', 'libpath', 'vsinstalldir', 'vcinstalldir',
                   'vctoolsinstalldir', 'vctoolsversion', 'windowssdkdir', 'windowssdkversion',
                   'universalcrtsdkdir', 'ucrtversion', 'vscmd_arg_tgt_arch', 'vscmd_arg_host_arch'}
        for line in loaded.stdout.splitlines():
            key, separator, value = line.partition('=')
            if separator and key.lower() in allowed:
                for previous in list(env):
                    if previous.lower() == key.lower():
                        del env[previous]
                env['PATH' if key.lower() == 'path' else key] = value
        for key in ('CC', 'CXX'):
            if not env.get(key):
                env[key] = str(compilers[0])
        if from_fallback:
            env.setdefault('CMAKE_GENERATOR', 'Ninja' if shutil.which('ninja', path=env.get('PATH')) else 'NMake Makefiles')
        elif not env.get('CMAKE_GENERATOR') or env['CMAKE_GENERATOR'].startswith('Visual Studio'):
            major = int(instance['installationVersion'].split('.')[0])
            generator = {16: 'Visual Studio 16 2019', 17: 'Visual Studio 17 2022', 18: 'Visual Studio 18 2026'}.get(major)
            if generator:
                env.setdefault('CMAKE_GENERATOR', generator)
            env.setdefault('CMAKE_GENERATOR_INSTANCE', str(installation))
            # cmake-rs passes -G, which can bypass CMake's instance environment
            # default. This documented VS hint also selects the discovered
            # installation when the generator is explicit.
            env[f'VS{major}0COMNTOOLS'] = str(installation / 'Common7/Tools')
        return True
    return False


def _windows_vs_fallback_instances(env):
    """Scan Program Files directories for Visual Studio installs when vswhere yields no compiler."""
    version_map = {'2019': '16.0.0', '2022': '17.0.0', '16': '16.0.0', '17': '17.0.0', '18': '18.0.0'}
    instances = []
    for program_dir in _windows_program_dirs(env):
        vs_root = program_dir / 'Microsoft Visual Studio'
        if not vs_root.is_dir():
            continue
        for version_dir in vs_root.iterdir():
            if not version_dir.is_dir():
                continue
            ver = version_dir.name
            installation_version = version_map.get(ver) or (f'{ver}.0.0' if ver.isdigit() else None)
            if installation_version is None:
                continue
            for edition_dir in version_dir.iterdir():
                if not edition_dir.is_dir():
                    continue
                instances.append({
                    'installationVersion': installation_version,
                    'installationPath': str(edition_dir),
                    'isPrerelease': edition_dir.name.lower() in ('preview', 'insiders'),
                })
    return instances


def _windows_toolchain(env):
    """Select an installed compiler, preferring stable over prerelease and skipping removed instances."""
    installer = Path(env.get('ProgramFiles(x86)', 'C:/Program Files (x86)')) / 'Microsoft Visual Studio/Installer/vswhere.exe'
    arch = 'arm64' if platform.machine().lower() in ('arm64', 'aarch64') else 'x64'
    if installer.is_file():
        result = subprocess.run([str(installer), '-all', '-prerelease', '-products', '*', '-format', 'json'],
                                capture_output=True, text=True, check=True)
        if _apply_windows_toolchain(json.loads(result.stdout), env, arch):
            return
    if _apply_windows_toolchain(_windows_vs_fallback_instances(env), env, arch, from_fallback=True):
        return
    if not installer.is_file():
        return
    raise RuntimeError('No installed Visual Studio instance has a usable C++ compiler')


def _windows_program_dirs(env):
    """Return unique Windows Program Files directories from environment and active drives."""
    lower_env = {k.lower(): v for k, v in env.items()}
    dirs = []
    seen = set()

    def add(raw):
        if not raw:
            return
        path = Path(raw)
        key = str(path).replace('\\', '/').rstrip('/').lower()
        if key not in seen:
            seen.add(key)
            dirs.append(path)

    for var in ('programfiles', 'programw6432', 'programfiles(x86)'):
        add(lower_env.get(var))

    drives = []
    for raw in (
        ROOT.drive,
        Path(lower_env['cmake_generator_instance']).drive if lower_env.get('cmake_generator_instance') else '',
        Path(lower_env['vsinstalldir']).drive if lower_env.get('vsinstalldir') else '',
        'C:',
        'D:',
    ):
        if raw and raw.upper() not in {d.upper() for d in drives}:
            drives.append(raw)

    for drive in drives:
        add(f'{drive}/Program Files')
        add(f'{drive}/Program Files (x86)')
    return dirs


def build_environment():
    env = dict(os.environ)
    local = ROOT / '.build-tools/windows'
    if os.name == 'nt':
        _windows_toolchain(env)
        lower_env = {k.lower(): v for k, v in env.items()}
        program_dirs = None
        paths = [p.parent for p in local.glob('nasm-*/nasm.exe')]
        if not paths and not shutil.which('nasm', path=env.get('PATH')):
            program_dirs = _windows_program_dirs(env)
            nasm_candidates = [d / 'NASM' for d in program_dirs]
            if lower_env.get('localappdata'):
                nasm_candidates.append(Path(lower_env['localappdata']) / 'bin/NASM')
            for candidate in nasm_candidates:
                if (candidate / 'nasm.exe').is_file():
                    paths.append(candidate)
                    break
        paths += [local / 'python/bin']
        env['PATH'] = os.pathsep.join(map(str, paths)) + os.pathsep + env.get('PATH', '')
        if not lower_env.get('libclang_path'):
            if program_dirs is None:
                program_dirs = _windows_program_dirs(env)
            for candidate in (local / 'python/clang/native', *(d / 'LLVM/bin' for d in program_dirs)):
                if (candidate / 'libclang.dll').is_file():
                    env['LIBCLANG_PATH'] = str(candidate)
                    break
    else:
        _unix_toolchain(env)
    return env


def _unix_toolchain(env):
    """Use project-local build tools the same way the Windows build does."""
    tools = ROOT / '.build-tools'
    if not shutil.which('cmake', path=env.get('PATH')) and (tools / 'bin/cmake').is_file():
        env['PATH'] = str(tools / 'bin') + os.pathsep + env.get('PATH', '')
    if env.get('LIBCLANG_PATH'):
        return
    # `pip install --target .build-tools/unix/python libclang`, or libclang in the
    # .build-tools virtualenv; system LLVM is found by clang-sys itself.
    library = 'libclang.dylib' if platform.system() == 'Darwin' else 'libclang.so'
    candidates = [tools / 'unix/python/clang/native',
                  *sorted(tools.glob('lib/python3*/site-packages/clang/native'), reverse=True)]
    for candidate in candidates:
        if (candidate / library).is_file():
            env['LIBCLANG_PATH'] = str(candidate)
            break


def missing_c_compiler(env):
    """Unix counterpart of the Windows MSVC check: BoringSSL and bindgen need C/C++."""
    if os.name == 'nt':
        return None
    for variable, defaults in (('CC', ('cc', 'clang', 'gcc')), ('CXX', ('c++', 'clang++', 'g++'))):
        names = [env[variable].split()[0]] if env.get(variable, '').strip() else defaults
        if not any(shutil.which(name, path=env.get('PATH')) for name in names):
            return variable
    return None


def host_target(env):
    info = subprocess.check_output(['rustc', '-vV'], cwd=ROOT, env=env, text=True)
    return next(line[6:] for line in info.splitlines() if line.startswith('host: '))


@dataclass(frozen=True)
class BuildLayout:
    target_directory: Path
    target: str

    @classmethod
    def discover(cls, env):
        metadata = json.loads(subprocess.check_output(
            ['cargo', 'metadata', '--locked', '--no-deps', '--format-version', '1'],
            cwd=ROOT, env=env, text=True))
        return cls(Path(metadata['target_directory']), host_target(env)), metadata

    def binary_dir(self, profile='release'):
        cargo_profile(profile)
        return self.target_directory / self.target / profile


def binary_dir(env, debug):
    layout, metadata = BuildLayout.discover(env)
    return layout.binary_dir('debug' if debug else 'release'), metadata


def resolve_binary_dir(explicit=None, *, artifact_dir=None, profile='release', role=None, env=None):
    cargo_profile(profile)
    if artifact_dir is not None:
        from .artifacts import ArtifactIndex
        entries = ArtifactIndex.load(artifact_dir).select(profile=profile, role=role)
        if explicit is not None:
            return Path(explicit).resolve()
        paths = {Path(entry['binary_dir']).resolve() for entry in entries}
        if len(paths) != 1:
            raise ValueError('Artifact selection must identify one binary directory; choose --role and --debug')
        return paths.pop()
    if explicit is not None:
        return Path(explicit).resolve()
    layout, _ = BuildLayout.discover(env or build_environment())
    return layout.binary_dir(profile)
