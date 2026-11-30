#!/usr/bin/env python3
"""Exercise native migration in an isolated installation, including failed reloads."""
import argparse
from pathlib import Path
import shutil
import socket
import subprocess
import tempfile

from astra_tools.net import free_port, socks_connect
from astra_tools.platform import executable
from astra_tools.processes import process, StopPolicy, wait_port


def verify(binaries):
    with tempfile.TemporaryDirectory(prefix='astra-migration-') as temp, socket.socket() as target:
        root = Path(temp)
        core = root / executable('astra-core')
        converter = root / executable('astra-convert')
        shutil.copy2(binaries / core.name, core)
        profile = root / 'core.toml'
        routes = root / 'core.routing.toml'
        control = root / 'core.ctl'
        port = free_port()
        canonical = f'socks5_listen="127.0.0.1:{port}"\n'
        legacy = (canonical + '[tun]\nauto_interface=true # preserve on disk\n').encode()
        env = {'ASTRA_RUNTIME_DIR': str(root / 'runtime'), 'ASTRA_CONTROL_SOCKET': str(control)}

        def run(*args):
            return subprocess.run([core, *args], cwd=root, capture_output=True, timeout=30)

        def check(*args):
            result = run(*args)
            assert result.returncode == 0, result.stderr.decode(errors='replace')

        profile.write_bytes(canonical.encode())
        routes.write_text('default_action="direct"\n', encoding='utf-8')
        check('--check', profile)
        profile.write_bytes(legacy)
        missing = run('--check', profile)
        assert missing.returncode and b'astra-convert' in missing.stderr, missing.stderr
        assert profile.read_bytes() == legacy
        shutil.copy2(binaries / converter.name, converter)
        check('--check', profile)
        assert profile.read_bytes() == legacy

        target.bind(('127.0.0.1', 0))
        target.listen()

        def status():
            stream, reply = socks_connect(port, '127.0.0.1', target.getsockname()[1])
            stream.close()
            return reply

        with process([core, profile], root, 'core', cwd=root, env=env,
                     stop=StopPolicy(mode='control', command=(str(core), '--stop', str(control)))) as (child, log):
            wait_port(port, child, log)
            assert status() == 0
            routes.write_text('default_action="block"\ndirect_local=false\n', encoding='utf-8')
            invalid = legacy.replace(b'auto_interface=true', b'auto_interface="private-marker"')
            profile.write_bytes(invalid)
            rejected = run('--reload', control)
            assert rejected.returncode and b'astra-convert' in rejected.stderr, rejected.stderr
            assert b'private-marker' not in rejected.stderr
            assert profile.read_bytes() == invalid and status() == 0
            profile.write_bytes(legacy)
            check('--reload', control)
            assert status() == 2 and profile.read_bytes() == legacy


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--bin-dir', type=Path, required=True)
    verify(parser.parse_args().bin_dir.resolve())
    print('PASS standalone core, external migration, original bytes and failed reload retention')
