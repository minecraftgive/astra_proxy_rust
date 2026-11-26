#!/usr/bin/env python3
"""Local Agent management lifecycle, IPC status/shutdown, and role package validation.

All listeners and traffic are loopback. No system proxy, TUN or elevation is used.
--artifact-dir validates and exercises the extracted client and server packages.
"""
import argparse
import contextlib
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import tomllib

from astra_tools.artifacts import ArtifactIndex, ROLES, role_binaries, sha256
from astra_tools.net import Echo, EchoServer, exact, free_port, socks_connect
from astra_tools.package_checks import verify_manifest
from astra_tools.platform import executable
from astra_tools.processes import StopPolicy, process, wait_port, wait_socket
from astra_tools.workspace import ROOT, resolve_binary_dir


def quoted(value):
    return json.dumps(str(value).replace('\\', '/'))


def write_config(path, text):
    path.write_text(text, encoding='utf-8')
    return path


def manager_toml(directory, bins, *, agent_id, agent_name, endpoint):
    return (
        '[storage]\n'
        f'state_dir={quoted(directory / "state")}\n'
        f'config_dir={quoted(directory / "config")}\n'
        f'bin_dir={quoted(bins)}\n'
        f'runtime_dir={quoted(directory / "runtime")}\n\n'
        '[agent]\n'
        f'id={json.dumps(agent_id)}\n'
        f'name={json.dumps(agent_name)}\n\n'
        '[local_ipc]\n'
        f'endpoint={quoted(endpoint)}\n'
    )


def resolve_role_binaries(args, work):
    if args.artifact_dir:
        index = ArtifactIndex.load(args.artifact_dir)
        archives = dict(index.archives(profile=args.profile))
        assert set(archives) == set(ROLES), f'Management package gate requires all roles ({sorted(ROLES)})'
        result = {}
        for role, archive in archives.items():
            destination = work / 'packages' / role
            destination.mkdir(parents=True)
            with tarfile.open(archive, 'r:gz') as source:
                source.extractall(destination, filter='data')
            roots = [p for p in destination.iterdir() if p.is_dir()]
            assert len(roots) == 1 and len(list(destination.iterdir())) == 1
            manifest = verify_manifest(roots[0], role)
            expected = {executable(name) for name in role_binaries((role,), target=index.target)}
            actual = {entry['path'] for entry in manifest['files']}
            assert expected <= actual, f'{role} is missing a role executable'
            result[role] = roots[0]
        return result, archives
    bins = resolve_binary_dir(args.bin_dir, profile=args.profile)
    return {role: bins for role in ROLES}, {}


def verify_manager_lifecycle(manager, directory, bin_dir, agent_id, passed):
    directory.mkdir(parents=True, exist_ok=True)
    endpoint = directory / 'state/management.sock'
    config = write_config(
        directory / 'management.toml',
        manager_toml(directory, bin_dir, agent_id=agent_id, agent_name=f'Local {agent_id}', endpoint=endpoint),
    )
    stop = StopPolicy(mode='control', timeout=20, command=(str(manager), '--config', str(config), '--shutdown'))

    def query_status():
        result = subprocess.run([str(manager), '--config', str(config), '--status'],
                                check=True, capture_output=True, text=True, timeout=15)
        payload = json.loads(result.stdout)
        assert payload['type'] == 'agents', payload
        agents = payload['data']
        assert len(agents) == 1 and agents[0]['id'] == agent_id and agents[0]['online'] is True, payload
        assert agents[0]['boot_id'] and agents[0]['last_seen_ms'].isdigit(), payload
        return agents[0]

    with process([str(manager), '--config', str(config)], directory, f'manager-{agent_id}', stop=stop) as (child, log):
        wait_socket(endpoint, child, log, timeout=20)
        first = query_status()
        # Existing management endpoints must never be silently replaced.
        contender_dir = directory / 'contender'
        contender_dir.mkdir()
        contender_cfg = write_config(
            contender_dir / 'management.toml',
            manager_toml(contender_dir, bin_dir, agent_id=f'{agent_id}-contender',
                         agent_name='Contender', endpoint=endpoint),
        )
        contender = subprocess.run([str(manager), '--config', str(contender_cfg)],
                                   capture_output=True, text=True, timeout=15)
        assert contender.returncode != 0, 'duplicate management endpoint unexpectedly started'
        assert child.poll() is None, 'contender disturbed active manager'
        query_status()
        subprocess.run([str(manager), '--config', str(config), '--shutdown'], check=True, capture_output=True, timeout=15)
        assert child.wait(timeout=15) == 0, log.read_text(encoding='utf-8')
    assert not endpoint.exists(), 'manager left stale management endpoint'
    instances_path = directory / 'state/instances.toml'
    assert instances_path.is_file(), 'manager did not persist state/instances.toml'
    persisted = tomllib.loads(instances_path.read_text(encoding='utf-8'))
    assert isinstance(persisted, dict), persisted
    persisted_instances = persisted.get('instances', [])
    assert isinstance(persisted_instances, list) and persisted_instances == [], persisted

    # Restart against the persisted state/instances.toml registry and verify a fresh boot_id.
    with process([str(manager), '--config', str(config)], directory, f'manager-{agent_id}-restart', stop=stop) as (child, log):
        wait_socket(endpoint, child, log, timeout=20)
        second = query_status()
        assert second['boot_id'] != first['boot_id'], 'manager restart kept identical boot_id'
        subprocess.run([str(manager), '--config', str(config), '--shutdown'], check=True, capture_output=True, timeout=15)
        assert child.wait(timeout=15) == 0, log.read_text(encoding='utf-8')
    assert not endpoint.exists(), 'restarted manager left stale management endpoint'
    assert instances_path.is_file(), 'restarted manager lost state/instances.toml'
    restarted = tomllib.loads(instances_path.read_text(encoding='utf-8'))
    assert isinstance(restarted, dict) and restarted.get('instances', []) == persisted_instances, restarted
    passed(f'{agent_id}: local management startup, --status, endpoint guard, --shutdown, persisted restart')


def verify_client_core(bin_dir, directory, destination, passed):
    directory.mkdir(parents=True, exist_ok=True)
    core_bin = bin_dir / executable('astra-core')
    control = directory / 'core.sock'
    port = free_port()
    invalid = write_config(directory / 'missing-routing.toml', f'socks5_listen="127.0.0.1:{port}"\n')
    assert subprocess.run([str(core_bin), '--check', str(invalid)], capture_output=True, timeout=15).returncode != 0

    def write_pair(default_action):
        core_cfg = write_config(
            directory / 'core.toml',
            f'socks5_listen="127.0.0.1:{port}"\n'
            'shutdown_timeout_secs=1\n'
            'decision_cache_ttl_secs=0\n',
        )
        write_config(
            directory / 'core.routing.toml',
            'direct_local=false\n'
            f'default_action="{default_action}"\n'
            '[[rules]]\n'
            'kind="domain_exact"\n'
            'value="blocked.test"\n'
            'action="block"\n',
        )
        return core_cfg

    config = write_pair('direct')
    subprocess.run([str(core_bin), '--check', str(config)], check=True, capture_output=True, timeout=15)
    env = dict(os.environ, ASTRA_CONTROL_SOCKET=str(control))
    stop = StopPolicy(mode='control', timeout=15, command=(str(core_bin), '--stop', str(control)))
    with process([str(core_bin), str(config)], directory, 'client-core', env=env, stop=stop) as (child, log):
        wait_socket(control, child, log, timeout=20)
        wait_port(port, child, log)
        conn, status = socks_connect(port, '127.0.0.1', destination)
        with conn:
            assert status == 0, f'SOCKS connection rejected: {status}'
            payload = b'astra-local-management-core-echo'
            conn.sendall(payload)
            assert exact(conn, len(payload)) == payload
        blocked, status = socks_connect(port, 'blocked.test', 443)
        blocked.close()
        assert status == 2, f'expected block status 2, got {status}'
        write_pair('block')
        subprocess.run([str(core_bin), '--reload', str(control)], check=True, capture_output=True, timeout=15)
        denied, status = socks_connect(port, '127.0.0.1', destination)
        denied.close()
        assert status == 2, f'reload did not enforce block rule: {status}'
        subprocess.run([str(core_bin), '--stop', str(control)], check=True, capture_output=True, timeout=15)
        assert child.wait(timeout=15) == 0, log.read_text(encoding='utf-8')
    assert not control.exists(), 'astra-core left stale control endpoint'
    passed('client core: --check, companion core.routing.toml echo/block, --reload, clean --stop')


def verify_server_core(bin_dir, directory, destination, passed):
    directory.mkdir(parents=True, exist_ok=True)
    server_bin = bin_dir / executable('astra-server-core')
    control = directory / 'server.sock'
    port = free_port()
    password = 'local-test-password'
    config = write_config(
        directory / 'server.toml',
        'allow_private_targets=true\n'
        'shutdown_timeout_secs=0\n'
        '[[listeners]]\n'
        'tag="test"\n'
        'protocol="socks5"\n'
        f'listen="127.0.0.1:{port}"\n'
        '[[listeners.users]]\n'
        'name="test"\n'
        f'password="{password}"\n',
    )
    subprocess.run([str(server_bin), '--config', str(config), '--check'], check=True, capture_output=True, timeout=15)
    stop = StopPolicy(mode='control', timeout=15, command=(str(server_bin), '--control', str(control), '--stop'))
    with process([str(server_bin), '--config', str(config), '--control', str(control)], directory, 'server-core', stop=stop) as (child, log):
        wait_socket(control, child, log, timeout=20)
        wait_port(port, child, log)
        deadline = time.monotonic() + 10
        while subprocess.run([str(server_bin), '--control', str(control), '--status'],
                             capture_output=True, timeout=10).returncode != 0:
            assert child.poll() is None and time.monotonic() < deadline, log.read_text(encoding='utf-8')
            time.sleep(.05)
        conn, status = socks_connect(port, '127.0.0.1', destination, username='test', password=password)
        with conn:
            assert status == 0, f'server SOCKS connection rejected: {status}'
            payload = b'astra-local-management-server-echo'
            conn.sendall(payload)
            assert exact(conn, len(payload)) == payload
        subprocess.run([str(server_bin), '--control', str(control), '--stop'], check=True, capture_output=True, timeout=15)
        assert child.wait(timeout=15) == 0, log.read_text(encoding='utf-8')
    assert not control.exists(), 'astra-server-core left stale control endpoint'
    passed('server core: --check, --status, authenticated SOCKS echo, clean --stop')


def run(args, work, report):
    bins, archives = resolve_role_binaries(args, work)
    client_manager = bins['client'] / executable('astra-manager')
    server_manager = bins['server'] / executable('astra-manager')
    assert client_manager.is_file(), f'Missing {client_manager}; build client role first'

    has_client = (bins['client'] / executable('astra-core')).is_file()
    has_server = (bins['server'] / executable('astra-server-core')).is_file()
    if args.require_cores or args.artifact_dir:
        assert has_client and has_server, 'This gate requires real client and server executables'
    report['cores'] = {
        'client': 'available' if has_client else 'skipped: binary absent',
        'server': 'available' if has_server else 'skipped: binary absent',
    }

    def passed(name):
        report['checks'].append(name)
        print(f'PASS {name}', flush=True)

    for binary in (client_manager, bins['client'] / executable('astra-tui'), bins['client'] / executable('astra-convert')):
        if binary.is_file():
            subprocess.run([str(binary), '--help'], check=True, capture_output=True, timeout=10)
    if has_server:
        for binary in (server_manager, bins['server'] / executable('astra-server-core'), bins['server'] / executable('astra-server-tui')):
            if binary.is_file():
                subprocess.run([str(binary), '--help'], check=True, capture_output=True, timeout=10)
    passed('role binaries report --help cleanly')

    verify_manager_lifecycle(client_manager, work / 'agent-client', bins['client'], 'local-client', passed)
    if server_manager.is_file() and (bins['server'] != bins['client']):
        verify_manager_lifecycle(server_manager, work / 'agent-server', bins['server'], 'local-server', passed)

    with EchoServer(('127.0.0.1', 0), Echo) as echo:
        threading.Thread(target=echo.serve_forever, daemon=True).start()
        try:
            destination = echo.server_address[1]
            if has_client:
                verify_client_core(bins['client'], work / 'core-client', destination, passed)
            if has_server:
                verify_server_core(bins['server'], work / 'core-server', destination, passed)
        finally:
            echo.shutdown()

    if archives:
        pkg_report = work / 'client-package-report.json'
        subprocess.run([sys.executable, str(ROOT / 'scripts/package_regression.py'),
                        str(archives['client']), '--report', str(pkg_report)], check=True, timeout=180)
        subprocess.run([sys.executable, str(ROOT / 'scripts/server_package_regression.py'),
                        str(archives['server'])], check=True, timeout=180)
        passed('extracted client and server archive package regressions')


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--bin-dir', type=Path)
    parser.add_argument('--artifact-dir', type=Path)
    parser.add_argument('--profile', choices=('debug', 'release'), default='release')
    parser.add_argument('--require-cores', action='store_true', help='fail unless client and server cores both exist')
    parser.add_argument('--work-dir', type=Path, help='new directory for logs and isolated management state')
    parser.add_argument('--report', type=Path)
    args = parser.parse_args()
    if args.bin_dir and args.artifact_dir:
        parser.error('choose --bin-dir or --artifact-dir')
    # macOS Unix-domain sockets have a short path limit; /var/folders is too long.
    work = args.work_dir.resolve() if args.work_dir else Path(tempfile.mkdtemp(prefix='astra-manager-', dir=None if os.name == 'nt' else '/tmp'))
    if args.work_dir:
        work.mkdir(parents=True, exist_ok=False)
    print(f'Isolated management test files: {work}', flush=True)
    report = {'passed': False, 'work_dir': str(work), 'checks': []}
    if args.artifact_dir:
        index = args.artifact_dir.resolve() / 'artifacts.json'
        report['artifact_index'] = {'path': str(index), 'sha256': sha256(index)}
    started = time.monotonic()
    try:
        run(args, work, report)
        report['passed'] = True
    finally:
        report['duration_seconds'] = round(time.monotonic() - started, 3)
        data = json.dumps(report, indent=2) + '\n'
        (work / 'report.json').write_text(data, encoding='utf-8')
        if args.report:
            args.report.parent.mkdir(parents=True, exist_ok=True)
            args.report.write_text(data, encoding='utf-8')


if __name__ == '__main__':
    main()
