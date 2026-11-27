#!/usr/bin/env python3
"""Run Astra core."""
import argparse
import os
import pathlib
import signal
import subprocess
import tempfile
import time
from astra_tools.platform import executable, process_flags
from astra_tools.launcher import stop_children, finish_state
from astra_tools.workspace import cargo_profile, resolve_binary_dir

ROOT = pathlib.Path(__file__).resolve().parents[1]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--config', '--proxy', dest='config', type=pathlib.Path,
                        default=ROOT / 'configs/client.example.toml',
                        help='path to Astra core TOML configuration')
    parser.add_argument('--debug', action='store_true')
    parser.add_argument('--bin-dir', type=pathlib.Path, help='directory containing Astra executables')
    parser.add_argument('--check', action='store_true')
    parser.add_argument('--artifact-dir', type=pathlib.Path, help='build run containing artifacts.json')
    args = parser.parse_args()
    profile = 'debug' if args.debug else 'release'
    try:
        binary_dir = resolve_binary_dir(args.bin_dir, artifact_dir=args.artifact_dir,
                                        profile=profile, role='client')
    except (ValueError, OSError) as error:
        parser.error(str(error))
    build_hint = 'Build first: cargo build --profile ' + cargo_profile(profile)
    env = dict(os.environ)
    core_command = [str(binary_dir / executable('astra-core')), str(args.config.resolve())]
    if not pathlib.Path(core_command[0]).is_file():
        raise SystemExit(build_hint)
    subprocess.run([core_command[0], '--check', core_command[1]], check=True, cwd=ROOT, env=env)
    if args.check:
        return
    stopping = False

    def stop(_signum, _frame):
        nonlocal stopping
        stopping = True

    signal.signal(signal.SIGINT, stop)
    signal.signal(signal.SIGTERM, stop)
    if os.name == 'nt':
        signal.signal(signal.SIGBREAK, stop)
    children = []
    controls = []
    commands = [core_command]
    status = 0
    state_root = None
    if os.name == 'nt':
        state_root = pathlib.Path(os.environ.get('LOCALAPPDATA') or os.environ['USERPROFILE']) / '.astra/launchers'
        state_root.mkdir(parents=True, exist_ok=True)
    state = pathlib.Path(tempfile.mkdtemp(prefix='astra-launch-', dir=state_root))
    try:
        child_env = dict(env)
        control = state / '0.ctl'
        if os.name == 'nt':
            child_env['ASTRA_CONTROL_SOCKET'] = str(control)
        children.append(subprocess.Popen(core_command, cwd=ROOT, env=child_env, **process_flags()))
        controls.append(control)
        while not stopping:
            result = children[0].poll()
            if result is not None:
                status = result or 1
                stopping = True
                break
            time.sleep(.1)
    finally:
        errors = stop_children(children, commands, controls)
        for error in errors:
            print(error)
        retained = finish_state(state)
        if retained:
            print(retained)
        if errors:
            status = status or 1
    raise SystemExit(status)


if __name__ == '__main__':
    main()
