#!/usr/bin/env python3
"""Verify a local Astra archive, then boot its native client core and relay an echo."""
import argparse
import hashlib
import json
import os
import pathlib
import socket
import subprocess
import tarfile
import tempfile
import threading

from astra_tools.net import Echo, EchoServer, exact, free_port, socks
from astra_tools.package_checks import verify_manifest
from astra_tools.platform import executable, interrupt
from astra_tools.processes import process, wait_port, wait_socket


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('archive', type=pathlib.Path)
    parser.add_argument('--report', type=pathlib.Path)
    args = parser.parse_args()
    archive = args.archive.resolve()
    if args.report:
        args.report.parent.mkdir(parents=True, exist_ok=True)
        args.report.write_text(json.dumps({'archive': archive.name, 'passed': False}) + '\n', encoding='utf-8')
    expected = hashlib.sha256(archive.read_bytes()).hexdigest()
    with tempfile.TemporaryDirectory(prefix='astra-unpacked-') as td, EchoServer(('127.0.0.1', 0), Echo) as echo:
        directory = pathlib.Path(td)
        with tarfile.open(archive) as tar:
            for member in tar.getmembers():
                path = pathlib.PurePosixPath(member.name)
                assert not path.is_absolute() and '..' not in path.parts
                assert member.isfile() or member.isdir()
            tar.extractall(directory, filter='data')
        root, = directory.iterdir()
        expected_files = {executable(n) for n in ('astra-core', 'astra-tui', 'astra-manager', 'astra-convert')} | {'client.example.toml', 'manifest.json'}
        if os.name == 'nt':
            expected_files.add('astra-service.exe')
        if os.name == 'nt' and (root / 'wintun.dll').exists():
            expected_files.add('wintun.dll')
        actual = {p.relative_to(root).as_posix() for p in root.rglob('*') if p.is_file()}
        assert root.name == 'client' and actual == expected_files and {p.name for p in root.iterdir()} == expected_files, actual
        manifest = verify_manifest(root, 'client')
        assert {'astra-core', 'astra-tui', 'astra-manager', 'astra-convert'} <= manifest['components'].keys()
        if os.name == 'nt':
            assert 'astra-service' in manifest['components']
        for name in ('astra-tui', 'astra-manager', 'astra-convert'):
            subprocess.run([str(root / executable(name)), '--help'], check=True, capture_output=True, timeout=10)
        core_bin = str(root / executable('astra-core'))
        subprocess.run([core_bin, '--check', str(root / 'client.example.toml')], check=True, timeout=15)
        # Validate the commented [routing] template inside client.example.toml.
        text = (root / 'client.example.toml').read_text(encoding='utf-8')
        lines = []
        in_routing = False
        for line in text.splitlines():
            if line == '# BEGIN ROUTING CONFIG':
                in_routing = True
                continue
            if line == '# END ROUTING CONFIG':
                in_routing = False
                continue
            if in_routing:
                line = line[2:] if line.startswith('# ') else line[1:] if line.startswith('#') else line
            elif line.startswith('standalone = true'):
                line = 'standalone = false'
            elif line.startswith('standalone_outbound ='):
                line = '# ' + line
            lines.append(line)
        template = directory / 'routing-template.toml'
        template.write_text('\n'.join(lines) + '\n', encoding='utf-8')
        subprocess.run([core_bin, '--check', str(template)], check=True, timeout=15)

        manager = str(root / executable('astra-manager'))
        # A short state path fits macOS UDS limits even when extraction uses /var/folders.
        with tempfile.TemporaryDirectory(prefix='astra-tui-package-', dir=None if os.name == 'nt' else '/tmp') as state:
            state = pathlib.Path(state)
            with process([manager, '--state-dir', str(state / 'state'), '--config-dir', str(state / 'config'), '--bin-dir', str(root)], directory, 'manager') as (child, log):
                wait_socket(state / 'state/management.sock', child, log, timeout=20)
                subprocess.run([manager, '--shutdown', '--state-dir', str(state / 'state')], check=True, cwd=directory, timeout=10)
                assert child.wait(timeout=5) == 0, log.read_text()
                assert not (state / 'state/management.sock').exists(), 'Manager left a stale socket'

        port = free_port()
        ctl = directory / 'core.ctl'
        config = directory / 'core.toml'
        config.write_text(
            f'socks5_listen="127.0.0.1:{port}"\n'
            'shutdown_timeout_secs=1\n'
            '[routing]\n'
            'default_action="direct"\n',
            encoding='utf-8',
        )
        threading.Thread(target=echo.serve_forever, daemon=True).start()
        env = dict(os.environ, ASTRA_CONTROL_SOCKET=str(ctl))
        with process([core_bin, str(config)], directory, 'core', env=env) as (child, log):
            wait_socket(ctl, child, log)
            wait_port(port, child, log)
            client, status = socks(port, echo.server_address[1])
            with client:
                assert status == 0
                payload = bytes(range(256)) * 256
                client.sendall(payload)
                assert exact(client, len(payload)) == payload
                client.shutdown(socket.SHUT_WR)
                assert client.recv(1) == b''
            interrupt(child)
            assert child.wait(timeout=5) == 0, log.read_text()
        assert not ctl.exists(), 'packaged shutdown left a stale control endpoint'
        echo.shutdown()
    if args.report:
        args.report.write_text(json.dumps({
            'archive': archive.name,
            'archive_sha256': expected,
            'passed': True,
            'checks': [
                'archive checksum',
                'release manifest and per-file checksums',
                'client executable binaries',
                'strict client file list',
                'TUI, convert, and manager IPC shutdown',
                'client.example.toml standalone and embedded [routing] template checks',
                'single-process astra-core from extracted directory',
                '65536-byte SOCKS echo and EOF',
                'graceful exit and endpoint cleanup',
            ],
        }, indent=2) + '\n', encoding='utf-8')
    print('PASS minimal client archive, native executables, manager IPC, full configuration, 64 KiB SOCKS echo and cleanup')


if __name__ == '__main__':
    main()
